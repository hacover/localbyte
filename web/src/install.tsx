import { useState } from 'preact/hooks';
import { request } from './api';
import { Icon } from './ui';

export interface ReleaseMetadata {
  available: boolean;
  compatibility: string;
  reason: string | null;
  filename: string;
  sha256: string | null;
  daemon_sha256: string | null;
  platform: string | null;
  size: number | null;
}

const shellQuote = (value: string) => `'${value.replace(/'/g, `'"'"'`)}'`;

export function automatedInstallCommand(origin: string) {
  const url = new URL('/install.sh', origin);
  if (!['http:', 'https:'].includes(url.protocol)) throw new Error('Unsupported download origin');
  return `curl -sSL ${shellQuote(url.href)} | bash -s -- ${shellQuote(origin)}`;
}

export function installationCommands(origin: string) {
  const url = new URL('/api/v1/distribution/localbyte.tar.gz', origin);
  if (!['http:', 'https:'].includes(url.protocol)) throw new Error('Unsupported download origin');
  return [
    { title: 'Download', command: `mkdir -p "$HOME/Downloads"\ncurl --fail --location --output "$HOME/Downloads/localbyte.tar.gz" ${shellQuote(url.href)}` },
    { title: 'Extract', command: 'umask 077\ninstall_dir=$(mktemp -d "$HOME/localbyte.XXXXXX")\ntar -xzf "$HOME/Downloads/localbyte.tar.gz" -C "$install_dir"\ncd "$install_dir"\ncp "$HOME/Downloads/localbyte.tar.gz" .\nsha256sum -c SHA256SUMS' },
    { title: 'Install', command: 'python3 install.py install' },
    { title: 'Configure', command: 'cp -n "$HOME/.config/localbyte/config.example.toml" "$HOME/.config/localbyte/config.toml"\nnano "$HOME/.config/localbyte/config.toml"' },
    { title: 'Start', command: './localbyte --config "$HOME/.config/localbyte/config.toml"' },
  ];
}

export async function copyInstallCommand(command: string): Promise<void> {
  try {
    if (navigator.clipboard?.writeText) {
      await navigator.clipboard.writeText(command);
      return;
    }
  } catch { /* Plain-HTTP LAN pages may need the legacy copy fallback. */ }
  const previous = document.activeElement as HTMLElement | null;
  const field = document.createElement('textarea');
  field.value = command;
  field.readOnly = true;
  field.style.cssText = 'position:fixed;top:0;left:-9999px;';
  document.body.appendChild(field);
  try {
    field.select();
    if (!document.execCommand('copy')) throw new Error('Clipboard unavailable');
  } finally {
    field.remove();
    previous?.focus();
  }
}

function CopyCommandButton({ title, command }: { title: string; command: string }) {
  const [message, setMessage] = useState('');
  return <span class="copy-command-control">
    <button type="button" class="copy-command" aria-label={`Copy ${title.toLowerCase()} commands`} title={`Copy ${title.toLowerCase()} commands`} onClick={async () => {
      try { await copyInstallCommand(command); setMessage('Copied'); }
      catch { setMessage('Select and copy the command text manually.'); }
    }}>
      <svg viewBox="0 0 24 24" width="18" height="18" fill="none" stroke="currentColor" stroke-width="1.7" aria-hidden="true"><rect x="8" y="8" width="12" height="12" rx="2" /><path d="M16 8V5a2 2 0 0 0-2-2H5a2 2 0 0 0-2 2v9a2 2 0 0 0 2 2h3" /></svg>
    </button>
    <span class="hint" role="status">{message}</span>
  </span>;
}

