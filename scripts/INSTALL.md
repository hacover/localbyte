# Install Localbyte on another workstation (manual)

Supported: Linux x86_64/glibc host and x86_64 Linux containers only. See PLATFORM
for this exact daemon's required ELF interpreter, libraries and symbol versions.
ARM64, macOS, Windows, musl-only hosts and cross-architecture containers are not
supported. The UI is embedded; no Rust/Cargo/Node is needed at runtime.

1. Download localbyte.tar.gz through the dashboard of a trusted publisher. Compare
   `sha256sum localbyte.tar.gz` to the dashboard's archive SHA-256. HTTP and hashes
   do NOT authenticate the publisher; use only a trusted LAN/channel.
2. In a NEW private directory, extract: `umask 077; tar -xzf /path/localbyte.tar.gz`.
   Run `sha256sum -c SHA256SUMS`. Copy the original downloaded archive into this
   directory (`cp /path/localbyte.tar.gz .`) to retain redistribution on the new node.
   Inspect PLATFORM, `ldd ./localbyte` and the scripts
   before executing them. Checksums detect corruption, not a malicious publisher.
3. Prerequisites you must provide yourself: compatible glibc runtime, Python 3
   (installer only), user systemd (optional manual service), Docker Engine access,
   Compose v2, nvidia-smi for launch safety checks, existing single-replica Compose
   deployment, preinstalled llama.cpp and GGUF files, external networks/volumes.
   Nothing here installs dependencies, downloads models or provisions Docker.
4. As the intended non-root user: `python3 install.py install`. This writes a
   private example and an optional user-systemd unit, NOT an active config. It
   refuses collisions/symlinks and never starts/enables services or workloads.
   Existing config/state/workloads are untouched. Retain the package to uninstall.
5. Edit ~/.config/localbyte/config.example.toml for this workstation. Replace ALL
   placeholders: Compose file/project/service identities, model roots, executable,
   cwd, arguments/env, model and health port. The installer substitutes the runner
   path. Only if config.toml is absent create a reviewed mode-0600 config.toml.
   For upgrades preserve existing config/state/node-id; review only intended edits.
   Never copy another node's state or UUID. Do not remove ownership markers/locks.
6. Choose explicitly: run the installed release's `localbyte --config /absolute/config.toml`
   directly OR `systemctl --user daemon-reload; systemctl --user start localbyte.service`.
   Optional future login startup: `systemctl --user enable localbyte.service`.
   Neither daemon startup nor login restores workloads. Do not run both instances.
   Default binding is loopback. LAN: explicitly configure listen, allowed_hosts
   and opt-in physical discovery_interfaces; restrict firewall to trusted clients.
   No authentication or TLS: reachable LAN clients have workload-control access.

The static runner requires a stable container-private writable/executable /tmp,
/proc, ps, test, readlink, stat, sha256sum and the same exec uid/filesystem view
on every call. Read-only/noexec/shared-/tmp containers are unsupported. Docker
socket access is effectively host-root privilege. Existing deployments must
match configured labels; Localbyte does not recreate missing deployments.

## Uninstall / upgrade

Explicitly stop and disable only the dashboard service first:
`systemctl --user stop localbyte.service; systemctl --user disable localbyte.service`.
From the original extracted package: `python3 install.py uninstall`, then
`systemctl --user daemon-reload`. Only the matching inactive/disabled unit is
removed. Config, state, releases, helpers, containers and inference remain.
For upgrade retain old releases and active config/state; manually archive the
old example before installing a new package. No --force, migration or rollback.
Interrupted installation can leave partial files: inspect them, never overwrite
blindly. External Compose restart policies may restore workloads independently.
Daemon SIGINT/SIGTERM leaves inference running; ownership loss requires manual
inspection, never broad pkill or deleting uncertainty markers just to retry.

## Download redistribution

An immutable release consists of localbyte and its sibling localbyte.tar.gz.
The archive includes exactly the daemon, static runner, neutral template,
installer, unit, this guide, PLATFORM and SHA256SUMS (not the archive itself).
No recursive embedding. Normal packaging and developer build/deploy produce it
from an explicit allowlist, never active configs/state/logs or the working tree.
If the archive is missing, incompatible, altered or doesn't match the executable,
the dashboard disables download. Install copies the matching sidecar when present;
keep the original downloaded archive next to install.py when installing if you
want this workstation to redistribute it. Moving only the daemon disables this
feature, not workload management. A disabled/missing bundle requires an intact
release and daemon restart; there is no hot swap or remote path-selection API.
