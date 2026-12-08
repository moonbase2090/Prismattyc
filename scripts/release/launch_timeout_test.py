# SPDX-License-Identifier: MIT
"""Tests for the launch limit release checks give a built executable."""
import struct
import sys
import tempfile
import unittest
from pathlib import Path

from launch_timeout import launch_timeout, macho_architectures

X86_64 = 0x01000007
ARM64 = 0x0100000C


def thin(cpu):
    # mach_header_64: magic, cputype, cpusubtype, filetype (MH_EXECUTE), then zeros.
    return struct.pack('<IIII', 0xFEEDFACF, cpu, 0, 2) + bytes(16)


def fat(*cpus):
    # fat_header then one fat_arch per slice: cputype, cpusubtype, offset, size, align.
    entries = b''.join(struct.pack('>IIIII', cpu, 0, 4096 * (i + 1), 64, 12) for i, cpu in enumerate(cpus))
    return struct.pack('>II', 0xCAFEBABE, len(cpus)) + entries


class LaunchTimeoutTests(unittest.TestCase):
    def setUp(self):
        self.directory = tempfile.TemporaryDirectory()
        self.addCleanup(self.directory.cleanup)

    def write(self, name, data):
        path = Path(self.directory.name) / name
        path.write_bytes(data)
        return path

    def test_reads_the_architecture_of_a_thin_executable(self):
        self.assertEqual(macho_architectures(self.write('x86', thin(X86_64))), {'x86_64'})
        self.assertEqual(macho_architectures(self.write('arm', thin(ARM64))), {'arm64'})

    def test_reads_every_slice_of_a_universal_executable(self):
        self.assertEqual(macho_architectures(self.write('both', fat(X86_64, ARM64))), {'x86_64', 'arm64'})

    def test_other_files_are_not_mach_o(self):
        for name, data in (
            ('elf', b'\x7fELF\x02\x01\x01' + bytes(32)),
            ('script', b'#!/bin/sh\necho pmux 1.0\n'),
            ('short', b'\xcf\xfa'),
            ('truncated-fat', struct.pack('>II', 0xCAFEBABE, 2) + bytes(20)),
        ):
            with self.subTest(name=name):
                self.assertIsNone(macho_architectures(self.write(name, data)))

    def test_a_foreign_architecture_gets_the_translated_limit(self):
        x86 = self.write('x86', thin(X86_64))
        arm = self.write('arm', thin(ARM64))
        # A slow runner's first translated launch has taken more than 10 s.
        self.assertGreaterEqual(launch_timeout(x86, machine='arm64'), 60)
        self.assertGreaterEqual(launch_timeout(arm, machine='x86_64'), 60)

    def test_a_native_or_universal_executable_keeps_the_native_limit(self):
        x86 = self.write('x86', thin(X86_64))
        arm = self.write('arm', thin(ARM64))
        both = self.write('both', fat(X86_64, ARM64))
        self.assertEqual(launch_timeout(arm, machine='arm64'), 10)
        self.assertEqual(launch_timeout(x86, machine='AMD64'), 10)
        self.assertEqual(launch_timeout(both, machine='arm64'), 10)
        self.assertEqual(launch_timeout(both, machine='x86_64'), 10)

    def test_other_platforms_keep_the_native_limit(self):
        elf = self.write('elf', b'\x7fELF\x02\x01\x01' + bytes(32))
        self.assertEqual(launch_timeout(elf, machine='aarch64'), 10)
        self.assertEqual(launch_timeout(self.write('x86', thin(X86_64)), machine='riscv64'), 10)

    @unittest.skipUnless(sys.platform == 'darwin', 'system executables are Mach-O only on macOS')
    def test_reads_a_system_executable(self):
        self.assertIn('arm64', macho_architectures('/usr/bin/true'))


if __name__ == '__main__':
    unittest.main()
