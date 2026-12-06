# SPDX-License-Identifier: MIT
"""How long a release check may wait for a built executable to answer.

A Mac runs an executable built for its other architecture through binary
translation, and the first launch of each executable translates all of it
before the program starts. On a slow runner that first launch alone has taken
longer than the 10 seconds a native executable needs, so a check that runs a
foreign-architecture build waits longer for it. The limit still stops a
program that hangs.
"""

import platform
import struct
from pathlib import Path

NATIVE_SECONDS = 10
TRANSLATED_SECONDS = 120

# Mach-O CPU types (mach/machine.h). arm64e shares the arm64 type.
_CPU_TYPES = {0x01000007: 'x86_64', 0x0100000C: 'arm64'}
_MACHINES = {'x86_64': 'x86_64', 'amd64': 'x86_64', 'arm64': 'arm64', 'aarch64': 'arm64'}
_THIN_MAGIC = (b'\xcf\xfa\xed\xfe', b'\xce\xfa\xed\xfe')  # 64- and 32-bit, little-endian
_FAT_MAGIC = {b'\xca\xfe\xba\xbe': 20, b'\xca\xfe\xba\xbf': 32}  # entry size per format
_MAX_FAT_ENTRIES = 32


def macho_architectures(path):
    """The architectures a Mach-O executable holds, or None for any other file."""
    with Path(path).open('rb') as file:
        header = file.read(8)
        if len(header) < 8:
            return None
        if header[:4] in _THIN_MAGIC:
            (cpu,) = struct.unpack('<I', header[4:8])
            return {_CPU_TYPES.get(cpu, f'cpu-{cpu:#x}')}
        entry_size = _FAT_MAGIC.get(header[:4])
        if entry_size is None:
            return None
        (count,) = struct.unpack('>I', header[4:8])
        if count == 0 or count > _MAX_FAT_ENTRIES:
            return None
        entries = file.read(count * entry_size)
        if len(entries) < count * entry_size:
            return None
    cpus = (struct.unpack('>I', entries[i * entry_size:i * entry_size + 4])[0] for i in range(count))
    return {_CPU_TYPES.get(cpu, f'cpu-{cpu:#x}') for cpu in cpus}


def launch_timeout(path, machine=None):
    """Seconds to allow `path` to answer: longer when this machine must translate it."""
    host = _MACHINES.get((machine or platform.machine()).lower())
    architectures = macho_architectures(path)
    if host is None or architectures is None or host in architectures:
        return NATIVE_SECONDS
    return TRANSLATED_SECONDS
