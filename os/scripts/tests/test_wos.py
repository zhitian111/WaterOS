"""从独立工作目录验证 wos 计划。只在临时目录保存配置，绝不执行构建。"""

import json
import os
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch

ROOT = Path(__file__).resolve().parents[3]
with patch.object(sys, "path", [str(ROOT / "os/scripts"), *sys.path]):
    from wos_build import kernel


def option(step, flag):
    args = step["argv"]
    return args[args.index(flag) + 1]


def steps(plan):
    return {step["name"]: step for step in plan["steps"]}


class WosTests(unittest.TestCase):
    def setUp(self):
        self.work = Path(self.enterContext(tempfile.TemporaryDirectory()))

    def cli(self, *args, env=None, success=True):
        # Do not inherit local Rust flags, toolchain overrides, or initramfs paths.
        result = subprocess.run(
            [sys.executable, "-B", ROOT / "wos", "--no-local", *args],
            cwd=self.work, env={"PYTHONUTF8": "1", **(env or {})},
            stdin=subprocess.DEVNULL, capture_output=True, text=True, timeout=15)
        if success:
            self.assertEqual(result.returncode, 0, result.stderr)
        else:
            self.assertNotEqual(result.returncode, 0, result.stdout)
            self.assertTrue(result.stderr)
            self.assertNotIn("Traceback", result.stderr)
        return result.stdout

    def plan(self, *args, env=None):
        return json.loads(self.cli(*args, "--json", env=env))

    def test_four_platforms_select_matching_kernel_abi_and_disk(self):
        for board, arch, feature, layout in (
            ("qemu-rv", "rv", "qemu-riscv64-opensbi", None),
            ("qemu-la", "la", "qemu-loongarch64-virt", None),
            ("vf2", "rv", "jh7110-visionfive2", "vf2"),
            ("la2k", "la", "loongson2k1000la", "boot-root"),
        ):
            with self.subTest(board=board):
                plan = self.plan("build", "--board", board)
                jobs = steps(plan)
                target, abi = (("riscv64gc-unknown-none-elf", "riscv64-linux-musl")
                               if arch == "rv" else ("loongarch64-unknown-none", "loongarch64-linux-gnu"))
                self.assertEqual(option(jobs["kernel"], "--target"), target)
                self.assertEqual(plan["user_target"], abi)
                self.assertEqual(option(jobs["rootfs"], "--arch"), arch)
                self.assertIn(feature, plan["features"])
                self.assertEqual(option(jobs["kernel"], "--features"), ",".join(plan["features"]))
                self.assertEqual(Path(plan["directory"]).parent, ROOT / "out" / board)
                if layout:
                    self.assertEqual(list(jobs), ["kernel", "boot-assets", "rootfs"])
                    self.assertEqual(option(jobs["rootfs"], "--boot-layout"), layout)
                    self.assertIn("--disk", jobs["rootfs"]["argv"])
                    self.assertEqual(Path(plan["outputs"]["disk"]).suffix, ".img")
                else:
                    self.assertEqual(list(jobs), ["kernel", "rootfs"])
                    self.assertNotIn("--disk", jobs["rootfs"]["argv"])
                    self.assertIn("heap-tlsf", plan["features"])

    def test_presets_and_package_groups(self):
        for preset, package in (("minimal", "busybox"), ("operator", "operator-tools"),
                                ("developer", "git"), ("jvm", "openjdk21"),
                                ("minecraft", "minecraft-server"), ("graphics", "microwindows")):
            with self.subTest(preset=preset):
                plan = self.plan("build", "user", "--preset", preset)
                self.assertIn(package, plan["packages"]["install"])
                self.assertEqual(list(steps(plan)), ["rootfs"])
        group = self.plan("run", "--packages", "desktop")
        self.assertIn("waterfm", group["packages"]["install"])
        self.assertNotIn("user-graphics", group["features"])

    def test_nanox_applies_graphics_and_shell_without_requiring_mgba(self):
        automatic = self.plan("plan", "--action", "run", "--program", "nanox")
        self.assertIn("microwindows", automatic["packages"]["selected"])
        self.assertEqual(steps(automatic)["run"]["env"]["WOS_GRAPHICS"], "1")
        for args in (("--preset", "desktop"), ("--program", "nanox", "--packages", "waterfm")):
            with self.subTest(args=args):
                plan = self.plan("run", *args)
                self.assertIn("operator-shell", plan["features"])
                self.assertEqual(plan["features"].count("user-graphics"), 1)
                self.assertEqual(steps(plan)["run"]["env"]["WOS_GRAPHICS"], "1")
                self.assertIn("microwindows", plan["packages"]["install"])
                self.assertEqual(plan["packages"]["optional"]["waterfm"], ["mgba"])
                self.assertNotIn("mgba", plan["packages"]["build"])

    def test_planning_needs_package_manifests_only(self):
        # CI checks out the parent repository without fetching the mGBA submodule.
        plan = self.plan("plan", "--packages", "mgba,waterfm")
        self.assertEqual(plan["packages"]["build"].count("microwindows"), 1)
        self.assertIn("mgba", plan["packages"]["install"])
        rv = self.plan("build", "image", "--packages", "all", "--exclude", "mgba")
        root = steps(rv)["rootfs"]
        self.assertNotIn("mgba", option(root, "--packages").split(","))
        self.assertEqual(rv["packages"]["excluded"]["mgba"], ["mgba"])
        self.assertIn("waterfm", rv["packages"]["install"])
        self.assertIn("pacman", rv["packages"]["install"])
        la = self.plan("plan", "--board", "qemu-la", "--packages", "all")
        self.assertNotIn("pacman", la["packages"]["install"])

    def test_debug_compiles_and_runs_the_same_elf(self):
        plan = self.plan("debug", "--preset", "debug", "--faults", "--port", "2345")
        jobs = steps(plan)
        self.assertEqual(option(jobs["kernel"], "--profile"), "gdb")
        for feature in ("self_test", "gdb-debug", "gdb-fault-injection"):
            self.assertIn(feature, plan["features"])
        self.assertEqual(option(jobs["debug"], "--kernel"), plan["outputs"]["kernel"])
        self.assertEqual(option(jobs["debug"], "--port"), "2345")
        self.assertEqual(jobs["debug"]["env"]["WOS_QEMU_SNAPSHOT"], "1")

    def test_la2k_combines_board_and_debug_flags_and_uses_built_kernel(self):
        plan = self.plan("build", "disk", "--board", "la2k", "--profile", "gdb",
                         "--extra-image", "extra disk.ext4", "--features", "self_test")
        jobs = steps(plan)
        compiler = jobs["kernel"]
        self.assertIn("build-std=core,alloc", compiler["argv"])
        for flag in ("code-model=large", "target-feature=-ual", "force-frame-pointers=yes"):
            self.assertIn(flag, compiler["env"]["RUSTFLAGS"])
        for name in ("kernel", "rootfs"):
            self.assertIn("-mstrict-align", jobs[name]["env"]["WATEROS_USER_CFLAGS"])
        kernel_arg = next(arg for arg in jobs["boot-assets"]["argv"] if arg.startswith("LA2K_KERNEL="))
        self.assertEqual(os.path.abspath(ROOT / "os" / kernel_arg.split("=", 1)[1]),
                         plan["outputs"]["kernel"])
        self.assertEqual(option(jobs["rootfs"], "--filesystem-image"), str(ROOT / "extra disk.ext4"))

    def test_legacy_build_recipe_matches_cli_without_invoking_cargo(self):
        for board in ("qemu-rv", "la2k"):
            with self.subTest(board=board):
                plan = self.plan("build", "kernel", "--board", board, "--features", "self_test",
                                 "--profile", "gdb", "--faults", "--mode", "run", "--script", "/test")
                expected = steps(plan)["kernel"]
                make_env = dict(GDB_BUILD="1", GDB_FAULTS="1", EXTRA_FEATURES="self_test",
                                SCRIPT="/test", MODE="run", GDB_BUILD_ID="unit-test")
                # The temporary artifact path is different for every Make invocation.
                with patch.dict(os.environ, make_env, clear=True), \
                     patch.object(kernel.tempfile, "TemporaryDirectory") as temp, \
                     patch.object(kernel.subprocess, "run") as run, \
                     patch.object(kernel.shutil, "move") as move:
                    temp.return_value.__enter__.return_value = str(self.work)
                    kernel.legacy(kernel.boards()[board], "build", "kernel-test", "")
                run.assert_called_once()
                argv = run.call_args.args[0]
                self.assertEqual(argv[argv.index("--artifact-dir") + 1], str(self.work))
                expected_argv = expected["argv"].copy()
                expected_argv[expected_argv.index("--artifact-dir") + 1] = str(self.work)
                self.assertEqual(argv, expected_argv)
                for key, value in expected["env"].items():
                    self.assertEqual(run.call_args.kwargs["env"][key], value)
                move.assert_called_once_with(self.work / "wateros", ROOT / "os/kernel-test")

    def test_guest_suite_uses_isolated_auto_kernel_and_passes_cases(self):
        plan = self.plan("test", "qemu", "--preset", "debug", "--smp", "8",
                         "--case", "fd", "--case", "ipc")
        jobs = steps(plan)
        self.assertEqual(list(jobs), ["kernel", "qemu"])
        self.assertNotIn("operator-shell", plan["features"])
        self.assertIn("self_test", plan["features"])
        self.assertEqual(option(jobs["qemu"], "--smp"), "8")
        self.assertEqual(option(jobs["qemu"], "--kernel"), plan["outputs"]["kernel"])
        self.assertEqual(jobs["qemu"]["env"]["WOS_QEMU_HOSTFWD"], "")
        args = jobs["qemu"]["argv"]
        self.assertEqual([args[i + 1] for i, flag in enumerate(args) if flag == "--case"], ["fd", "ipc"])

    def test_runtime_options_reuse_kernel_but_built_in_archive_does_not(self):
        contest = self.plan("run", "--preset", "competition")
        diskless = self.plan("run", "--sdcard", "none", "--smp", "8", "--initrd", "early.cpio")
        self.assertEqual(contest["outputs"]["kernel"], diskless["outputs"]["kernel"])
        self.assertEqual(steps(contest)["run"]["env"]["WOS_SDCARD"], str(ROOT / "os/sdcard-rv-pub.img"))
        self.assertEqual(steps(diskless)["run"]["env"]["WOS_INITRD"], str(ROOT / "early.cpio"))
        self.assertNotIn("rootfs", steps(diskless))
        key = "WATEROS_INITRAMFS_RV"
        embedded = self.plan("run", "--sdcard", "none", env={key: "embedded.cpio"})
        self.assertEqual(steps(embedded)["kernel"]["env"][key], str(ROOT / "embedded.cpio"))
        self.assertNotEqual(embedded["directory"], diskless["directory"])

    def test_save_reload_and_command_line_precedence(self):
        path = self.work / "profile 1.toml"
        args = ("--board", "qemu-la", "--smp", "4", "--features", "self_test", "--offline")
        self.cli("configure", *args, "--save", path)
        saved = path.read_bytes()
        self.assertEqual(self.plan("run", "--config", path), self.plan("run", *args))
        plan = self.plan("run", "--preset", "debug", "--config", path, "--smp", "7", "--no-offline")
        self.assertEqual(plan["arch"], "la")
        self.assertEqual(option(steps(plan)["kernel"], "--profile"), "release")
        self.assertEqual(steps(plan)["run"]["env"]["WOS_SMP"], "7")
        self.assertNotIn("WOS_OFFLINE", steps(plan)["kernel"]["env"])
        self.cli("configure", "--save", path, success=False)
        self.assertEqual(path.read_bytes(), saved)

    def test_dry_run_cannot_save_and_preview_is_consistent(self):
        path = self.work / "preview.toml"
        self.cli("configure", "--dry-run", "--save", path, success=False)
        self.assertFalse(path.exists())
        plan = self.plan("check", "--offline")
        self.assertEqual(steps(plan)["kernel"]["env"]["CARGO_NET_OFFLINE"], "true")
        self.assertNotIn("--artifact-dir", steps(plan)["kernel"]["argv"])
        preview = self.cli("check", "--offline", "--dry-run")
        self.assertIn("cargo check", preview)
        self.assertIn(plan["kernel_target"], preview)

    def test_rejects_inconsistent_combinations(self):
        for args in (
            ("run", "--board", "vf2"), ("build", "disk", "--board", "qemu-la"),
            ("build", "--board", "la2k", "--heap", "linked-list"),
            ("build", "--board", "qemu-la", "--packages", "pacman"),
            ("run", "--preset", "desktop", "--graphics", "off"),
            ("run", "--program", "nanox", "--sdcard", "none"),
            ("run", "--program", "nanox", "--exclude", "microwindows"),
            ("run", "--features", "user-graphics,gui"),
            ("plan", "--features", "user-graphics,display-demo"),
            ("plan", "--features", "heap-tlsf"), ("plan", "--faults"),
            ("plan", "--mode", "run", "--script", "relative.sh"),
            ("plan", "--size", "15"), ("plan", "--smp", "9"), ("plan", "--exclude", "unknown-package"),
            ("test", "qemu", "--case", "missing"), ("setup", "--offline"),
        ):
            with self.subTest(args=args):
                self.cli(*args, "--json", success=False)
