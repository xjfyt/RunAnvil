"""Exercise compatibility checks even when the current host targets another OS."""

from pathlib import Path
import struct
import tempfile
import unittest
from unittest.mock import patch

import compat


class CompatibilityTest(unittest.TestCase):
    def setUp(self):
        directory = tempfile.TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        self.program = Path(directory.name) / "tool"

    def inspect(self, data, platform):
        self.program.write_bytes(data)
        return compat.inspect_program(self.program, platform)

    def test_windows(self):
        data = bytearray(256)
        data[:2] = b"MZ"
        struct.pack_into("<I", data, 60, 128)
        struct.pack_into("<4sH", data, 128, b"PE\0\0", 0x8664)
        struct.pack_into("<HH", data, 150, 2, 0x20b)
        struct.pack_into("<HH", data, 200, 10, 0)
        self.assertEqual(self.inspect(data, "windows-x86_64")["subsystemVersion"], "10.0")
        with self.assertRaises(ValueError):
            self.inspect(data, "windows-aarch64")
        struct.pack_into("<HH", data, 200, 11, 0)
        with self.assertRaises(ValueError):
            self.inspect(data, "windows-x86_64")

    def test_macos(self):
        def data(minimum, library=b"/usr/lib/libSystem.B.dylib"):
            load = struct.pack("<6I", 0x32, 24, 1, minimum << 16, 0, 0)
            load += struct.pack("<6I40s", 0xc, 64, 24, 0, 0, 0, library)
            return struct.pack("<8I", 0xfeedfacf, 0x100000c, 0, 2, 2, len(load), 0, 0) + load

        self.assertEqual(self.inspect(data(12), "macos-aarch64")["deploymentTarget"], "12.0.0")
        for bad in [data(14), data(12, b"/opt/local/libjq.dylib"), data(12)[:-1]]:
            with self.assertRaises(ValueError):
                self.inspect(bad, "macos-aarch64")

    @patch.object(compat.sys, "platform", "linux")
    @patch.object(compat.subprocess, "check_output")
    def test_elf(self, readelf):
        data = struct.pack("<16sHH", b"\x7fELF\x02\x01", 3, 62)
        readelf.return_value = "LOAD"
        self.assertTrue(self.inspect(data, "linux-x86_64")["static"])
        dynamic = ("LOAD\n[Requesting program interpreter: /lib64/ld-linux-x86-64.so.2]\n"
                   "(NEEDED) Shared library: [libc.so.6]\nGLIBC_2.28")
        readelf.return_value = dynamic
        with self.assertRaises(ValueError):
            self.inspect(data, "linux-x86_64")
        self.program = self.program.with_name("astgrep")
        self.assertEqual(self.inspect(data, "linux-x86_64")["maxGlibc"], "2.28")
        for bad in [dynamic + " GLIBC_2.29", dynamic.replace("libc.so", "other.so"),
                    dynamic.replace("/lib64", "/opt")]:
            readelf.return_value = bad
            with self.assertRaises(ValueError):
                self.inspect(data, "linux-x86_64")


if __name__ == "__main__":
    unittest.main()
