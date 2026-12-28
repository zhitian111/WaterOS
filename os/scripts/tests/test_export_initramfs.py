"""Exercise GitLab export inside a temporary source repository and HOME only."""

import os
from pathlib import Path
import shutil
import subprocess
import tempfile
import unittest

SCRIPTS = Path(__file__).resolve().parents[1]


class ExportInitramfsTests(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        base = Path(tmp.name)
        self.source = base / "test project"
        self.home = base / "home"
        self.home.mkdir()
        self.target = self.home / "project/WaterOS_gitlab"
        self.env = {**os.environ, "HOME": str(self.home), "TMPDIR": str(base)}
        # When invoked by a Git hook, do not inherit the caller's index.
        for name in ("GIT_DIR", "GIT_WORK_TREE", "GIT_INDEX_FILE", "GIT_COMMON_DIR"):
            self.env.pop(name, None)
        self.script = self.source / "os/scripts/maintenance/export-to-gitlab.bash"
        for name in ("maintenance/export-to-gitlab.bash", "source/console.bash"):
            dest = self.source / "os/scripts" / name
            dest.parent.mkdir(parents=True, exist_ok=True)
            shutil.copy2(SCRIPTS / name, dest)
        self.inputs = (
            "configs/platforms/qemu-rv.toml", "user/tools/packaging_core/__init__.py",
            "user/tools/packaging_core/cache.py",
            "os/src/main.rs", "os/names with spaces", "user/initramfs/init",
            "user/initramfs/lib/wateros/dispatch.sh", "user/configs/architectures.toml",
            "user/tools/userland.py", "user/tools/initramfs.py", "user/packages/busybox/build.py",
            "user/packages/busybox/package.toml", "user/packages/busybox/config/wateros_defconfig",
            "user/vendor/busybox/Makefile", "user/vendor/busybox/LICENSE", "user/vendor/BUSYBOX_SOURCE.md",
        )
        self.excluded = (
            "user/tools/setup.py", "user/tools/image.py", "user/build/images/initramfs-rv.cpio",
            "user/vendor/mgba/Makefile", "user/rootfs/base/etc/passwd", "user/packages/vim/build.py",
            "docs/README.md", "Makefile",
        )
        for name in self.inputs + self.excluded:
            path = self.source / name
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_text(name)
        (self.source / "user/initramfs/init").chmod(0o755)
        self.git("init", "-q")
        self.git("add", ".")

    def git(self, *args):
        subprocess.run(["git", *args], cwd=self.source, env=self.env, check=True)

    def export(self, *args):
        return subprocess.run(["bash", self.script, *args], cwd=self.source, env=self.env,
                              capture_output=True, text=True)

    def test_help_and_unknown_arguments_never_export(self):
        result = self.export("--help")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn("user/initramfs", result.stdout)
        self.assertFalse(self.target.exists())
        self.assertNotEqual(self.export("--unknown").returncode, 0)
        self.assertFalse(self.target.exists())

    def test_only_tracked_kernel_and_initramfs_inputs(self):
        untracked = "user/initramfs/not-in-git"
        (self.source / untracked).touch()
        (self.source / "os/src/main.rs").write_text("local changes")
        existing = self.target / "user/other"
        existing.parent.mkdir(parents=True)
        existing.write_text("keep")
        result = self.export()
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn(str(self.target / "user"), result.stderr)
        for name in self.inputs:
            self.assertEqual((self.target / name).read_bytes(), (self.source / name).read_bytes())
        self.assertTrue(os.access(self.target / "user/initramfs/init", os.X_OK))
        for name in (*self.excluded, untracked):
            self.assertFalse((self.target / name).exists(), name)
        self.assertEqual(existing.read_text(), "keep")

    def test_missing_tracked_input_stops_before_copy(self):
        (self.source / "user/tools/userland.py").unlink()
        self.assertNotEqual(self.export().returncode, 0)
        self.assertFalse(self.target.exists())
