#!/bin/sh
# Rebuild and restart this workstation's Localbyte dashboard only.
set -eu
root=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
if [ -n "${LOCALBYTE_CONFIG:-}" ]; then
    exec "$root/build_deploy_run.sh" --config "$LOCALBYTE_CONFIG" "$@"
fi
exec "$root/build_deploy_run.sh" "$@"
