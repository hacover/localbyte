# localbyte

Linux workstation daemon with an embedded TypeScript/Preact UI and an
in-container Rust supervisor. **Slices 6–7:** discover peers on the same subnet
via opt-in mDNS, aggregate local and peer snapshots with whole-workstation
CPU/RAM (`sysinfo`) and NVIDIA per-GPU (`nvml-wrapper`, keyed by UUID) metrics
over SSE, deduplicate commands with durable operation records, route commands one
hop to owning nodes, and manage multiple configured Compose
projects/environments, versions, and local GGUF models. Native Linux x86_64
packaging, explicit user-systemd installation and bounded SIGINT/SIGTERM shutdown
are available; live service/reboot acceptance remains pending. See [roadmap](docs/03.roadmap.md),
[Slice 2 evidence](docs/05.slice2-validation.md),
[Slice 3 limits](docs/08.slice3-validation.md),
[Slice 4 validation](docs/09.slice4-validation.md),
[Slice 5 validation](docs/10.slice5-validation.md), and
[Slice 6 validation](docs/11.slice6-validation.md), and
[installation/recovery guide](docs/13.restart-safe-daily-use.md).

## Install on another workstation

Open the dashboard's **Install on another workstation** panel to download the
verified exact running release, if its matching sidecar is available. Linux
x86_64/glibc hosts and static x86_64 Linux container runners only; review PLATFORM
for exact runtime requirements. Extract, verify and install manually: no dependency
bootstrap, no copied active config/state, and no implicit service activation.
See [Slice 8 architecture, evidence and pending live acceptance](docs/17.downloadable-release.md).

## Install for daily use

See the [Slice 7 guide](docs/13.restart-safe-daily-use.md) for a native Linux x86_64
package with embedded UI and static x86_64 musl runner, non-destructive per-user
installer/uninstaller, explicit start/enable commands, prerequisites and acceptance
limits. Installation never enables/starts the service or replaces active config/state.
Daemon SIGINT/SIGTERM leaves inference running; no workload restoration occurs
on login/reboot. ARM64 deployment remains unvalidated and is not packaged.

## Run the local model dashboard

Prerequisites: Rust for building, Docker access, Compose v2+ (plugin or
`docker-compose`), NVIDIA `nvidia-smi`, an existing single-replica Compose
container, and a preinstalled llama.cpp executable/model. The reviewed x86_64
container requires a static musl runner, private writable/executable `/tmp`,
`ps`, `test`, `readlink`, `stat`, `sha256sum`, and the same exec uid/filesystem on every call.
Docker access is effectively privileged.

```sh
rustup target add x86_64-unknown-linux-musl
cargo build --locked --release --target x86_64-unknown-linux-musl -p localbyte-runner
cargo build --locked --release -p localbyte
# Review every path/project identity/argument before copying this example.
mkdir -p ~/.config/localbyte
cp config.example.toml ~/.config/localbyte/config.toml
# Edit runner_binary if your checkout is not /ws/localbyte.
./target/release/localbyte
# Or: ./target/release/localbyte --config /absolute/config.toml
# Open http://127.0.0.1:9140
```

[Example configuration](config.example.toml) uses `[[projects]]` and
`[[environments]]`. Each environment references a project ID and service, has a
default `version` ID and relative `model` path, and named
`[[environments.versions]]` entries. Repeat project/environment tables for real
configured deployments; all versions in one environment share **one container**
and model directory. Each version supplies its own executable, cwd, complete
literal argv and environment; nothing is merged. Add only preinstalled versions.
IDs must be unique, project references valid, one environment per project/service,
and published health ports distinct. Project names and canonical Compose files
cannot be registered twice. Each project must have at least one environment.
Models are recursively inventoried from the shared host directory (lowercase
`.gguf`, nonempty regular files). Standard `name-00001-of-00002.gguf` groups
appear once; incomplete/malformed/ambiguous groups are omitted.

**Slice 3 → 4 migration:** the old single `[environment]` schema is still accepted
and expands to one project whose ID is its `project_name`. To migrate explicitly,
move `compose_file`/`project_name` into `[[projects]]` with a chosen `id`, change
`[environment]` to `[[environments]]`, add `project = "chosen-id"`, and rename
`[[environment.versions]]` to `[[environments.versions]]`. All other environment
settings stay put. Do not mix the two schemas. The example uses the new schema.

