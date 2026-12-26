"""The kernel and image builder can request the same package concurrently."""

import fcntl
import subprocess
import tempfile
import threading
import unittest
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path
from unittest import mock

from tools import userland


class PackageCacheTests(unittest.TestCase):
    def setUp(self) -> None:
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.enterContext(mock.patch.object(userland, "BUILD_ROOT", Path(temp.name)))
        self.enterContext(mock.patch.object(userland, "find_readelf", return_value="readelf"))
        self.package = userland.load_package("base-layout")
        self.arch = userland.load_architecture("rv")

    def build(self) -> tuple[Path, str]:
        return userland.build_package(self.package, self.arch, 1, "test compiler")

    def test_concurrent_cold_builds_publish_once(self) -> None:
        # Hold the first builder until another caller actually contends for
        # the lock. No sleep or assumptions about host scheduling are needed.
        waiting = threading.Event()
        flock, run = fcntl.flock, subprocess.run

        def acquire(file, operation):
            try:
                flock(file, operation | fcntl.LOCK_NB)
            except BlockingIOError:
                waiting.set()
                flock(file, operation)

        def compile_package(*args, **kwargs):
            self.assertTrue(waiting.wait(timeout=5))
            return run(*args, **kwargs)

        with mock.patch.object(fcntl, "flock", side_effect=acquire), \
                mock.patch.object(subprocess, "run", side_effect=compile_package) as builder, \
                ThreadPoolExecutor(max_workers=2) as pool:
            first, second = pool.submit(self.build), pool.submit(self.build)
            self.assertEqual(first.result(), second.result())
            builder.assert_called_once()
        self.assertTrue((first.result()[0] / "etc/profile.d").is_dir())

    def test_failed_build_can_be_retried(self) -> None:
        with mock.patch.object(subprocess, "run", side_effect=subprocess.CalledProcessError(1, "build")):
            with self.assertRaises(subprocess.CalledProcessError):
                self.build()
        root, key = self.build()
        self.assertTrue((root / "etc/profile.d").is_dir())
        self.assertEqual((root.parent / ".complete").read_text().strip(), key)
