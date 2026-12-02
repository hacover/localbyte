#!/usr/bin/env bash
# Harmless owned workloads only. Does not invoke llama-server or Compose.
set -euo pipefail
cd "$(dirname "$0")/.."
container=${1:?usage: scripts/test-container.sh CONTAINER_NAME_OR_ID}
root=/tmp/localbyte-prototype
target=x86_64-unknown-linux-musl
[[ $(docker exec "$container" uname -m) == x86_64 ]] || { echo 'x86_64 only in this test script' >&2; exit 1; }
# Fail rather than reuse/delete an existing path, regardless of who created it.
docker exec "$container" sh -c 'test ! -e /tmp/localbyte-prototype && mkdir -m 700 /tmp/localbyte-prototype'
echo 'Workloads before test (inspection only):'
docker exec "$container" ps -eo pid,ppid,pgid,state,args
cargo build --locked --release --target "$target"
cargo test --locked --workspace --target "$target" --no-run
docker cp "target/$target/release/localbyte-runner" "$container:$root/runner"
for suite in lifecycle cleanup; do
    binaries=()
    for binary in target/"$target"/debug/deps/"$suite"-*; do
        [[ -f $binary && -x $binary ]] && binaries+=("$binary")
    done
    [[ ${#binaries[@]} == 1 ]] || { echo "Expected one $suite binary; clean target artifacts and retry" >&2; exit 1; }
    docker cp "${binaries[0]}" "$container:$root/$suite-tests"
    docker exec -e RUNNER_BIN="$root/runner" -e RUNNER_TEST_ROOT="$root" \
        "$container" "$root/$suite-tests" --nocapture --test-threads=1
done
echo 'Workloads after test (inspection only):'
docker exec "$container" ps -eo pid,ppid,pgid,state,args
# Only named files created above. On failure leave artifacts for manual inspection.
docker exec "$container" rm "$root/runner" "$root/lifecycle-tests" "$root/cleanup-tests"
docker exec "$container" rmdir "$root"