**Slice 2 migration:** flat executable/working_directory/args/env must first move
into a named version entry; old flat launch keys remain rejected.
No external Compose or launch-script change is needed. Configuration is local-only, rejects
unknown keys, and requires restart after edits. Optional `[node]` fields:
`discovery_interfaces` lists opt-in LAN interfaces for same-subnet mDNS
discovery (never `lo`, `docker*`, `br-*`, `veth*`, `tailscale*`, `wg*`, `tun*`,
`tap*`, or `utun*`; empty disables mDNS), and `state_dir` overrides the durable
state directory (absolute normalized path; defaults to
`$XDG_STATE_HOME/localbyte` or `$HOME/.local/state/localbyte`). The state
directory (`0700`, files `0600`, symlinks refused) holds an exclusive
nonblocking `flock` in `daemon.lock`, persistent node UUID in `node-id`,
per-operation records in `operations/<UUID>.json` (up to 64 retained terminal
operations), and `tombstones.json` (up to 4096 deduplication tombstones); on
restart, `accepted`/`running` records become `unknown` without replay, and
corrupt state files fail closed. Model traversal/symlink aliases
are refused and the host model root must match the container bind mount.
`startup_timeout_secs` defaults to 300 (1–3600); stop defaults to 15 (0–30).
The daemon appends `--model` as two literal arguments; configured model flags
are rejected. Arguments, environment and cwd are passed directly to the runner
(no shell); the runner clears inherited environment. The daemon adds a reserved
`LOCALBYTE_LAUNCH_ID` environment nonce to attribute uncertain start replies.

Server Start verifies exact Compose project/service/file/directory labels and
one existing container, then starts its service if stopped using
`up -d --no-recreate --no-build --no-deps`. Server Stop only stops the owned
process group and leaves the container running. Unmanaged llama processes,
container port listeners, and **any host GPU compute process** block inference
launch. Unavailable safety observations also block launch; no unmanaged process
is adopted or signalled by server controls.

Project/service Start starts containers only, **never inference**. Service Start
uses the same preservation/no-dependency flags; Project Start uses
`up -d --no-recreate --no-build` for the whole configured Compose project.
Project/service Stop first confirms owned servers stopped, then uses **Compose
`stop`, never `down`**. Failed owned cleanup aborts the Compose stop; already
stopped siblings are not restored. Stop may initialize an idle runner through its
singleton/ownership checks to confirm cleanup after a container restart. Stale
sockets are replaced only by the runner after it acquires its fixed locks; an
uncertainty marker still refuses initialization.

A project operation affects every service in its Compose file, including those
without environment controls. Individual service APIs allow only services with
configured environments. Required managed containers must already exist and
match labels; absent/unverified deployments are refused. Project Start can
create other services declared in the file; any changed container set is reported
as an identity change, never silently accepted or rolled back. Required external
networks/volumes are not provisioned by localbyte; raw Compose diagnostics are
returned. Review the entire external Compose file before exposing project controls.
Container IDs are checked before/after actions; unexpected recreation fails the
operation, clears stale readiness through fresh observation, and never replays
inference. External concurrent Docker/Compose controllers remain unsupported.

Runner install is content-addressed under `/tmp/localbyte/`, using a stable
`/tmp/localbyte/state` socket directory and the fixed singleton below. ELF
architecture/static linkage and installed SHA-256 are checked. Restarting the
daemon reconnects without starting/stopping workloads. Missing/unreachable
runners report ownership unknown; Start may initialize an idle runner only if
its singleton/uncertainty checks permit it. Never delete an uncertainty marker
just to retry. With no helper, even an apparently idle container is conservatively
shown as unknown until initialization. There is no automatic workload restoration.

Readiness requires a matching live runner generation **and** HTTP 200 from
`http://127.0.0.1:PORT/health`, followed by another liveness check. The published
port must match configuration. Failure/timeout attempts owned cleanup and reports
unconfirmed cleanup explicitly. Readiness deadlines exclude Compose/install
preparation; bounded in-flight Docker/HTTP calls and cleanup can finish after
the readiness budget. See the evidence document for bounds and limitations.

## HTTP and LAN safety

Local and multi-node API (configured IDs only, no editable launch input):

