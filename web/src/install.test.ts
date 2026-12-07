import { test } from 'node:test';
import assert from 'node:assert/strict';
import { InstallStatus, automatedInstallCommand, installationCommands, type ReleaseMetadata } from './install';

const flatten = (node: any): string => Array.isArray(node) ? node.map(flatten).join(' ') : typeof node === 'object' && node ? flatten(node.props?.children) : node == null ? '' : String(node);
const links = (node: any): any[] => Array.isArray(node) ? node.flatMap(links) : typeof node === 'object' && node ? [...(node.type === 'a' ? [node] : []), ...links(node.props?.children)] : [];
const release: ReleaseMetadata = { available: true, compatibility: 'Linux x86_64/glibc', reason: null, filename: 'untrusted filename', sha256: 'archive-hash', daemon_sha256: 'daemon-hash', platform: 'glibc symbol versions', size: 123 };

test('install panel offers automatic and manual setup with a fixed same-origin download', () => {
  const view = InstallStatus({ release });
  assert.equal(view.props['aria-label'], 'Manual workstation installation');
  assert.equal(view.props['aria-live'], 'polite');
  const text = flatten(view);
  for (const phrase of ['Linux x86_64/glibc', 'Other platforms are not supported', 'archive-hash', 'daemon-hash', 'INSTALL.md', 'sha256sum -c SHA256SUMS', 'python3 install.py install', 'Automatic Setup & Launch', 'Automatic setup writes', 'back up any existing config first', 'Manual installation preserves existing config/state and does not start services', 'Neither workflow starts inference', 'No automatic dependency installer']) assert.ok(text.includes(phrase), phrase);
  assert.equal(links(view).length, 1);
  assert.equal(links(view)[0].props.href, '/api/v1/distribution/localbyte.tar.gz');
  assert.equal(links(view)[0].props.download, 'localbyte.tar.gz');
});

test('installation commands cover the five manual steps without source-node paths', () => {
  const autoCmd = automatedInstallCommand('http://192.168.1.20:9140');
  assert.equal(autoCmd, "curl -sSL 'http://192.168.1.20:9140/install.sh' | bash -s -- 'http://192.168.1.20:9140'");
  assert.throws(() => automatedInstallCommand('file:///tmp/'), /Unsupported download origin/);

  const steps = installationCommands('http://192.168.1.20:9140');
  assert.deepEqual(steps.map(step => step.title), ['Download', 'Extract', 'Install', 'Configure', 'Start']);
  assert.match(steps[0].command, /curl --fail --location/);
  assert.match(steps[0].command, /'http:\/\/192\.168\.1\.20:9140\/api\/v1\/distribution\/localbyte\.tar\.gz'/);
  assert.match(steps[1].command, /mktemp -d/);
  assert.match(steps[1].command, /tar -xzf/);
  assert.match(steps[1].command, /sha256sum -c SHA256SUMS/);
  assert.equal(steps[2].command, 'python3 install.py install');
  assert.match(steps[3].command, /cp -n/);
  assert.equal(steps[4].command, './localbyte --config "$HOME/.config/localbyte/config.toml"');
  assert.throws(() => installationCommands('file:///tmp/'), /Unsupported download origin/);
});

test('checking, fetch failure and unverified/missing releases never expose download links', () => {
  for (const props of [{}, { error: 'network unavailable' }, { release: { ...release, available: false, reason: 'Archive daemon mismatch' } }]) {
    const view = InstallStatus(props);
    assert.equal(links(view).length, 0);
    assert.match(flatten(view), /Checking this running release|Download unavailable/);
  }
  assert.match(flatten(InstallStatus({ release: { ...release, available: false, reason: 'Archive daemon mismatch' } })), /Archive daemon mismatch/);
});
