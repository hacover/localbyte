#!/bin/sh
# Build a native Linux daemon (embedded web/dist) plus one static container runner.
set -eu
[ "$#" -eq 1 ] || { echo "usage: $0 NEW_OUTPUT_DIRECTORY" >&2; exit 2; }
case "$1" in /*) ;; *) echo 'Output directory must be absolute' >&2; exit 2;; esac
root=$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd)
case "$(uname -m)" in
 x86_64) target=x86_64-unknown-linux-musl;;
 *) echo 'Only native x86_64 Linux packages are validated; refusing unsupported architecture' >&2; exit 1;;
esac
[ "$(uname -s)" = Linux ] || exit 1
[ ! -e "$1" ] || { echo 'Output already exists; refusing overwrite' >&2; exit 1; }
cd "$root"
cargo build --locked --release --target x86_64-unknown-linux-gnu -p localbyte
cargo build --locked --release --target "$target" -p localbyte-runner
# No npm invocation: the reviewed, committed web/dist assets are embedded by Cargo.
mkdir -m 700 -- "$1"
cp "${CARGO_TARGET_DIR:-target}/x86_64-unknown-linux-gnu/release/localbyte" "$1/localbyte"
cp "${CARGO_TARGET_DIR:-target}/$target/release/localbyte-runner" "$1/localbyte-runner"
cp config.example.toml "$1/config.example.toml"
cp scripts/install.py "$1/install.py"
cp scripts/localbyte.service.in "$1/localbyte.service.in"
cp docs/13.restart-safe-daily-use.md "$1/INSTALL.md"
printf '%s\n' 'linux-x86_64 native daemon; x86_64-unknown-linux-musl static runner' > "$1/PLATFORM"
(cd "$1" && sha256sum localbyte localbyte-runner config.example.toml install.py localbyte.service.in INSTALL.md PLATFORM > SHA256SUMS)
echo "Package created at $1; review INSTALL.md. Nothing installed or started."
