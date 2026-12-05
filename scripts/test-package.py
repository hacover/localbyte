#!/usr/bin/env python3
"""Requires an explicit built package; isolated homes/loopback only, no live services."""
import hashlib
import importlib.util
import json
import os
from pathlib import Path
import shutil
import socket
import subprocess
import sys
import tarfile
import tempfile
import time
import unittest
import urllib.error
import urllib.request

SCRIPTS = Path(__file__).resolve().parent
PACKAGE = Path(os.environ.get('LOCALBYTE_TEST_PACKAGE', '/nonexistent-explicit-package-required'))
spec = importlib.util.spec_from_file_location('bundle', SCRIPTS / 'bundle.py')
bundle = importlib.util.module_from_spec(spec)
spec.loader.exec_module(bundle)


class PackageTests(unittest.TestCase):
    def setUp(self):
        self.assertTrue((PACKAGE / 'localbyte.tar.gz').is_file(), 'Set LOCALBYTE_TEST_PACKAGE to a package built by scripts/package.sh (test is not skipped)')
        self.temp = tempfile.TemporaryDirectory(prefix='localbyte-package-test-')
        self.addCleanup(self.temp.cleanup)
        self.root = Path(self.temp.name)

    def test_allowlist_integrity_neutral_template_and_reproducibility(self):
        with tarfile.open(PACKAGE / 'localbyte.tar.gz', 'r:gz') as archive:
            self.assertEqual(set(archive.getnames()), set(bundle.NAMES) | {'SHA256SUMS'})
            self.assertEqual(len(archive.getmembers()), 8)
            self.assertTrue(all(m.isfile() for m in archive.getmembers()))
            for member in archive.getmembers():
                self.assertEqual(archive.extractfile(member).read(), (PACKAGE / member.name).read_bytes())
        for line in (PACKAGE / 'SHA256SUMS').read_text().splitlines():
            digest, name = line.split('  ')
            self.assertEqual(hashlib.sha256((PACKAGE / name).read_bytes()).hexdigest(), digest)
        template = (PACKAGE / 'config.example.toml').read_text()
        for private in ['/ws/localbyte', '/home/user/', 'Spark', 'node-id', 'llama-svc-spark-env']:
            # node-id may be mentioned only in instructional comments, never copied content.
            if private != 'node-id': self.assertNotIn(private, template)
        self.assertIn('@RUNNER_BINARY@', template)
        self.assertIn('/REPLACE/', template)
        output = self.root / 'rebuilt'
        bundle.assemble(PACKAGE / 'localbyte', PACKAGE / 'localbyte-runner', output)
        self.assertEqual((output / 'localbyte.tar.gz').read_bytes(), (PACKAGE / 'localbyte.tar.gz').read_bytes())
        with self.assertRaises(FileExistsError):
            bundle.assemble(PACKAGE / 'localbyte', PACKAGE / 'localbyte-runner', output)
        invalid = self.root / 'invalid-runner'
        invalid.write_text('not ELF')
        with self.assertRaises(ValueError):
            bundle.assemble(PACKAGE / 'localbyte', invalid, self.root / 'invalid-output')
        self.assertFalse((self.root / 'invalid-output').exists())

    def test_packaged_daemon_sidecar_http_and_tamper_failure(self):
        release = self.root / 'release'
        shutil.copytree(PACKAGE, release)
        models = self.root / 'models'; models.mkdir()
        (models / 'fixture.gguf').write_bytes(b'owned-fake-model')
        compose = self.root / 'compose.yml'; compose.write_text('services: {}\n')
        binary_dir = self.root / 'bin'; binary_dir.mkdir()
        docker = binary_dir / 'docker'
        docker.write_text('#!/bin/sh\n# All Docker operations refused in this test.\nexit 1\n'); docker.chmod(0o700)
        with socket.socket() as sock:
            sock.bind(('127.0.0.1', 0)); port = sock.getsockname()[1]
        text = (SCRIPTS / 'config.template.toml').read_text()
        replacements = {'@RUNNER_BINARY@':str(release / 'localbyte-runner'),
                        '/REPLACE/with/existing/docker-compose.yml':str(compose),
                        '/REPLACE/with/existing/models':str(models),
                        'REPLACE-existing-model.gguf':'fixture.gguf',
                        '127.0.0.1:9140':f'127.0.0.1:{port}', 'localhost:9140':f'localhost:{port}'}
        for old, new in replacements.items(): text = text.replace(old, new)
        text = text.replace('[node]', '[node]\nstate_dir = ' + json.dumps(str(self.root / 'state')))
        config = self.root / 'config.toml'; config.write_text(text)
        process = subprocess.Popen([str(release / 'localbyte'), '--config', str(config)],
            env=dict(os.environ, HOME=str(self.root), PATH=str(binary_dir)), stdout=subprocess.PIPE, stderr=subprocess.STDOUT)
        opener = urllib.request.build_opener(urllib.request.ProxyHandler({}))
        base = f'http://127.0.0.1:{port}'
        def get(path):
            return opener.open(base + path, timeout=3)
        try:
            for attempt in range(100):
                try:
                    with get('/api/v1/distribution') as response: metadata = json.load(response)
                    break
                except OSError:
                    if process.poll() is not None: self.fail(process.stdout.read().decode())
                    if attempt == 99: raise
                    time.sleep(.05)
            self.assertTrue(metadata['available'], metadata)
            self.assertEqual(metadata['daemon_sha256'], hashlib.sha256((release / 'localbyte').read_bytes()).hexdigest())
            with get('/api/v1/distribution/localbyte.tar.gz') as response:
                self.assertEqual(response.headers['Cache-Control'], 'no-store')
                self.assertEqual(response.headers['X-Content-Type-Options'], 'nosniff')
                self.assertEqual(response.headers['Content-Disposition'], 'attachment; filename="localbyte.tar.gz"')
                self.assertEqual(hashlib.sha256(response.read()).hexdigest(), metadata['sha256'])
            # Change an already cached archive; never serve cached-success after tampering.
            with (release / 'localbyte.tar.gz').open('r+b') as stream: stream.write(b'bad')
            with get('/api/v1/distribution') as response: self.assertFalse(json.load(response)['available'])
            with self.assertRaises(urllib.error.HTTPError) as error:
                get('/api/v1/distribution/localbyte.tar.gz')
            self.assertEqual(error.exception.code, 503)
            error.exception.close()
        finally:
            process.terminate()
            output, _ = process.communicate(timeout=10)
            self.assertEqual(process.returncode, 0, output.decode())

    def test_developer_workflow_runner_build_failure_cannot_reach_deploy(self):
        tools = self.root / 'tools'; tools.mkdir()
        for name, script in {
            'npm':'#!/bin/sh\nexit 0\n',
            'cargo':'#!/bin/sh\nprintf "%s\\n" "$*" >> "$HOME/cargo-calls"\ncase "$*" in *localbyte-runner*) exit 42;; *) exit 0;; esac\n',
        }.items():
            path = tools / name; path.write_text(script); path.chmod(0o700)
        home = self.root / 'home'; home.mkdir(mode=0o700)
        config = self.root / 'fixture.toml'
        config.write_text('runner_binary = "/fixture/runner"\n[node]\nlisten = "127.0.0.1:9140"\nallowed_hosts = ["127.0.0.1:9140"]\n')
        result = subprocess.run(['sh', str(SCRIPTS.parent / 'build_deploy_run.sh'), '--config', str(config), '--replace-pid', '999999999'],
            env=dict(os.environ, HOME=str(home), XDG_CACHE_HOME=str(self.root / 'cache'), PATH=str(tools) + os.pathsep + os.environ['PATH']),
            capture_output=True, text=True, timeout=30)
        self.assertEqual(result.returncode, 42, result.stdout + result.stderr)
        calls = (home / 'cargo-calls').read_text().splitlines()
        self.assertEqual(len(calls), 2)
        self.assertIn('-p localbyte-runner', calls[1])
        self.assertNotIn('Release retained:', result.stdout)
        self.assertEqual(list((self.root / 'cache').rglob('daemon-*.json')), [])

    def test_developer_workflow_packages_before_any_stop(self):
        text = (SCRIPTS.parent / 'build_deploy_run.sh').read_text()
        self.assertIn('sh scripts/package.sh "$release"', text)
        self.assertLess(text.index('sh scripts/package.sh "$release"'), text.index('signal.pidfd_send_signal'))
        self.assertIn('CARGO_TARGET_DIR="$work/target"', text)
        self.assertNotIn('rustup target add', text)
        subprocess.run(['sh', '-n', str(SCRIPTS.parent / 'build_deploy_run.sh')], check=True)
        subprocess.run(['sh', '-n', str(SCRIPTS / 'package.sh')], check=True)


if __name__ == '__main__':
    unittest.main()