```text
GET  /api/v1/local/snapshot
POST /api/v1/local/environments/{id}/start                  body: {"version":"configured-id","model":"inventory-id","request_id":"uuid"}
POST /api/v1/local/environments/{id}/stop                   body: {"request_id":"uuid"}
POST /api/v1/local/projects/{id}/{start|stop}               body: {"request_id":"uuid"}
POST /api/v1/local/projects/{id}/services/{service}/{start|stop}  body: {"request_id":"uuid"}
GET  /api/v1/local/operations/{id}
GET  /api/v1/local/requests/{request_id}

GET  /api/v1/nodes
GET  /api/v1/nodes/{node}/snapshot
POST /api/v1/nodes/{node}/environments/{id}/start           body: {"version":"configured-id","model":"inventory-id","request_id":"uuid"}
POST /api/v1/nodes/{node}/environments/{id}/stop            body: {"request_id":"uuid"}
POST /api/v1/nodes/{node}/projects/{id}/{start|stop}        body: {"request_id":"uuid"}
POST /api/v1/nodes/{node}/projects/{id}/services/{service}/{start|stop}  body: {"request_id":"uuid"}
GET  /api/v1/nodes/{node}/operations/{id}
GET  /api/v1/nodes/{node}/requests/{request_id}
GET  /api/v1/events                                         SSE stream
```

POST mutation bodies accept an optional RFC 4122 UUID `request_id` (generated
by the UI for every submission); omitted `request_id` values are assigned a
fresh UUID by the owning daemon. `request_id` is deduplicated against a
canonical SHA-256 fingerprint of `{target, action, selection}` across active
operations and tombstones: repeating the same `request_id` with an identical
payload returns `202` with the existing operation record without re-executing,
while reusing a `request_id` with a different payload returns `409`
(`request_conflict`). Unresolved (`accepted`/`running`/`unknown`) records are
never evicted by completed operations (capped at 256 unresolved records and
4096 tombstones, returning `503` `storage_unavailable` if exhausted). Look up an
accepted or uncertain request via `/api/v1/local/requests/{request_id}` or
`/api/v1/nodes/{node}/requests/{request_id}` rather than re-sending mutations.

Status and error codes: `202` accepted mutation (with UUID operation ID),
`403` (`forbidden`) failed Host/Origin/JSON/header check, `404` (`not_found`)
unknown peer/environment/project/service/operation/request, `409`
(`environment_busy`, `request_conflict`, or `identity_conflict` for duplicate
`node_id`), `422` (`invalid_selection`) invalid selection/UUID/path segment or
unknown JSON field, `503` (`peer_offline`, `storage_unavailable`, or
`sse_limit_reached`), `504` (`peer_timeout_uncertain`) single-attempt one-hop
forwarding timeout/transport failure (uncertain outcome; never retried or queued),
and `502` (`invalid_peer_response`) oversized/malformed peer reply.

All operations within one project conservatively conflict, including sibling
environments/services; unrelated projects can progress concurrently. Acquisition
is project-first then environment-ID order, nonwaiting, with no command queue.
Snapshot includes `api_version`, `node_id`, `boot_id`, `revision`,
`observed_at`, `metrics`, `projects` and `environments` arrays with explicit
project/service identity and independent container/server state. Original
top-level environment fields remain as a compatibility view of the first
environment in ID order; new clients must use the arrays. The `metrics` object
(`HostMetrics`) reports `status` (`available`, `unavailable`, or
`unsupported`), `sampled_at` (Unix seconds, or `null` before the first sample),
`cpu` (`status`, `usage_percent`, `logical_cores`, optional `error`), `memory`
(`status`, `used_bytes`, `total_bytes`, optional `error`), and `gpus` (`status`,
per-device entries keyed by NVML `uuid` with `index`, `name`, `status`,
`utilization_percent`, `vram_used_bytes`, `vram_total_bytes`, and optional
`error`). An independent 2-second sampler OS thread (`localbyte-metrics`)
collects host CPU/RAM via `sysinfo` (returning `unavailable` during the initial
CPU warmup rather than zero) and NVIDIA GPU metrics via `nvml-wrapper`,
isolates collector panics with `catch_unwind`, and publishes `metrics_changed`
SSE events. Missing NVML or GPU telemetry reports `unsupported`/`unavailable`
explicitly—never zero—and never blocks workload management, which keeps its
separate fail-closed `nvidia-smi` GPU compute preflight.
Snapshot includes versions,
model IDs/paths/shard lists, requested selection and confirmed-ready active
selection. Model IDs are stable SHA-256 hashes of relative paths, not editable
paths. `{}` remains supported for starting the configured defaults. Every Start,
even the same selection, stops an existing owned server first, then starts the
selected combination. Failure leaves it stopped (or unknown if cleanup is
unconfirmed), never rolls back. Invalid IDs are rejected before disruption. Supply `Content-Type: application/json`
and `X-Localbyte-Request: 1`. Browser Origin must exactly match `http://Host`;
Host must appear in `node.allowed_hosts` or match a non-loopback IPv4
authority derived from `node.discovery_interfaces` when `node.listen` uses an
unspecified IP (or that IPv4). Bodies are limited to 1024 bytes;
there is no permissive CORS. UI/status assets include CSP and no-store headers.