export function InstallStatus({ release, error, origin = typeof window !== 'undefined' ? window.location.origin : 'http://localhost:9140' }: { release?: ReleaseMetadata; error?: string; origin?: string }) {
  return <section class="install-content" aria-label="Manual workstation installation" aria-live="polite">
    <p>Linux x86_64/glibc host · static x86_64 Linux container runner. Other platforms are not supported.</p>
    {!release ? <p role="status">{error ? `Download unavailable: ${error}` : 'Checking this running release…'}</p>
      : !release.available ? <p role="status">Download unavailable: {release.reason || 'No verified release bundle.'} Restore an intact matching release and restart its dashboard daemon; never substitute an older bundle.</p>
        : <>
          <p>Verified exact running daemon release. {release.compatibility}</p>
          <a href="/api/v1/distribution/localbyte.tar.gz" download="localbyte.tar.gz">Download Localbyte release (.tar.gz)</a>
          <p class="hint">{release.size?.toLocaleString()} bytes · Archive SHA-256: <code>{release.sha256}</code></p>
          <details><summary>Exact runtime requirements and daemon checksum</summary><pre>{release.platform}</pre><p>Daemon SHA-256: <code>{release.daemon_sha256}</code></p></details>
          <p>Choose automatic setup or manual installation. Run commands on the new workstation as your normal user — no sudo. For manual installation, run sections in order in the same terminal. Compare <code>sha256sum "$HOME/Downloads/localbyte.tar.gz"</code> with the archive checksum above before extraction. Read INSTALL.md and PLATFORM before installation.</p>
          <div class="install-commands">
            <details class="install-mode-details" open>
              <summary><h4>Automatic Setup & Launch (Recommended)</h4></summary>
              <p class="hint">Downloads release, verifies checksums, discovers ~/o/env/llama-cpp/, generates config.toml and starts Localbyte.</p>
              <section class="install-command-section" aria-label="Automated install command">
                <div class="install-command-box">
                  <pre><code>{automatedInstallCommand(origin)}</code></pre>
                  <CopyCommandButton title="Automated Install" command={automatedInstallCommand(origin)} />
                </div>
              </section>
            </details>
            <details class="install-mode-details">
              <summary><h4>Manual Step-by-Step Installation</h4></summary>
              <div class="manual-install-steps">
                {installationCommands(origin).map(step => <div key={step.title} class="install-step-group">
                  <h4>{step.title}</h4>
                  {step.title === 'Configure' && <p class="hint">Replace every placeholder with this workstation’s paths, Compose identity, model, and network settings. Existing config is not overwritten. Use another editor if nano is unavailable.</p>}
                  {step.title === 'Start' && <p class="hint">Finish configuration and provide Docker/Compose and the required runtime first. Then open http://127.0.0.1:9140. This starts only the dashboard, not inference.</p>}
                  <section class="install-command-section" aria-label={`${step.title} commands`}>
                    <div class="install-command-box">
                      <pre><code>{step.command}</code></pre>
                      <CopyCommandButton title={step.title} command={step.command} />
                    </div>
                  </section>
                </div>)}
              </div>
            </details>
          </div>
        </>}
    <p class="hint">No automatic dependency installer. No source-node config, identity, models or state are transferred. Automatic setup writes ~/.config/localbyte/config.toml and launches the dashboard unless --no-start is supplied; back up any existing config first. Manual installation preserves existing config/state and does not start services. Neither workflow starts inference. LAN access is unauthenticated: download only from a trusted publisher.</p>
  </section>;
}

export function InstallPanel() {
  const [release, setRelease] = useState<ReleaseMetadata>();
  const [error, setError] = useState<string>();
  const [loading, setLoading] = useState(false);
  async function check() {
    if (loading) return;
    setLoading(true); setRelease(undefined); setError(undefined);
    try { setRelease(await request<ReleaseMetadata>('/api/v1/distribution')); }
    catch (e) { setError(String(e)); }
    finally { setLoading(false); }
  }
  return <details class="install-panel" onKeyDown={event => { if (event.key === 'Escape') { event.currentTarget.open = false; event.currentTarget.querySelector('summary')?.focus(); } }} onToggle={event => { if (event.currentTarget.open) void check(); }}>
    <summary title="Install on another workstation"><Icon name="box" /><span class="install-summary-text">Install on another workstation</span></summary>
    <InstallStatus release={release} error={error} />
  </details>;
}
