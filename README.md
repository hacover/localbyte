# localbyte — runner prototype

Linux-only Rust proof of concept for the in-container supervisor in
[the design](docs/02.technical-design.md). **Not the workstation daemon or full
localbyte application.** No UI, Compose changes, discovery, health checking,
model loading, or GPU inference is implemented.

## Build and verify

```sh
cargo fmt --all -- --check
cargo test --locked --workspace
cargo clippy --locked --workspace --all-targets -- -D warnings
rustup target add x86_64-unknown-linux-musl
cargo build --locked --release --target x86_64-unknown-linux-musl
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
not ready.** A future host daemon must check llama.cpp's health endpoint and own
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
  Another daemon refuses to start if a crashed runner left this marker, even
  when it is given a different state directory. Legacy state-local markers are
  also refused when the supplied state path contains one. This
  deliberately trades availability for safety: it never adopts or signals a
  process from a stale PID file. SIGTERM/SIGINT of the daemon attempt bounded
  cleanup; SIGKILL cannot. Reconnecting clients are supported, runner crash
  recovery/adoption is not.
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
- Architecture deployment beyond tested x86_64, read-only/noexec containers,
  daemon crash durability against power loss, operation UUIDs, packaging and
  privilege hardening remain future work. No frontend or host daemon is implied.