Default binding is loopback. For LAN use, explicitly configure the listening
interface and allowed host authorities (or `discovery_interfaces` for IPv4 LAN
interfaces), then restrict the host firewall. **No authentication or TLS:**
these browser guards are not protection against a malicious LAN client. Do not
expose this service to the internet. Discovery (`_localbyte._tcp.local.` via
mDNS) and peer health probing (`GET /api/v1/local/snapshot` every 3 seconds)
are limited to IPv4 addresses on opted-in same-subnet interfaces; cross-subnet
and VPN discovery are out of scope. Peers are marked `offline` (with cached
snapshots labeled `stale`) after 3 consecutive failed probes and are never
queued commands. The existing llama inference endpoint has its own independent
security/CORS settings, which localbyte does not change or proxy.

`GET /api/v1/events` streams SSE invalidations (`snapshot_changed`,
`operation_changed`, `peer_changed`, `metrics_changed`, `resync_required`) with
a 32-subscriber limit, 64-event buffer, and 15-second keep-alive. The UI
subscribes first, resyncs `/api/v1/nodes` and `/api/v1/nodes/{node}/snapshot` on
events or reconnect, falls back to 10-second polling only while SSE is
disconnected, displays per-node CPU/RAM/GPU cards with explicit `Unavailable` /
`Unsupported` labels (never zero) and `STALE` badges when disconnected or stale,
offers manual `Check outcome` reconciliation via `/requests/{request_id}` on
uncertain errors, and never retries mutations. SIGINT/SIGTERM explicitly close SSE
and attempt mDNS goodbye with bounded drain/cleanup; crashed nodes can still leave
cached discovery conflicts until expiry. See the installation/recovery guide.

## Frontend development and verification

```sh
cd web
npm ci
npm run build       # TypeScript check + esbuild, embeds Preact in app.js
npm test            # fake-fetch request/guard/no-retry tests
cd ..
cargo fmt --all -- --check
cargo test --locked --workspace
cargo clippy --locked --workspace --all-targets -- -D warnings
cargo build --locked --release -p localbyte
```

`web/dist/` is checked in deliberately. Cargo embeds its three files with
`include_str!`, with no build-time or runtime Node dependency. Rebuild the web
assets after changing TypeScript/CSS/HTML and before building Rust. See
[validation](docs/05.slice2-validation.md) for a clean build with Node absent from
PATH and browser/real-model acceptance. No GPU/Docker access is used by workspace
unit/integration tests; the original runner tests use owned fake child processes.

## Standalone runner build and verification

```sh
cargo fmt --all -- --check
cargo test --locked --workspace
cargo clippy --locked --workspace --all-targets -- -D warnings
rustup target add x86_64-unknown-linux-musl
cargo build --locked --release --target x86_64-unknown-linux-musl -p localbyte-runner
# Harmless tests inside an EXISTING running x86_64 Linux container:
scripts/test-container.sh llama-cont-spark-env
```

The container test script refuses an existing `/tmp/localbyte-prototype`, copies
static binaries there, runs five tests, inspects processes before/after, and
removes its copied binaries and temporary state directories on success. The
persistent runtime lock directory and test-serialization lock are retained. On failure it leaves artifacts for
inspection. It never starts/stops/recreates the container, invokes Compose, or
launches llama.cpp. Requires writable executable `/tmp`, `/proc`, `/bin/sh`,
`/bin/sleep`, `ps`, and matching container exec user on every invocation. No
Python, Rust installation, Docker socket, or network port is needed inside.
Tests exercise the real production singleton and serialize via a separate test
`flock` (including across test binaries); they cannot run alongside a real runner
in the same `/tmp`. No production lock override or alternate test namespace exists.
See [actual validation results](docs/04.runner-prototype.md).

