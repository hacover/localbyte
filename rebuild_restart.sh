#!/bin/sh
# Rebuild and restart this workstation's Localbyte dashboard only.
set -eu
root=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
exec "$root/build_deploy_run.sh" \
  --config "${LOCALBYTE_CONFIG:-$HOME/localbyte-builds/def5f5f-slice6/config.example.toml}" "$@"
