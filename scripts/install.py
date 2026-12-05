#!/usr/bin/env python3
"""Non-destructive per-user installer. Never enables/starts/stops a service."""
import hashlib
import os
from pathlib import Path
import stat
import subprocess
import sys
import tarfile


def fail(message):
    raise SystemExit(message)


def directory(path, private=False):
    if path.is_symlink():
        fail(f"Refusing symlink directory: {path}")
    if not path.exists():
        directory(path.parent)
        path.mkdir(mode=0o700)
    info = path.stat()
    if not stat.S_ISDIR(info.st_mode) or info.st_uid != os.getuid():
        fail(f"Directory must be owned by this user: {path}")
    if stat.S_IMODE(info.st_mode) & 0o022:
        fail(f"Directory must not be group/world writable: {path}")
    if private and stat.S_IMODE(info.st_mode) & 0o077:
        fail(f"Private directory must already have mode 0700: {path}")


def create(path, content, mode):
    # O_EXCL also refuses dangling symlinks. Never truncate an existing path.
    fd = os.open(path, os.O_WRONLY | os.O_CREAT | os.O_EXCL | os.O_NOFOLLOW, mode)
    with os.fdopen(fd, "wb") as stream:
        stream.write(content)
        stream.flush()
        os.fsync(stream.fileno())


def main():
    if len(sys.argv) != 2 or sys.argv[1] not in ("install", "uninstall"):
        fail("usage: python3 install.py {install|uninstall} (from an extracted package)")
    if os.getuid() == 0:
        fail("Run as the intended developer user, never root/sudo")
    if sys.platform != "linux" or os.uname().machine != "x86_64":
        fail("This bundle supports Linux x86_64 only")
    home = Path.home()
    directory(home)
    source = Path(__file__).resolve().parent
    # Verify the bundle before calculating/installing any paths.
    names = ("localbyte", "localbyte-runner", "config.example.toml", "localbyte.service.in")
    sums = {}
    for line in (source / "SHA256SUMS").read_text().splitlines():
        digest, name = line.split(maxsplit=1)
        sums[name.strip()] = digest
    for name in names:
        if name not in sums:
            fail(f"Missing package checksum: {name}")
    for name, digest in sums.items():
        if Path(name).name != name or (source / name).is_symlink():
            fail("Invalid package checksum path")
        if hashlib.sha256((source / name).read_bytes()).hexdigest() != digest:
            fail(f"Package checksum mismatch: {name}")
    archive = source / "localbyte.tar.gz"
    if archive.exists() or archive.is_symlink():
        if archive.is_symlink():
            fail("Refusing symlink archive")
        # Only redistribute the exact verified extracted package, never a stale sidecar.
        expected = set(sums) | {"SHA256SUMS"}
        with tarfile.open(archive, "r:gz") as bundle:
            members = bundle.getmembers()
            if len(members) != len(expected) or {m.name for m in members} != expected:
                fail("Sidecar contents differ from extracted package")
            for member in members:
                if not member.isfile() or bundle.extractfile(member).read() != (source / member.name).read_bytes():
                    fail("Sidecar differs from extracted package")
    release = hashlib.sha256((source / "SHA256SUMS").read_bytes()).hexdigest()[:20]
    unit_content = (source / "localbyte.service.in").read_text().replace("@RELEASE@", release).encode()
    unit = home / ".config/systemd/user/localbyte.service"
    base = home / ".local/share/localbyte"
    destination = base / "releases" / release
    if sys.argv[1] == "uninstall":
        for parent in (home / ".config", home / ".config/systemd", unit.parent):
            if not parent.exists():
                fail(f"Missing unit directory: {parent}")
            directory(parent)
        # Do not stop or disable anything implicitly, including an unrelated unit.
        for query in ("is-active", "is-enabled"):
            result = subprocess.run(["systemctl", "--user", query, "localbyte.service"],
                                    capture_output=True, text=True, check=False, timeout=5)
            if result.stdout.strip() not in ("inactive", "failed", "disabled"):
                fail("First explicitly stop and disable localbyte.service; user systemd must be reachable")
        if unit.is_symlink() or unit.read_bytes() != unit_content:
            fail("Unit differs from this package; refusing to remove it")
        unit.unlink()
        print("Unit removed. Run: systemctl --user daemon-reload")
        print("Config, state, release binaries and workloads were preserved.")
        return
    # Reject all collisions before writing. There is intentionally no --force.
    config_dir = home / ".config/localbyte"
    example = config_dir / "config.example.toml"
    for path in (unit, destination, example):
        if path.exists() or path.is_symlink():
            fail(f"Already exists; refusing overwrite: {path}")
    for path in (home / ".local", home / ".local/share", home / ".config",
                 home / ".config/systemd", unit.parent):
        directory(path)
    directory(base, private=True)
    directory(base / "releases", private=True)
    directory(config_dir, private=True)
    directory(destination, private=True)
    for name in ("localbyte", "localbyte-runner"):
        create(destination / name, (source / name).read_bytes(), 0o700)
    if archive.exists():
        create(destination / "localbyte.tar.gz", archive.read_bytes(), 0o400)
    # A reviewed example, NOT an active config. Existing config.toml is untouched.
    text = (source / "config.example.toml").read_text()
    text = text.replace("/ws/localbyte/target/x86_64-unknown-linux-musl/release/localbyte-runner",
                        str(destination / "localbyte-runner"))
    text = text.replace("@RUNNER_BINARY@", str(destination / "localbyte-runner"))
    create(example, text.encode(), 0o600)
    create(unit, unit_content, 0o600)
    print(f"Installed {destination}; no service was enabled or started.")
    print(f"Review {example}; create config.toml with mode 0600 only if absent.")
    print("Then explicitly run: systemctl --user daemon-reload")
    print("Start now only: systemctl --user start localbyte.service")
    print("Enable future login startup only: systemctl --user enable localbyte.service")


if __name__ == "__main__":
    main()