## Local smoke test (no Docker, no GPU)

```sh
cargo build --locked --release
R="$PWD/target/release/localbyte-runner"
D=$(mktemp -d /tmp/localbyte-demo.XXXXXX) # private 0700, same uid as runner
"$R" daemon "$D" &
RUNNER_PID=$!
# Wait for the socket; no workload is started automatically.
for i in $(seq 1 100); do [ -S "$D/runner.sock" ] && break; sleep 0.02; done
printf '%s\n' '{"protocol":1,"op":"start","launch":{"executable":"/bin/sleep","args":["60"],"env":{},"cwd":"/tmp","version":"fake-v1","model":"none"}}' | "$R" client "$D"
printf '%s\n' '{"protocol":1,"op":"status"}' | "$R" client "$D"
printf '%s\n' '{"protocol":1,"op":"stop","timeout_ms":1000}' | "$R" client "$D"
printf '%s\n' '{"protocol":1,"op":"shutdown","timeout_ms":1000}' | "$R" client "$D"
wait "$RUNNER_PID"
# Only remove this private state lock after confirmed daemon exit.
# Leave /tmp/localbyte-runner/runner.lock untouched.
rm "$D/runner.lock"
rmdir "$D"
```

For deployment in an existing container, copy the **musl** binary to a private
executable directory, create a **0700** state directory owned by the intended
exec user, then use `docker exec -d CONTAINER /path/runner daemon /private/state`.
Subsequent separate clients use:

```sh
printf '%s\n' '{"protocol":1,"op":"status"}' |
  docker exec -i CONTAINER /path/runner client /private/state
```

Do not use `-t`. A client disconnect/restart does not stop or restart its child.
Stopping the runner's child leaves the container running. Clients must use the
active daemon's state path. A second daemon is rejected even with a different
state path; after clean shutdown, either the same or a new state path can be used.

## Protocol v1

One newline-terminated JSON request and response per Unix stream connection:

- `{"protocol":1,"op":"status"}`
- `{"protocol":1,"op":"start","launch":{...}}` (complete example above)
- `{"protocol":1,"op":"stop","timeout_ms":1000}`
- `{"protocol":1,"op":"shutdown","timeout_ms":1000}`

`launch` requires absolute `executable` and `cwd`, an `args` array, complete `env`
map, and opaque `version`/`model` metadata. The child environment is **cleared**
first (set `PATH`, `LD_LIBRARY_PATH`, etc. explicitly when needed). There is no
shell interpretation, argument splitting, automatic `--model` append, or script
selection. Metadata does not validate executable/model paths. The test suite
explicitly launches `/bin/sh` as a fake workload; the runner never inserts it.

Responses contain `protocol`, `ok`, `error`, and optional `status`. Status includes
`state` (`stopped`, `running`, `stopping`, `error`), generation, owned pid, launch
metadata, exit code/signal, error, escalation flag, and diagnostics. **Running is
not ready.** The host daemon checks llama.cpp's health endpoint and owns
the startup deadline. Protocol mismatches are rejected without mutation. Client
exit codes: 0 success, 2 structured rejection, 1 transport/usage error.

Limits: 64 KiB input frame, 8 KiB serialized launch, 8 KiB raw diagnostic tail
(shared stdout/stderr; UTF-8 replacement may expand it), eight concurrent
connections, ~1-second server input deadline plus at most one socket-read timeout,
1-second reply write timeout. Excess connections are closed. Stop accepts
0–30000 ms, then allows up to two seconds each for leader and group exit
confirmation. Client response timeout is 35 seconds. Supply stdin's complete
newline-terminated request; an interactive stdin read can wait for input.
Conflicting requests return `busy` rather than waiting on the lifecycle lock;
status can also be busy. No command deduplication/replay is implemented: after
an uncertain outcome, query status instead of blindly resending start.

## Ownership and limitations

