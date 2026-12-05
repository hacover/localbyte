#!/usr/bin/env python3
"""Isolated installer/systemd fixtures; never contacts live user systemd."""
import hashlib
import os
from pathlib import Path
import subprocess
import tempfile
import tarfile
import unittest

SCRIPTS = Path(__file__).resolve().parent


class InstallTests(unittest.TestCase):
    def setUp(self):
        self.temp = tempfile.TemporaryDirectory(prefix="localbyte-install-")
        self.addCleanup(self.temp.cleanup)
        self.root = Path(self.temp.name)
        self.home = self.root / "home"
        self.home.mkdir(mode=0o700)
        self.bundle = self.root / "bundle"
        self.bundle.mkdir()
        for name in ("install.py", "localbyte.service.in"):
            (self.bundle / name).write_bytes((SCRIPTS / name).read_bytes())
        for name in ("localbyte", "localbyte-runner"):
            (self.bundle / name).write_text("fixture binary")
        (self.bundle / "config.example.toml").write_text('runner_binary = "/ws/localbyte/target/x86_64-unknown-linux-musl/release/localbyte-runner"\n')
        self.manifest()
        self.bin = self.root / "bin"
        self.bin.mkdir()
        systemctl = self.bin / "systemctl"
        systemctl.write_text('#!/bin/sh\nprintf "%s\\n" "$*" >> "$HOME/systemctl-calls"\ncase "$2" in is-active) echo inactive;; is-enabled) echo disabled;; *) exit 99;; esac\n')
        systemctl.chmod(0o700)
        self.env = dict(os.environ, HOME=str(self.home), PATH=str(self.bin))
        self.unit = self.home / ".config/systemd/user/localbyte.service"

    def manifest(self):
        (self.bundle / "SHA256SUMS").write_text("".join(
            f"{hashlib.sha256(p.read_bytes()).hexdigest()}  {p.name}\n"
            for p in sorted(self.bundle.iterdir()) if p.name != "SHA256SUMS"))

    def run_installer(self, command, success=True):
        result = subprocess.run([os.sys.executable, str(self.bundle / "install.py"), command],
                                env=self.env, capture_output=True, text=True, check=False)
        self.assertEqual(result.returncode == 0, success, result.stdout + result.stderr)
        return result

    def test_install_is_explicit_non_destructive_and_uninstall_preserves_data(self):
        self.run_installer("install")
        self.assertFalse((self.home / "systemctl-calls").exists())
        config = self.home / ".config/localbyte/config.toml"
        self.assertFalse(config.exists(), "example must not activate a deployment")
        config.write_text("user settings")
        config.chmod(0o600)
        state = self.home / ".local/state/localbyte"
        state.mkdir(parents=True, mode=0o700)
        (state / "node-id").write_text("preserved-node")
        original = self.unit.read_bytes()
        self.assertIn(b"TimeoutStopSec=10", original)
        self.assertNotIn(b"ExecStop=", original)
        self.assertEqual(self.unit.stat().st_mode & 0o777, 0o600)
        example = config.with_name("config.example.toml")
        self.assertEqual(example.stat().st_mode & 0o777, 0o600)
        self.run_installer("install", success=False)
        self.assertEqual(self.unit.read_bytes(), original)
        self.assertEqual(config.read_text(), "user settings")
        self.run_installer("uninstall")
        self.assertFalse(self.unit.exists())
        self.assertEqual(config.read_text(), "user settings")
        self.assertEqual((state / "node-id").read_text(), "preserved-node")
        self.assertEqual(len(list((self.home / ".local/share/localbyte/releases").glob("*/localbyte-runner"))), 1)
        self.assertEqual((self.home / "systemctl-calls").read_text().splitlines(),
                         ["--user is-active localbyte.service", "--user is-enabled localbyte.service"])

    def test_refuses_symlink_and_insecure_config_directory(self):
        target = self.root / "untouched"
        target.mkdir()
        (self.home / ".config").symlink_to(target)
        self.run_installer("install", success=False)
        self.assertEqual(list(target.iterdir()), [])
        (self.home / ".config").unlink()
        config = self.home / ".config/localbyte"
        config.mkdir(parents=True)
        config.chmod(0o755)
        self.run_installer("install", success=False)
        self.assertEqual(config.stat().st_mode & 0o777, 0o755)

    def test_uninstall_refuses_modified_unit_or_active_service(self):
        self.run_installer("install")
        self.unit.write_text("unrelated user unit")
        self.run_installer("uninstall", success=False)
        self.assertEqual(self.unit.read_text(), "unrelated user unit")
        (self.bin / "systemctl").write_text("#!/bin/sh\necho active\n")
        self.run_installer("uninstall", success=False)
        self.assertTrue(self.unit.exists())

    def test_neutral_template_and_matching_sidecar_are_installed_without_touching_config(self):
        template = (SCRIPTS / "config.template.toml").read_bytes()
        (self.bundle / "config.example.toml").write_bytes(template)
        self.manifest()
        with tarfile.open(self.bundle / "localbyte.tar.gz", "w:gz") as archive:
            for path in sorted(self.bundle.iterdir()):
                if path.name != "localbyte.tar.gz":
                    archive.add(path, arcname=path.name)
        config = self.home / ".config/localbyte/config.toml"
        (self.home / ".config").mkdir(mode=0o700)
        config.parent.mkdir(mode=0o700)
        config.write_text("existing private config")
        self.run_installer("install")
        example = config.with_name("config.example.toml").read_text()
        self.assertNotIn("@RUNNER_BINARY@", example)
        self.assertNotIn("/ws/localbyte", example)
        self.assertIn("/REPLACE/", example)
        self.assertIn("/releases/", example)
        self.assertEqual(config.read_text(), "existing private config")
        installed = next((self.home / ".local/share/localbyte/releases").glob("*/localbyte.tar.gz"))
        self.assertEqual(installed.read_bytes(), (self.bundle / "localbyte.tar.gz").read_bytes())
        self.assertFalse((self.home / "systemctl-calls").exists())

    def test_stale_sidecar_is_refused_before_any_writes(self):
        with tarfile.open(self.bundle / "localbyte.tar.gz", "w:gz") as archive:
            archive.add(self.bundle / "localbyte", arcname="localbyte")
        self.run_installer("install", success=False)
        self.assertEqual(list(self.home.iterdir()), [])

    def test_checksum_failure_writes_nothing(self):
        (self.bundle / "localbyte-runner").write_text("corrupt")
        self.run_installer("install", success=False)
        self.assertEqual(list(self.home.iterdir()), [])


if __name__ == "__main__":
    unittest.main()
