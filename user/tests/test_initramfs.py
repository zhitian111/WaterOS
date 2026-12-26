from __future__ import annotations

import os
import stat
import tempfile
import unittest
from pathlib import Path

from tools import initramfs, userland


class InitramfsTests(unittest.TestCase):
    def setUp(self) -> None:
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.root = Path(temp.name) / "initramfs"
        self.package = Path(temp.name) / "package"
        self.root.mkdir()
        (self.root / "init").write_bytes(b"#!/bin/sh\n")
        (self.root / "etc").mkdir()
        (self.root / "etc/inittab").write_bytes(b"::sysinit:/etc/init.sh\n")
        binary = self.package / "bin/busybox"
        for directory, names in initramfs.APPLETS.items():
            parent = self.package / directory
            parent.mkdir(parents=True, exist_ok=True)
            for name in names:
                (parent / name).symlink_to(os.path.relpath(binary, parent))
        binary.write_bytes(b"test binary")

    def test_newc_layout(self) -> None:
        archive = initramfs.pack(self.root, self.package)
        self.assertEqual(len(archive) % 512, 0)
        entries = {}
        offset = 0
        while True:
            self.assertEqual(archive[offset:offset + 6], b"070701")
            fields = [int(archive[pos:pos + 8], 16)
                      for pos in range(offset + 6, offset + 110, 8)]
            self.assertEqual(fields[2:4], [0, 0])
            offset += 110
            end = offset + fields[11]
            self.assertEqual(archive[end - 1], 0)
            name = archive[offset:end - 1].decode()
            offset = (end + 3) & ~3
            end = offset + fields[6]
            data = archive[offset:end]
            offset = (end + 3) & ~3
            if name == "TRAILER!!!":
                self.assertFalse(any(archive[offset:]))
                break
            self.assertNotIn(name, entries)
            if "/" in name:
                self.assertTrue(stat.S_ISDIR(entries[name.rsplit("/", 1)[0]][0]))
            entries[name] = (fields[1], data)
        self.assertEqual(entries["bin/busybox"], (stat.S_IFREG | 0o755, b"test binary"))
        self.assertEqual(entries["init"], (stat.S_IFREG | 0o755, b"#!/bin/sh\n"))
        self.assertEqual(entries["etc/inittab"][0], stat.S_IFREG | 0o644)
        self.assertEqual(entries["bin/sh"], (stat.S_IFLNK | 0o777, b"busybox"))
        self.assertEqual(entries["sbin/switch_root"][1], b"../bin/busybox")
        self.assertTrue(stat.S_ISDIR(entries["newroot"][0]))
        os.utime(self.root / "init", times=(12345, 12345))
        self.assertEqual(archive, initramfs.pack(self.root, self.package))

    def test_additional_installed_applets(self) -> None:
        (self.package / "usr/bin/awk").symlink_to("../../bin/busybox")
        self.assertIn(b"usr/bin/awk\0", initramfs.pack(self.root, self.package))

    def test_missing_init(self) -> None:
        (self.root / "init").unlink()
        with self.assertRaisesRegex(userland.UserlandError, "missing regular file"):
            initramfs.pack(self.root, self.package)

    def test_missing_applet(self) -> None:
        (self.package / "bin/sh").unlink()
        with self.assertRaisesRegex(userland.UserlandError, "bin/sh"):
            initramfs.pack(self.root, self.package)

    def test_overlay_cannot_replace_busybox(self) -> None:
        (self.root / "bin").mkdir()
        (self.root / "bin/sh").touch()
        with self.assertRaisesRegex(userland.UserlandError, "reserved"):
            initramfs.pack(self.root, self.package)