- One workload per runner. Start while owned work remains is rejected; switching
  requires explicit stop followed by start. Failed spawn leaves an error, not an
  automatic rollback/retry. Generation increments for accepted launch attempts
  and resets with a fresh runner.
- Direct child owns a new process group. Stop signals only that group, SIGTERM
  first and then SIGKILL. `waitid(WNOWAIT)` observes exit **without reaping**:
  the direct child's reserved PID pins its group ID through descendant cleanup,
  preventing numeric PID/PGID reuse from targeting an unrelated group. Only then
  is the child reaped. Natural leader exit also triggers remaining-group cleanup.
  `/proc` access/kill/cleanup errors are surfaced and do not authorize replacement.
- A persistent `/tmp/localbyte-runner/ownership.uncertain` marker is created and synced **before**
  spawn and removed only after confirmed cleanup (or known spawn failure).
  On an explicit Start, a replacement daemon holds both singleton locks and
  verifies the marker's boot ID, PID namespace identity and namespace init
  process start time. Only a different verified lifetime permits removal of a
  well-formed marker: the old namespace has ended, so its workloads cannot
  survive. A crash within the same lifetime remains blocked, even if the
  workload appears absent; no stale PID is signaled or adopted. Legacy markers
  (including state-local ones), malformed markers and inconclusive checks
  require separately approved manual migration. Existing legacy installations
  cannot recover automatically. No inference is launched on reboot or dashboard
  startup. SIGTERM/SIGINT attempt bounded cleanup; SIGKILL cannot.
  Runner integration tests use a separate runtime and must be run with
  `cargo test -p localbyte-runner --features test-runtime`; production builds
  ignore the test-only directory override.
- The container singleton is a nonblocking exclusive `flock` on the **fixed**
  `/tmp/localbyte-runner/runner.lock`, independent of caller-selected state paths.
  The runtime directory is created 0700 and must be owned by the exec user; its
  regular, single-link lock file is 0600 (symlinks are refused). All daemon modes
  acquire it before touching sockets and hold it through cleanup. A per-state
  lock additionally protects socket replacement. Kernel exit releases locks;
  lock inodes are deliberately retained. Never delete, rotate, remount, or
  replace runtime/lock paths while a daemon or uncertain workload may remain.
- **Supported scope:** one container with a stable, private writable `/tmp`, all
  runner execs using the same filesystem view and uid. All current runner
  invocations, including alternate state directories, share the fixed lock and
  uncertainty marker. Containers sharing `/tmp` conservatively conflict, even
  with separate network namespaces; host networking alone does not affect it.
  Private remounts/chroots, changed runtime mounts, or multiple filesystem views
  are unsupported. Precreate the runtime directory/lock with correct ownership
  if needed for non-root images. Stop/verify older runner versions before upgrade:
  old binaries do not participate in this fixed lock. This is cooperative process
  coordination, not protection against arbitrary malicious same-user processes
  or root, which can unlink locks or change namespaces.
- Existing non-socket paths and symlink state-directory endpoints are refused.
  Ancestors must also be trusted. Socket mode is 0600; its directory must be 0700.
  This is a same-user control interface permitting arbitrary executable launch,
  **not an authorization/sandbox boundary**.
- Cooperative non-daemonizing workloads only: descendants that deliberately
  escape their process group are not contained. This is not a cgroup supervisor.
  Orphan descendant zombies rely on container init reaping; only the direct
  child is reaped by the runner. Output is bounded memory, not persisted logs;
  ordering between stdout/stderr is not guaranteed. No rotation files or streams.
- No detection/adoption of pre-existing servers, port conflicts, readiness,
  startup timeout, or model validation. Inspect unmanaged workloads before using
  a real launch. Missing health checks must never be interpreted as ready.
- After ownership loss, inspect the exact container and processes manually;
  resolve any surviving workload yourself, then remove the marker **only when
  safety is verified**. Do not remove it just to retry and never use broad
  `pkill`. A marker cleanup error similarly blocks starts until repaired.
- Architecture deployment beyond tested x86_64 and read-only/noexec containers
  remain unsupported/unvalidated. Power-loss/live reboot acceptance and further
  privilege hardening remain pending. The daemon supplies durable operation UUIDs
  and x86_64 packaging; the standalone runner protocol itself does not deduplicate
  commands. Host daemon shutdown leaves the runner alone; **runner** shutdown
  still attempts owned workload cleanup.
