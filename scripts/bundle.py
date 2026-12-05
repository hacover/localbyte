#!/usr/bin/env python3
"""Assemble an explicit allowlist into a new release; never read active settings."""
import gzip
import hashlib
from pathlib import Path
import re
import shutil
import struct
import subprocess
import sys
import tarfile

NAMES = ('localbyte', 'localbyte-runner', 'config.example.toml', 'install.py',
         'localbyte.service.in', 'INSTALL.md', 'PLATFORM')


def assemble(daemon, runner, output):
    root = Path(__file__).resolve().parent
    data = runner.read_bytes()
    if len(data) < 64 or data[:6] != b'\x7fELF\x02\x01' or struct.unpack_from('<H', data, 18)[0] != 62:
        raise ValueError('Runner must be x86_64 ELF')
    offset = struct.unpack_from('<Q', data, 32)[0]
    size, count = struct.unpack_from('<HH', data, 54)
    if size < 4 or count == 0 or offset + size * count > len(data):
        raise ValueError('Invalid runner program headers')
    if any(struct.unpack_from('<I', data, offset + i * size)[0] == 3 for i in range(count)):
        raise ValueError('Runner must be static (no INTERP)')
    runner_dynamic = subprocess.check_output(['readelf', '-d', str(runner)], text=True)
    if '(NEEDED)' in runner_dynamic:
        raise ValueError('Runner must not require shared libraries')
    header = subprocess.check_output(['readelf', '-h', str(daemon)], text=True)
    if 'Advanced Micro Devices X86-64' not in header:
        raise ValueError('Daemon must be x86_64')
    versions = subprocess.check_output(['readelf', '--version-info', str(daemon)], text=True)
    dynamic = subprocess.check_output(['readelf', '-d', str(daemon)], text=True)
    program = subprocess.check_output(['readelf', '-l', str(daemon)], text=True)
    symbols = sorted(set(re.findall(r'\b(?:GLIBC|GCC)_[0-9.]+', versions)))
    libraries = re.findall(r'Shared library: \[([^\]]+)\]', dynamic)
    interpreter = re.findall(r'Requesting program interpreter: ([^\]]+)', program)
    if not interpreter or not any(s.startswith('GLIBC_') for s in symbols):
        raise ValueError('Daemon must use glibc runtime')
    output.mkdir(mode=0o700)  # refuses overwrite
    shutil.copyfile(daemon, output / 'localbyte')
    shutil.copyfile(runner, output / 'localbyte-runner')
    for name in ('install.py', 'localbyte.service.in', 'INSTALL.md'):
        shutil.copyfile(root / name, output / name)
    shutil.copyfile(root / 'config.template.toml', output / 'config.example.toml')
    (output / 'PLATFORM').write_text('localbyte-distribution-v1\nlinux-x86_64-glibc\nrunner=x86_64-unknown-linux-musl\n'
        + 'interpreter=' + ','.join(interpreter) + '\nlibraries=' + ','.join(libraries)
        + '\nrequired-symbol-versions=' + ','.join(symbols) + '\n')
    for name in ('localbyte', 'localbyte-runner'):
        (output / name).chmod(0o700)
    (output / 'SHA256SUMS').write_text(''.join(
        f'{hashlib.sha256((output / name).read_bytes()).hexdigest()}  {name}\n' for name in NAMES))
    # Fixed order/metadata; no directory traversal or recursive input glob.
    with (output / 'localbyte.tar.gz').open('xb') as raw:
        with gzip.GzipFile(filename='', mode='wb', fileobj=raw, mtime=0) as compressed:
            with tarfile.open(fileobj=compressed, mode='w', format=tarfile.USTAR_FORMAT) as archive:
                for name in (*NAMES, 'SHA256SUMS'):
                    info = archive.gettarinfo(str(output / name), arcname=name)
                    info.mode = 0o700 if name in ('localbyte', 'localbyte-runner') else 0o600
                    info.uid = info.gid = info.mtime = 0
                    info.uname = info.gname = ''
                    with (output / name).open('rb') as stream:
                        archive.addfile(info, stream)


if __name__ == '__main__':
    if len(sys.argv) != 4:
        sys.exit('usage: bundle.py DAEMON STATIC_RUNNER NEW_OUTPUT_DIRECTORY')
    assemble(*map(Path, sys.argv[1:]))
