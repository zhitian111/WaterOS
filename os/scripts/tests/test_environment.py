"""Exercise setup policy without starting Rust installers or changing machine settings."""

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

    def test_legacy_installers_only_invoke_project_installer(self):
        for name in ("rust-install.sh", "rustc_target_tools_install.sh", "toolchain_install.bash"):
            with self.subTest(name=name):
                script = (env.ROOT / "scripts/setup" / name).read_text()
                self.assertIn('exec python3 "$script_dir/environment.py" --rust-only --install', script)
                for command in ("sudo ", "rm ", "rustup default ", "override set "):
                    self.assertNotIn(command, script)
