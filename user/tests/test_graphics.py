"""Exercise the patched Linux drivers and WaterFM using host-side inputs only."""

import shutil
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

from packages.microwindows.build import export_client
from tools import userland
from tools.packaging_core.cache import apply_patches


TESTS = Path(__file__).resolve().parent
MICROWINDOWS = userland.USER_ROOT / "vendor/microwindows/src"


@unittest.skipUnless(sys.platform == "linux" and shutil.which("cc"),
                     "the Nano-X driver tests need Linux headers and a host C compiler")
class GraphicsTests(unittest.TestCase):
    def setUp(self) -> None:
        self.work = Path(self.enterContext(tempfile.TemporaryDirectory()))

    def compile_and_run(self, name: str, *args: str) -> None:
        # Only exercise the selected functions. No running display server, guest
        # cross compiler or host Nano-X installation is involved.
        binary = self.work / name
        subprocess.run(["cc", "-O1", "-ffunction-sections", "-fdata-sections",
                        "-Wl,--gc-sections", *args, str(TESTS / f"{name}.c"),
                        "-o", str(binary)], cwd=self.work, check=True)
        subprocess.run([str(binary)], cwd=self.work, check=True, timeout=10)

    def test_keyboard_events_and_framebuffer_rectangles(self) -> None:
        # Apply the same patch series as a package build, without copying game
        # data, screenshots, fonts or unrelated toolchains into the test tree.
        src = self.work / "src"
        for directory in ("drivers", "demos/nanox", "nanox", "contrib/doom", "include"):
            shutil.copytree(MICROWINDOWS / directory, src / directory,
                            ignore=shutil.ignore_patterns("*.wad"))
        apply_patches(self.work, userland.PACKAGE_ROOT / "microwindows/patches")
        self.compile_and_run("test_graphics_drivers", "-DLINUX=1", "-DWATEROS_NANOX=1",
                             "-DSCREEN_WIDTH=80", "-DSCREEN_HEIGHT=50",
                             f"-I{src / 'drivers'}", f"-I{src / 'include'}")

    def test_waterfm_navigates_without_emulator(self) -> None:
        source = self.work / "src"
        (source / "lib").mkdir(parents=True)
        (source / "include").symlink_to(MICROWINDOWS / "include")
        archive = source / "lib/libnano-X.a"
        archive.write_bytes(b"archive fixture")
        export = self.work / "export"
        export_client(source, export)
        self.assertEqual((export / "lib/libnano-X.a").read_bytes(), archive.read_bytes())
        (self.work / "test.gba").touch()
        (self.work / "folder").mkdir()
        (self.work / "folder/program").touch(mode=0o755)
        self.compile_and_run("test_graphics_waterfm", f"-I{export / 'include'}",
                             f"-I{userland.PACKAGE_ROOT / 'waterfm/wateros'}")
