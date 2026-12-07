#!/bin/sh
# Build in a writable copy, retain releases, restart only an explicitly identified daemon.
set -eu
umask 077
root=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
config=${XDG_CONFIG_HOME:-"$HOME/.config"}/localbyte/config.toml
cache=${XDG_CACHE_HOME:-"$HOME/.cache"}/localbyte-build-run
replace_pid=
while [ "$#" -gt 0 ]; do
    case "$1" in
        --config) [ "$#" -ge 2 ] || exit 2; config=$2; shift 2 ;;
        --replace-pid) [ "$#" -ge 2 ] || exit 2; replace_pid=$2; shift 2 ;;
        -h|--help)
            echo "Usage: $0 [--config /absolute/config.toml] [--replace-pid PID]"
            echo 'Builds current sources, then starts only the dashboard. Never use sudo.'
            echo 'First restart of a manual daemon requires its explicit --replace-pid.'
            echo 'Requires Linux x86_64/glibc, Python 3.11+, npm, Cargo with x86_64 musl toolchain, readelf, flock; no tools are installed.'
            exit 0 ;;
        *) echo "Unknown argument: $1" >&2; exit 2 ;;
    esac
done
[ "$(id -u)" -ne 0 ] || { echo 'Do not run as root/sudo' >&2; exit 1; }
[ "$(uname -s):$(uname -m)" = Linux:x86_64 ] || { echo 'Linux x86_64 required' >&2; exit 1; }
case "$config:$cache" in /*:/*) ;; *) echo 'Config and cache paths must be absolute' >&2; exit 1 ;; esac
[ -f "$config" ] && [ -r "$config" ] || {
    printf 'Config file missing or unreadable: %s\nUse --config /absolute/path/to/config.toml to select an existing config.\n' "$config" >&2
    exit 1
}
for tool in python3 npm cargo readelf flock; do command -v "$tool" >/dev/null || exit 1; done
mkdir -p -- "$cache"
# Serialize this workflow. Does not replace the daemon's own state flock.
exec 9>"$cache/workflow.lock"
flock -n 9 || { echo 'Another build/run is active' >&2; exit 1; }
work=$(mktemp -d "$cache/build.XXXXXXXX")
echo "Build workspace: $work"
python3 -I - "$root" "$work/source" "$config" <<'PY'
import pathlib, shutil, sys, tomllib
root, destination, config = map(pathlib.Path, sys.argv[1:])
c = tomllib.loads(config.read_text())
assert c['node']['listen'] and c['node']['allowed_hosts'] and c['runner_binary'], 'Incomplete config'
assert not destination.resolve().is_relative_to(root.resolve()), 'Cache must be outside checkout'
shutil.copytree(root, destination, ignore=shutil.ignore_patterns('.git', 'target', 'node_modules', '__pycache__', 'graphify-out'))
PY
(cd "$work/source/web" && npm ci && npm run build)
# Fresh target prevents stale include_str! fingerprints for rebuilt frontend assets.
release="$cache/releases/$(date -u +%Y%m%dT%H%M%SZ)-${work##*.}"
mkdir -p -- "$cache/releases"
# One exact daemon + matching static runner + clean manual-install sidecar.
# Packaging failure occurs BEFORE any running daemon is signalled.
(cd "$work/source" && CARGO_TARGET_DIR="$work/target" sh scripts/package.sh "$release")
chmod 444 "$release/localbyte.tar.gz"
chmod 555 "$release/localbyte" "$release"
echo "Release retained: $release"
python3 -I - "$config" "$cache" "$release" "$replace_pid" <<'PY'
import hashlib, json, os, pathlib, select, signal, subprocess, sys, time, tomllib, urllib.request
config, cache, release = map(pathlib.Path, sys.argv[1:4])
c = tomllib.loads(config.read_text())
host, port = c['node']['listen'].rsplit(':', 1)
host = host.strip('[]')
host = {'0.0.0.0': '127.0.0.1', '::': '::1'}.get(host, host)
url = 'http://' + (f'[{host}]' if ':' in host else host) + ':' + port
record = cache / ('daemon-' + hashlib.sha256(os.fsencode(config)).hexdigest()[:16] + '.json')
def identity(pid):
    p = pathlib.Path(f'/proc/{pid}')
    exe = os.readlink(p / 'exe')
    args = (p / 'cmdline').read_bytes().rstrip(b'\0').split(b'\0')
    assert p.stat().st_uid == os.getuid() and pathlib.Path(exe).name == 'localbyte', 'Wrong PID owner/executable'
    assert len(args) == 3 and args[1:] == [b'--config', os.fsencode(config)] and os.path.realpath(os.fsdecode(args[0])) == exe, 'Wrong PID arguments/config'
    return dict(pid=pid, exe=exe, start=(p / 'stat').read_text().rsplit(')', 1)[1].split()[19],
                boot=pathlib.Path('/proc/sys/kernel/random/boot_id').read_text().strip())
def snapshot():
    request = urllib.request.Request(url + '/api/v1/local/snapshot', headers={'Host': c['node']['allowed_hosts'][0]})
    opener = urllib.request.build_opener(urllib.request.ProxyHandler({}))
    with opener.open(request, timeout=2) as response:
        return json.load(response)
def idle(value):
    if isinstance(value, dict):
        assert value.get('busy') is not True, 'Daemon is busy; retry when idle'
        if 'action' in value and 'id' in value:
            assert value.get('state') not in ('accepted', 'running'), 'Operation in progress; retry when idle'
        for item in value.values(): idle(item)
    elif isinstance(value, list):
        for item in value: idle(item)
old = json.loads(record.read_text()) if record.exists() else None
if old and not pathlib.Path(f'/proc/{old["pid"]}').exists():
    print(f'Removing stale daemon record: PID {old["pid"]} no longer exists', flush=True)
    record.unlink()
    old = None
if sys.argv[4]:
    assert old is None, 'Already tracked: omit --replace-pid'
    old = identity(int(sys.argv[4]))
node = None
if old:
    assert identity(old['pid']) == old, 'Stale/reused PID record; inspect manually'
    data = snapshot(); idle(data); node = data['node_id']
    print('Previous binary retained:', old['exe'], flush=True)
    fd = os.pidfd_open(old['pid'])
    try:
        assert identity(old['pid']) == old, 'PID identity changed'
        signal.pidfd_send_signal(fd, signal.SIGTERM)
        assert select.select([fd], [], [], 12)[0], 'Stop timed out; no SIGKILL sent'
    finally: os.close(fd)
    record.unlink(missing_ok=True)
log = cache / (release.name + '.log')
with log.open('ab') as stream:
    child = subprocess.Popen([str(release / 'localbyte'), '--config', str(config)], stdin=subprocess.DEVNULL,
                             stdout=stream, stderr=stream, start_new_session=True, close_fds=True)
# Linux /proc/cmdline may briefly be empty during exec.
for attempt in range(100):
    try: current = identity(child.pid); break
    except (OSError, AssertionError):
        if child.poll() is not None or attempt == 99: raise
        time.sleep(.02)
record.write_text(json.dumps(current))
print(f'PID: {child.pid}\nPID record: {record}\nLog: {log}', flush=True)
for attempt in range(50):
    assert child.poll() is None, f'Daemon exited; inspect {log}. Old release/config/state retained.'
    try:
        data = snapshot()
        assert node is None or data['node_id'] == node, 'Node ID changed'
        print(f'Dashboard: {url}/\nRunner unchanged: {c["runner_binary"]}')
        break
    except (OSError, ValueError, AssertionError):
        if attempt == 49: raise
        time.sleep(.2)
PY
