"""Exercise setup policy without starting Rust installers or changing machine settings."""

from contextlib import redirect_stderr, redirect_stdout
from io import StringIO
import os
from pathlib import Path
import sys
import unittest
from unittest.mock import patch

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "setup"))
import environment as env


class EnvironmentTests(unittest.TestCase):
    spec = {"channel": "nightly-2026-03-17", "targets": ["rv", "la"],
            "components": ["rust-src", "rustfmt"]}

    def test_missing_toolchain_is_reported_without_install(self):
        with patch.object(env, "output", return_value="stable-x86_64") as output:
            errors = env.check_rust(self.spec)
            self.assertIn("setup-rust", errors[0])
            output.assert_called_once_with("rustup", "toolchain", "list")

    def test_override_and_missing_target_are_independent_failures(self):
        with patch.object(env, "output", side_effect=[
            self.spec["channel"] + "-x86_64", "nightly-x86_64 (directory override)",
            "rv", "rust-src\nrustfmt-x86_64",
        ]):
            errors = env.check_rust(self.spec)
            self.assertEqual(len(errors), 2)
            self.assertIn("override", errors[0])
            self.assertIn("la", errors[1])

    def test_explicit_cross_prefix_is_never_replaced(self):
        with patch.dict(os.environ, {"RV_CROSS_COMPILE": "/absent/tools/prefix-"}), \
                patch.object(env.shutil, "which", return_value=None), \
                patch.object(env.subprocess, "run") as run:
            self.assertIn("RV_CROSS_COMPILE", env.check_guest("rv", True)[0])
            run.assert_not_called()

    def test_board_infers_architecture_and_old_invocations_still_select_qemu(self):
        for args, arch, board in (
            ([], "rv", None),
            (["--arch", "la"], "la", None),
            (["--board", "la2k"], "la", "la2k"),
            (["--arch", "rv", "--board", "vf2"], "rv", "vf2"),
        ):
            with self.subTest(args=args), patch.object(sys, "argv", ["environment.py", *args]), \
                    patch.object(env, "check_rust", return_value=[]), \
                    patch.object(env, "check_guest", return_value=[]) as guest:
                self.assertEqual(env.main(), 0)
                guest.assert_called_once_with(arch, False, env.board_named(board) if board else None)

    def test_mismatched_or_unknown_board_fails_before_any_install(self):
        for board in ("la2k", "unknown", "qemu-rv"):
            with self.subTest(board=board), redirect_stderr(StringIO()), \
                    patch.object(sys, "argv", ["environment.py", "--arch", "rv",
                                               "--board", board, "--install"]), \
                    patch.object(env.subprocess, "run") as run, \
                    patch.object(env, "check_rust") as rust:
                with self.assertRaises(SystemExit) as error:
                    env.main()
                self.assertEqual(error.exception.code, 2)
                run.assert_not_called()
                rust.assert_not_called()

    def test_board_tools_and_static_probe_follow_boot_layout_without_qemu(self):
        with patch.object(sys, "path", [str(env.USER / "tools"), *sys.path]):
            import userland

        common = {"sfdisk", "mkfs.ext4", "mkfs.vfat", "mcopy"}
        for name, specific in (("vf2", {"riscv64-linux-gnu-objcopy", "mmd"}),
                               ("la2k", {"loongarch64-linux-gnu-objcopy", "dtc", "mkimage"})):
            board = env.board_named(name)
            tools = common | specific
            with self.subTest(name=name), redirect_stdout(StringIO()), redirect_stderr(StringIO()) as warning, \
                    patch.dict(os.environ, {"RV_CROSS_COMPILE": "rv-", "LA_CROSS_COMPILE": "la-",
                                            "WATEROS_USER_CFLAGS": "-O2"}, clear=True), \
                    patch.object(userland, "doctor", return_value=[]) as doctor, \
                    patch.object(userland, "compiler_version", return_value="test compiler"), \
                    patch.object(env.shutil, "which", side_effect=lambda tool: tool in tools), \
                    patch.object(env, "output") as version:
                self.assertEqual(env.check_guest(board.arch, False, board), [])
                flags = doctor.call_args.args[0].cflags
                self.assertIn("-O2", flags)
                self.assertEqual("-mstrict-align" in flags, name == "la2k")
                if name == "vf2":
                    self.assertIn("mkimage", warning.getvalue())
                version.assert_not_called()
                for tool in sorted(tools):
                    with self.subTest(missing=tool):
                        tools.remove(tool)
                        self.assertIn(tool, " ".join(env.check_disk_tools(board)))
                        tools.add(tool)

    def test_legacy_installers_only_invoke_project_installer(self):
        for name in ("rust-install.sh", "rustc_target_tools_install.sh", "toolchain_install.bash"):
            with self.subTest(name=name):
                script = (env.ROOT / "scripts/setup" / name).read_text()
                self.assertIn('exec python3 "$script_dir/environment.py" --rust-only --install', script)
                for command in ("sudo ", "rm ", "rustup default ", "override set "):
                    self.assertNotIn(command, script)
