"""菜单、计划和输出目录的边界。仅在临时目录内执行写操作。"""
from contextlib import redirect_stdout
import io
import json
import os
from pathlib import Path
import shlex
import subprocess
import sys
import tempfile
import unittest
from unittest.mock import patch

ROOT = Path(__file__).resolve().parents[3]
with patch.object(sys, "path", [str(ROOT / "os/scripts"), *sys.path]):
    from wos_build import config, execute, plan


class ExecutionTests(unittest.TestCase):
    def setUp(self):
        self.work = Path(self.enterContext(tempfile.TemporaryDirectory()))
        self.enterContext(patch.dict(os.environ, {}, clear=True))
        self.enterContext(redirect_stdout(io.StringIO()))

    def test_menu_can_recover_from_invalid_input_and_print_a_replayable_command(self):
        command = [sys.executable, "-B", ROOT / "wos"]
        result = subprocess.run([*command, "menu", "--no-local"], cwd=self.work, text=True,
                                input="1\ninvalid\n1\nqemu-la\n2\ndesktop\np\nq\n",
                                capture_output=True, check=True, timeout=10)
        self.assertIn("选项无效", result.stdout)
        replay = result.stdout.split("重放命令", 1)[1].splitlines()[0]
        args = shlex.split(replay)
        self.assertEqual(args[0], "./wos")
        parsed = subprocess.check_output([*command, *args[1:], "--json"], cwd=self.work, timeout=10)
        expected = config.load("desktop", overrides={"platform": {"board": "qemu-la"}})
        self.assertEqual(json.loads(parsed), json.loads(json.dumps(plan.make_plan(expected))))
        self.assertEqual(list(self.work.iterdir()), [])

    def test_host_tests_do_not_inherit_guest_flags(self):
        settings = config.load(no_local=True, overrides={"platform": {"board": "la2k"}})
        for suite in ("host", "user"):
            step, = plan.make_plan(settings, "test", suite)["steps"]
            self.assertEqual(step["env"]["WATEROS_USER_CFLAGS"], "")

    def isolated(self, action):
        settings = config.load(no_local=True)
        with patch.object(plan, "ROOT", self.work), patch.object(plan, "OS", self.work / "os"), \
             patch.object(plan, "USER", self.work / "user"):
            return plan.make_plan(settings, action)

    def test_scope_and_ownership(self):
        clean = self.isolated("clean")
        stage, manifest, out = map(Path, clean["cleanup"])
        other = stage.parent / "other"
        for directory in (stage, out, manifest.parent, other):
            directory.mkdir(parents=True)
        manifest.touch()
        keep = other / "keep"
        keep.touch()
        with patch.object(execute, "ROOT", self.work), patch.object(execute, "USER", self.work / "user"):
            with self.assertRaisesRegex(ValueError, "非 wos"):
                execute.execute(clean)
            self.assertTrue(manifest.exists())
            (out / ".wos").write_text(out.name)
            stage.rmdir()
            stage.symlink_to(other)
            with self.assertRaisesRegex(ValueError, "非受管路径"):
                execute.execute(clean)
            self.assertTrue(manifest.exists())
            stage.unlink()
            stage.mkdir()
            execute.execute(clean)
            execute.execute(clean)
        self.assertTrue(keep.exists())
        self.assertFalse(any(p.exists() for p in (out, manifest, stage)))

    def test_boot_checks_inputs_without_rewriting_the_build_plan(self):
        boot = self.isolated("boot")
        out = Path(boot["directory"])
        with patch.object(execute, "ROOT", self.work), patch.object(execute.subprocess, "run") as run:
            with self.assertRaisesRegex(ValueError, "先运行"):
                execute.execute(boot)
            (out / "kernel").mkdir(parents=True)
            (out / ".wos").write_text(out.name)
            (out / "kernel/wateros").touch()
            with self.assertRaisesRegex(ValueError, "WOS_SDCARD"):
                execute.execute(boot)
            run.assert_not_called()
            (out / "rootfs.ext4").touch()
            execute.execute(boot)
            run.assert_called_once()
            self.assertEqual(run.call_args.kwargs["env"]["WOS_QEMU_SNAPSHOT"], "1")
            self.assertFalse((out / "plan.json").exists())

    def test_boot_suite_owns_its_temporary_disks(self):
        suite = plan.make_plan(config.load(no_local=True), "test", "boot")
        with patch.object(execute.subprocess, "run") as run:
            execute.run_steps(suite)
        self.assertEqual(run.call_count, 2)
        self.assertIn("scripts/testing/initramfs_smoke.py", run.call_args.args[0])
