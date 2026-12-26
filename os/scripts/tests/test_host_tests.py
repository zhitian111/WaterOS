"""检查宿主测试编排、清单路径和离线约束，无需安装 Rust。"""

from __future__ import annotations

import sys
import tempfile
import tomllib
import unittest
from pathlib import Path
from unittest.mock import patch

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))

from testing import host_tests as host


class HostTests(unittest.TestCase):
    def test_template_resolves_original_targets(self) -> None:
        # 模板仅在运行时进入 target/，配置工具不能将其当作组件清单。
        self.assertFalse((host.HARNESS / "Cargo.toml").exists())
        with (host.HARNESS / "Cargo.toml.in").open("rb") as stream:
            manifest = tomllib.load(stream)
        project = host.OUTPUT / "example"
        modules = {test["name"]: (project / test["path"]).resolve() for test in manifest["test"]}
        self.assertEqual(set(modules), set(host.MODULES))
        for name, path in modules.items():
            self.assertEqual(path, host.HARNESS / f"{name}.rs")
            self.assertTrue(path.is_file())
        libraries = set()
        for dependency in manifest["dependencies"].values():
            if isinstance(dependency, dict) and "path" in dependency:
                path = (project / dependency["path"] / "Cargo.toml").resolve()
                self.assertTrue(path.is_relative_to(host.ROOT / "components"))
                with path.open("rb") as stream:
                    name = tomllib.load(stream)["package"]["name"]
                self.assertEqual(name, dependency["package"])
                libraries.add(name)
        self.assertEqual(set(host.LIBRARIES.values()), libraries - {"wateros-task-api-v0"})
        self.assertTrue(set(host.MODULES).isdisjoint(host.LIBRARIES))
        self.assertEqual(host.LIBRARIES["page-cache"], "wateros-vfs-impl-page-cache")
        with (host.ROOT / "Cargo.toml").open("rb") as stream:
            patches = tomllib.load(stream)["patch"]["crates-io"]
        for name, spec in manifest["patch"]["crates-io"].items():
            self.assertEqual((project / spec["path"]).resolve(), host.ROOT / patches[name]["path"])

    def test_only_explicit_fetch_can_use_network(self) -> None:
        with tempfile.TemporaryDirectory() as tmp, patch.object(host.subprocess, "run") as cargo:
            project = Path(tmp)
            manifest = host.prepare(project, fetch=False)
            self.assertIn("--offline", cargo.call_args.args[0])
            self.assertEqual(manifest, project / "Cargo.toml")
            host.prepare(project, fetch=True)
            self.assertNotIn("--offline", cargo.call_args.args[0])
            cargo.reset_mock()
            with patch("builtins.print"):
                host.run_tests(manifest, ["driver", "elf", "elf"])
            component, module = [call.args[0] for call in cargo.call_args_list]
            self.assertEqual(component[-3:], ["--lib", "-p", host.LIBRARIES["driver"]])
            self.assertEqual(module[-2:], ["--test", "elf"])
            self.assertEqual(module.count("elf"), 1)
            for command in (component, module):
                self.assertIn("--frozen", command)
                self.assertIn("host-tuple", command)
                self.assertIn(host.OUTPUT / "build", command)
            for call in cargo.call_args_list:
                self.assertEqual(call.kwargs["env"]["RUSTUP_AUTO_INSTALL"], "0")

    def test_lock_drift_is_rejected_before_build(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            project = Path(tmp)

            def change_source(*args, **kwargs):
                with (project / "Cargo.lock").open("a") as lock:
                    lock.write('\n[[package]]\nname="virtio-drivers"\nversion="0.12.0"\n'
                               'source="registry+example"\n')

            with patch.object(host.subprocess, "run", side_effect=change_source):
                with self.assertRaisesRegex(ValueError, "virtio-drivers"):
                    host.prepare(project, fetch=True)


if __name__ == "__main__":
    unittest.main()
