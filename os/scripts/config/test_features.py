#!/usr/bin/env python3
"""WaterOS configuration regressions. All file-writing commands operate on private copies."""
from __future__ import annotations

import json
import os
import shutil
import subprocess
import sys
import tempfile
import tomllib
import unittest
from pathlib import Path

OS = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(OS / "scripts"))
from source.feature_tools import discover_manifests


class ConfigTests(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.root = Path(temp.name) / "os"
        for src in discover_manifests(OS):
            dest = self.root / src.relative_to(OS)
            dest.parent.mkdir(parents=True, exist_ok=True)
            shutil.copy2(src, dest)
        for directory in ("source", "config"):
            shutil.copytree(OS / "scripts" / directory, self.root / "scripts" / directory,
                            ignore=shutil.ignore_patterns("__pycache__"))
        self.config = self.root / "config.conf"
        self.top = self.root / "Cargo.toml"

    def run_tool(self, name, *args, expect_failure=False):
        result = subprocess.run(["bash", self.root / "scripts/config" / f"{name}.bash", *args],
                                cwd=self.root.parent, text=True, capture_output=True)
        self.assertEqual(result.returncode != 0, expect_failure, result.stdout + result.stderr)
        return result.stderr if expect_failure else result.stdout

    def test_export_round_trip_and_user_edits(self):
        self.run_tool("configure")
        self.assertEqual(self.run_tool("config-to-features-make"), "heap-tlsf,qemu-riscv64-opensbi")
        tree = (self.root / "feature-tree.txt").read_bytes()
        self.assertNotIn(str(self.root).encode(), tree)
        self.assertEqual(tree, (OS / "feature-tree.txt").read_bytes())
        choice = "wateros:\n  heap-tlsf\n  qemu-loongarch64-virt\n"
        self.config.write_text(choice)
        self.run_tool("configure")
        self.assertEqual(self.config.read_text(), choice)
        self.assertEqual(self.run_tool("config-to-features-make"), "heap-tlsf,qemu-loongarch64-virt")

    def test_package_edges_and_indentation(self):
        self.config.write_text("wateros:\n  wateros-driver:\n    input\n  gui\n")
        self.assertEqual(self.run_tool("config-to-features-make"), "driver/input,gui")
        self.assertEqual(self.run_tool("features-conf-to-cargo", self.config, "wateros"), "gui")
        self.assertIn("wateros/wateros-driver: input", self.run_tool("print-config"))

    def test_ambiguous_transitive_choice_does_not_enable_two_boards(self):
        self.config.write_text("wateros:\n  wateros-platform-arch:\n    impl-riscv64\n")
        self.assertIn("没有唯一的上游入口", self.run_tool("config-to-features-make", expect_failure=True))

    def test_no_implicit_component_writes_and_revert_without_config(self):
        self.run_tool("configure")
        original = self.top.read_bytes()
        apply = "apply-config-as-default-features"
        self.run_tool(apply)
        self.assertFalse(list(self.root.rglob("*.wosbak")))
        self.config.write_text("wateros:\n  heap-tlsf\n  qemu-loongarch64-virt\n  wateros-mm:\n")
        self.run_tool(apply)
        self.assertEqual(len(list(self.root.rglob("*.wosbak"))), 1)
        self.config.write_text("wateros:\n  heap-linked-list\n  qemu-loongarch64-virt\n")
        self.run_tool(apply)
        self.assertEqual(tomllib.loads(self.top.read_text())["features"]["default"],
                         ["heap-linked-list", "qemu-loongarch64-virt"])
        self.config.unlink()
        self.run_tool(apply, self.root, "revert")
        self.assertEqual(original, self.top.read_bytes())
        self.assertFalse(list(self.root.rglob("*.wosbak")))

    def test_explicit_component_selection_preserves_other_defaults(self):
        path = self.root / "components/example/Cargo.toml"
        path.parent.mkdir()
        path.write_text('[package]\nname="example"\n[features]\ndefault = [\n "impl-a", "policy"\n] # note\n'
                        'impl-a=[]\nimpl-b=[]\npolicy=[]\n')
        self.config.write_text("wateros:\n  example:\n    impl-b\n")
        self.run_tool("apply-config-as-default-features")
        self.assertEqual(tomllib.loads(path.read_text())["features"]["default"], ["impl-b", "policy"])
        self.assertIn("# note", path.read_text())

    def test_stale_selections_and_invalid_operations_never_write(self):
        self.config.write_text("wateros:\n  final_online\n")
        self.run_tool("config-to-features-make", expect_failure=True)
        self.run_tool("apply-config-as-default-features", expect_failure=True)
        self.run_tool("apply-config-as-default-features", self.root, "typo", expect_failure=True)
        self.assertFalse(list(self.root.rglob("*.wosbak")))

    def test_editor_respects_selected_workspace_and_preserves_settings(self):
        settings = self.root.parent / ".cursor/settings.json"
        settings.parent.mkdir()
        settings.write_text('{"other": true}')
        self.config.write_text("wateros:\n  qemu-loongarch64-virt\n  heap-tlsf\n")
        self.run_tool("rust-analyzer-apply-config", self.root)
        data = json.loads(settings.read_text())
        self.assertTrue(data["other"])
        self.assertTrue(data["rust-analyzer.cargo.noDefaultFeatures"])
        self.assertEqual(data["rust-analyzer.cargo.features"], ["heap-tlsf", "qemu-loongarch64-virt"])
        settings.write_text("invalid")
        self.run_tool("rust-analyzer-apply-config", self.root, expect_failure=True)
        self.assertEqual(settings.read_text(), "invalid")


class CargoProfiles(unittest.TestCase):
    def graph(self, board, arch, *features):
        target = "riscv64gc-unknown-none-elf" if arch == "riscv64" else "loongarch64-unknown-none"
        output = subprocess.check_output([
            "cargo", "tree", "--offline", "--locked", "--prefix", "none", "--format", "{p}|{f}",
            "--no-default-features", "--target", target, "--features", ",".join([board, *features]),
        ], cwd=OS, text=True)
        result = {}
        for line in output.splitlines():
            name, _, flags = line.partition("|")
            if name.startswith("wateros-"):
                result[name.split()[0]] = set(flags.removesuffix(" (*)").split(","))
        return result

    def test_build_script_rejects_incompatible_profiles_before_packing(self):
        with tempfile.TemporaryDirectory() as directory:
            executable = Path(directory) / "validate-board"
            for features, diagnostic in [
                ([], "select one WaterOS board"),
                (["qemu-loongarch64-virt", "heap-tlsf"], "requires a loongarch64 target"),
                (["qemu-riscv64-opensbi", "jh7110-visionfive2", "heap-tlsf"], "only one WaterOS board"),
                (["qemu-riscv64-opensbi", "heap-linked-list", "heap-tlsf"], "exactly one of heap-tlsf"),
            ]:
                with self.subTest(features=features):
                    args = [arg for feature in features for arg in ("--cfg", f'feature="{feature}"')]
                    subprocess.run(["rustc", "--edition=2024", "build.rs", "-o", executable, *args],
                                   cwd=OS, check=True)
                    result = subprocess.run([executable], cwd=directory, text=True, capture_output=True,
                                            env={**os.environ, "CARGO_CFG_TARGET_ARCH": "riscv64"})
                    self.assertNotEqual(result.returncode, 0)
                    self.assertIn(diagnostic, result.stderr)
                    self.assertNotIn("cargo::rustc-link-arg", result.stdout)

    def test_board_feature_sets(self):
        for board, driver, arch in [
            ("qemu-riscv64-opensbi", "qemu-riscv64-virt", "riscv64"),
            ("qemu-loongarch64-virt", "qemu-loongarch64-virt", "loongarch64"),
            ("jh7110-visionfive2", "jh7110-visionfive2", "riscv64"),
            ("loongson2k1000la", "loongson2k1000la", "loongarch64"),
        ]:
            with self.subTest(board=board):
                graph = self.graph(board, arch, *(["heap-tlsf"] if board.startswith("qemu-") else []))
                self.assertEqual(graph["wateros-platform"] - {"api-v0"}, {"impl-" + board})
                self.assertEqual(graph["wateros-driver"], {"impl-" + driver, "impl-block-cache"})
                self.assertIn("impl-" + arch, graph["wateros-runtime"])
                mm = "impl-sv39" if arch == "riscv64" else "impl-loongarch64"
                self.assertEqual(graph["wateros-mm"] & {"impl-sv39", "impl-loongarch64"}, {mm})
                self.assertNotIn("self_test", graph["wateros-mm-" + mm])
                self.assertNotIn("wateros-gui", graph)
                self.assertIn("impl-tlsf", graph["wateros-runtime-heap-allocator"])

    def test_self_test_respects_explicit_allocator(self):
        graph = self.graph("qemu-riscv64-opensbi", "riscv64", "heap-linked-list", "self_test")
        heap = graph["wateros-runtime-heap-allocator"]
        self.assertIn("impl-linked-list-allocator", heap)
        self.assertNotIn("impl-tlsf", heap)
        self.assertIn("self_test", graph["wateros-mm-impl-sv39"])
        self.assertNotIn("wateros-gui", graph)


if __name__ == "__main__":
    unittest.main()
