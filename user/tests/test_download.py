"""Executable checks of package inputs. All network responses are local fixtures."""

import concurrent.futures
import hashlib
import io
import json
import os
import runpy
import sys
import tarfile
import tempfile
import threading
import tomllib
import unittest
from pathlib import Path
from unittest import mock

from tools import download

PACKAGES = Path(__file__).resolve().parents[1] / "packages"
URL = "https://example.invalid/source"
PAYLOAD = b"verified source"
PIN = hashlib.sha256(PAYLOAD).hexdigest()


class DownloadTests(unittest.TestCase):
    def setUp(self) -> None:
        temporary = self.enterContext(tempfile.TemporaryDirectory())
        self.root = Path(temporary)
        self.cache = self.root / "cache.tar.gz"
        self.enterContext(mock.patch.dict(os.environ, {"WOS_OFFLINE": "0"}))
        self.network = self.enterContext(mock.patch.object(download.urllib.request, "urlopen"))

    def test_offline_rehashes_without_network_or_removing_corrupt_data(self) -> None:
        os.environ["WOS_OFFLINE"] = "1"
        with self.assertRaisesRegex(RuntimeError, r"WOS_OFFLINE=1: missing .*cache.tar.gz"):
            download.fetch(URL, self.cache, PIN)
        self.cache.write_bytes(PAYLOAD)
        self.assertEqual(download.fetch(URL, self.cache, PIN), self.cache)
        self.cache.write_bytes(b"truncated")
        with self.assertRaisesRegex(RuntimeError, rf"checksum mismatch.*{PIN}"):
            download.fetch(URL, self.cache, PIN)
        self.assertEqual(self.cache.read_bytes(), b"truncated")
        self.network.assert_not_called()

    def test_malformed_pins_and_out_of_tree_names_are_rejected_before_download(self) -> None:
        with self.assertRaisesRegex(ValueError, "invalid SHA-256"):
            download.Source("archive", URL, "")
        with self.assertRaisesRegex(ValueError, "cache filename"):
            download.Source("../outside", URL, PIN)
        source = download.Source("archive", URL, PIN)
        with self.assertRaisesRegex(ValueError, "source directory"):
            download.prepare_sources({}, self.root, {"../outside": source})
        conflict = download.Source("archive", URL, "0" * 64)
        with self.assertRaisesRegex(ValueError, "conflicting checksums"):
            download.prepare_sources({}, self.root, {"project": source, "dependency": conflict})
        self.network.assert_not_called()

    def test_mismatch_and_interruption_preserve_the_previous_file(self) -> None:
        class Interrupted(io.BytesIO):
            def read(self, size: int = -1) -> bytes:
                if self.tell():
                    raise OSError("connection lost")
                return super().read(size)

        self.cache.write_bytes(b"previous release")
        self.network.side_effect = [io.BytesIO(b"wrong"), Interrupted(b"prefix"), io.BytesIO(PAYLOAD)]
        for failure in ("checksum mismatch", "connection lost"):
            with self.assertRaisesRegex(RuntimeError, failure):
                download.fetch(URL, self.cache, PIN)
            self.assertEqual(self.cache.read_bytes(), b"previous release")
            self.assertEqual(list(self.root.iterdir()), [self.cache])
        download.fetch(URL, self.cache, PIN)
        self.assertEqual(self.cache.read_bytes(), PAYLOAD)
        download.fetch(URL, self.cache, PIN)
        self.assertEqual(self.network.call_count, 3)

    def test_two_architectures_can_publish_the_same_input(self) -> None:
        both_started = threading.Barrier(2, timeout=5)

        def response(*args, **kwargs):
            both_started.wait()
            self.assertFalse(self.cache.exists())
            # Both transfers enter before either may publish.
            both_started.wait()
            return io.BytesIO(PAYLOAD)

        self.network.side_effect = response
        with concurrent.futures.ThreadPoolExecutor(max_workers=2) as pool:
            futures = [pool.submit(download.fetch, URL, self.cache, PIN) for _ in range(2)]
            for future in futures:
                self.assertEqual(future.result(), self.cache)
        self.assertEqual(list(self.root.iterdir()), [self.cache])
        self.assertEqual(self.cache.read_bytes(), PAYLOAD)

    def test_all_recipes_honor_an_empty_offline_cache(self) -> None:
        os.environ["WOS_OFFLINE"] = "1"
        for name in ("bash", "vim", "git", "pacman", "openjdk21",
                     "minecraft-server", "ca-certificates"):
            package = PACKAGES / name
            metadata = tomllib.loads((package / "package.toml").read_text())["package"]
            self.assertIn("tools/download.py", metadata["inputs"])
            for arch in metadata["architectures"]:
                with self.subTest(package=name, arch=arch):
                    context = self.root / "context.json"
                    context.write_text(json.dumps(dict(arch=arch, user_root=str(self.root),
                        package_dir=str(package), work_dir=str(self.root / "work"),
                        destdir=str(self.root / "dest"))))
                    with mock.patch.object(sys, "path", sys.path.copy()), \
                         mock.patch.object(sys, "argv", ["build.py", "--context", str(context)]), \
                         self.assertRaisesRegex(RuntimeError, r"WOS_OFFLINE=1: missing .*build/downloads/"):
                        runpy.run_path(str(package / "build.py"), run_name="__main__")
        self.network.assert_not_called()

    def test_minecraft_consent_is_only_requested_for_an_online_miss(self) -> None:
        with mock.patch.object(sys, "path", sys.path.copy()):
            module = runpy.run_path(str(PACKAGES / "minecraft-server/build.py"))
        ensure = module["ensure_server_jar"]
        expected = hashlib.sha1(PAYLOAD, usedforsecurity=False).hexdigest()
        with mock.patch.dict(ensure.__globals__, {"SERVER_SHA1": expected, "SERVER_URL": URL}):
            os.environ.pop(module["DOWNLOAD_ACCEPTANCE"], None)
            with self.assertRaisesRegex(RuntimeError, "MINECRAFT_EULA_DOWNLOAD_ACCEPTED"):
                ensure(self.cache)
            os.environ["WOS_OFFLINE"] = "1"
            with self.assertRaisesRegex(RuntimeError, "WOS_OFFLINE=1"):
                ensure(self.cache)
            self.cache.write_bytes(PAYLOAD)
            ensure(self.cache)
            self.network.assert_not_called()
            self.cache.write_bytes(b"partial")
            os.environ.update(WOS_OFFLINE="0", MINECRAFT_EULA_DOWNLOAD_ACCEPTED="true")
            self.network.return_value = io.BytesIO(PAYLOAD)
            ensure(self.cache)
            self.assertEqual(self.cache.read_bytes(), PAYLOAD)
            self.network.assert_called_once()

    def test_sources_are_patched_in_stable_order_without_changing_the_archive(self) -> None:
        with tarfile.open(self.cache, "w:gz") as bundle:
            member = tarfile.TarInfo("project-1.0/file")
            member.size = len(b"original\n")
            bundle.addfile(member, io.BytesIO(b"original\n"))
        patches = self.root / "patches/project"
        patches.mkdir(parents=True)
        for name, before, after in (("02", "first", "last"), ("01", "original", "first")):
            (patches / f"{name}.patch").write_text(
                f"--- a/file\n+++ b/file\n@@ -1 +1 @@\n-{before}\n+{after}\n")
        source = download.Source(self.cache.name, URL, download.sha256(self.cache))
        context = {"work_dir": str(self.root / "work"), "package_dir": str(self.root)}
        trees = download.prepare_sources(context, self.root, {"project": source, "library": source})
        self.assertEqual((trees["project"] / "file").read_text(), "last\n")
        self.assertEqual((trees["library"] / "file").read_text(), "original\n")
        self.assertEqual(download.sha256(self.cache), source.sha256)
        self.network.assert_not_called()

    def test_archive_must_have_one_safe_source_directory(self) -> None:
        for index, paths in enumerate((("../outside",), ("/absolute",), ("one/a", "two/b"))):
            with self.subTest(paths=paths):
                with tarfile.open(self.cache, "w:gz") as bundle:
                    for path in paths:
                        bundle.addfile(tarfile.TarInfo(path))
                with self.assertRaises(RuntimeError):
                    download.unpack(self.cache, self.root / str(index))
        self.assertFalse((self.root / "outside").exists())
