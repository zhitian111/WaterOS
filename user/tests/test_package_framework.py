"""Public package APIs must work with metadata alone and with isolated recipes."""

import contextlib
import hashlib
import io
import json
import os
import shutil
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path
from unittest import mock

from tests.test_image import REQUIRED_TOOLS, make_rootfs
from tools import root_image, userland
from tools.packaging_core.toolchain import target_library


class DiskPublicationTests(unittest.TestCase):
    def test_failed_rebuild_preserves_existing_disk(self):
        with tempfile.TemporaryDirectory() as tmp:
            disk = Path(tmp) / "last-good.img"
            disk.write_bytes(b"previous disk")
            # Fail before toolchain discovery or writes to the shared package cache.
            result = subprocess.run(["make", "disk", f"OUTPUT={disk}", "PACKAGE=not-a-wateros-package",
                                     "FILESYSTEM_IMAGES=extra.ext4"], cwd=userland.USER_ROOT,
                                    text=True, capture_output=True)
            self.assertNotEqual(result.returncode, 0)
            self.assertIn("not-a-wateros-package", result.stderr)
            self.assertEqual(disk.read_bytes(), b"previous disk")


class PresetTests(unittest.TestCase):
    def test_cli_and_system_plan_share_presets(self):
        for name, packages in (
            ("minimal", ("base-layout", "busybox")),
            ("developer", ("base-layout", "busybox", "bash", "vim", "git")),
            ("graphics", ("microwindows",)),
        ):
            with self.subTest(preset=name):
                self.assertEqual(userland.parse_package_names(name, "rv"), packages)

    def test_invalid_names_never_reach_package_loader(self):
        with mock.patch.object(userland, "load_package") as load:
            for name in ("../other", "pkg/part", "/absolute", r"pkg\part", "..", "x..y"):
                with self.subTest(name=name):
                    with self.assertRaisesRegex(userland.UserlandError, "invalid package name"):
                        userland.parse_package_names(name, "rv")
                    with self.assertRaisesRegex(userland.UserlandError, "invalid package name"):
                        userland.plan_packages(("busybox", name), "rv")
            load.assert_not_called()

    def test_architecture_plan_reads_flags_without_discovery(self):
        env = {"WATEROS_USER_CFLAGS": "-mstrict-align -O2"}
        with mock.patch.dict(os.environ, env, clear=True), \
                mock.patch.object(userland, "_is_arch_linux") as host:
            target = userland.load_architecture("la", discover=False)
        host.assert_not_called()
        self.assertEqual(target.cflags, ("-mabi=lp64d", "-mstrict-align", "-O2"))
        with mock.patch.dict(os.environ, {"WATEROS_USER_CFLAGS": "'"}):
            with self.assertRaisesRegex(userland.UserlandError, "WATEROS_USER_CFLAGS"):
                userland.load_architecture("la", discover=False)


class ToolchainTests(unittest.TestCase):
    def test_compiler_library_then_fallback_both_check_elf_machine(self):
        context = {"cross_compile": "target-", "elf_machine": "RISC-V", "readelf": "readelf"}
        with tempfile.TemporaryDirectory() as directory:
            library = Path(directory) / "libc.so"
            library.touch()
            fallback = Path(directory) / "loader"
            fallback.touch()
            for result, expected in ((str(library), library), ("libc.so", fallback)):
                with self.subTest(result=result), mock.patch.object(subprocess, "run") as run:
                    run.side_effect = [mock.Mock(stdout=result), mock.Mock(stdout=" Machine: RISC-V")]
                    self.assertEqual(target_library(context, "libc.so", fallback), expected)
                    self.assertEqual(run.call_args.args[0], ["readelf", "-h", str(expected)])
            with mock.patch.object(subprocess, "run") as run:
                run.side_effect = [mock.Mock(stdout="libc.so"), mock.Mock(stdout=" Machine: LoongArch")]
                with self.assertRaisesRegex(userland.UserlandError, "expected ELF machine"):
                    target_library(context, "libc.so", fallback)


class DiskOutputTests(unittest.TestCase):
    @unittest.skipUnless(all(shutil.which(tool) for tool in (*REQUIRED_TOOLS, "sfdisk")),
                         "disk image tests require e2fsprogs and sfdisk")
    def test_img_argument_keeps_ext4_and_its_checksums_separate(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            stage, disk = root / "stage", root / "board.img"
            make_rootfs(stage)
            args = ["userland.py", "image", "--arch", "rv", "--packages", "minimal",
                    "--disk", "--output", str(disk)]
            with mock.patch.object(sys, "argv", args), \
                    mock.patch.object(userland, "build_packages", return_value=stage), \
                    mock.patch.dict(os.environ, {"RV_CROSS_COMPILE": "unused-"}), \
                    contextlib.redirect_stderr(io.StringIO()) as messages, \
                    contextlib.redirect_stdout(io.StringIO()):
                self.assertEqual(userland.main(), 0, messages.getvalue())
            filesystem = root / "board.ext4"
            self.assertIn(str(filesystem), messages.getvalue())
            self.assertEqual(len(root_image.read_partitions(disk)), 1)
            digest = hashlib.sha256(filesystem.read_bytes()).hexdigest()
            self.assertEqual((root / "board.ext4.sha256").read_text().split(), [digest, filesystem.name])
            self.assertTrue((root / "board.ext4.manifest.json").is_file())
            self.assertFalse((root / "board.img.sha256").exists())
            self.assertFalse((root / "board.img.manifest.json").exists())


# Each synthetic package appends its direct build inputs to its own data.
# Its install tree deliberately has different names from the exported tree.
RECIPE = """
import json
import sys
from pathlib import Path

context = json.loads(Path(sys.argv[2]).read_text())
directory = Path(context["package_dir"])
value = (directory / "data").read_text()
for path in context["build_dependencies"].values():
    value += (Path(path) / "library").read_text()
(Path(context["destdir"]) / directory.name).write_text(value)
(Path(context["export_dir"]) / "library").write_text(value)
"""


class PackageGraphTests(unittest.TestCase):
    def setUp(self):
        root = Path(self.enterContext(tempfile.TemporaryDirectory()))
        self.user = root / "user"
        self.build = self.user / "build"
        self.packages = self.user / "packages"
        self.presets = root / "configs/presets"
        self.enterContext(mock.patch.multiple(
            userland, USER_ROOT=self.user, PACKAGE_ROOT=self.packages, BUILD_ROOT=self.build,
            doctor=mock.Mock(return_value=[]), find_readelf=mock.Mock(return_value="readelf"),
            compiler_version=mock.Mock(return_value="cc")))
        self.enterContext(mock.patch.dict(os.environ, {}, clear=True))
        self.arch = userland.load_architecture("rv", discover=False)

    def recipe(self, name, **metadata):
        directory = self.packages / name
        directory.mkdir(parents=True)
        fields = {"name": name, "architectures": ["rv", "la"], **metadata}
        (directory / "package.toml").write_text(
            "[package]\n" + "".join(f"{k} = {json.dumps(v)}\n" for k, v in fields.items()))
        (directory / "build.py").write_text(RECIPE)
        (directory / "data").write_text(name)
        return directory

    def test_real_package_wins_and_preset_expansion_is_not_recursive(self):
        self.presets.mkdir(parents=True)
        self.recipe("local")
        for name, items in (("local", '["sdk"]'), ("sdk", '["base"]'), ("app", '["sdk"]'),
                            ("bad", '["../base"]'), ("text", '"base"')):
            (self.presets / f"{name}.toml").write_text(f"[user]\npackages = {items}\n")
        self.assertEqual(userland.parse_package_names("local", "rv"), ("local",))
        self.assertEqual(userland.parse_package_names("app", "rv"), ("sdk",))
        self.assertEqual(userland.parse_package_names("sdk,local", "rv"), ("sdk", "local"))
        for name in ("bad", "text"):
            with self.assertRaises(userland.UserlandError):
                userland.parse_package_names(name, "rv")

    def test_offline_plan_and_exclusion_use_only_required_edges(self):
        self.recipe("library", source="vendor/not-checked-out")
        self.recipe("app", build_dependencies=["library"], optional_dependencies=["missing"])
        self.recipe("standalone")
        plan = userland.plan_packages(("app",), "rv")
        self.assertEqual([p.name for p in plan.build_order], ["library", "app"])
        self.assertEqual([p.name for p in plan.install_order], ["app"])
        self.assertEqual(userland.exclude_packages(("app", "standalone"), ("library",), "rv"),
                         (("standalone",), {"app": ("library",)}))
        self.assertEqual(userland.exclude_packages(("app",), ("missing",), "rv"), (("app",), {}))
        with self.assertRaisesRegex(userland.UserlandError, "source is missing"):
            userland.resolve_packages(("app",), "rv")
        self.assertFalse(self.build.exists())

    def test_build_cycle_and_wrong_architecture_are_rejected_in_plan(self):
        self.recipe("app", build_dependencies=["sdk"])
        self.recipe("sdk", architectures=["la"], build_dependencies=["app"])
        with self.assertRaisesRegex(userland.UserlandError, "does not support rv"):
            userland.plan_packages(("app",), "rv")
        with self.assertRaisesRegex(userland.UserlandError, "app -> sdk -> app"):
            userland.plan_packages(("app",), "la")

    def test_only_runtime_closure_is_installed(self):
        self.recipe("tool-data")
        self.recipe("tool", dependencies=["tool-data"])
        self.recipe("shared")
        self.recipe("app", dependencies=["shared"], build_dependencies=["tool"])
        staging = userland.build_packages(self.arch, ("app",), 1)
        self.assertEqual((staging / "app").read_text(), "apptool")
        self.assertFalse((staging / "tool").exists())
        self.assertFalse((staging / "tool-data").exists())
        self.assertFalse((staging / "library").exists())
        metadata = json.loads((staging / "var/lib/wateros/packages.json").read_text())
        self.assertEqual([p["name"] for p in metadata["packages"]], ["shared", "app"])
        # Requested explicitly after being visited as a build-only input.
        plan = userland.plan_packages(("app", "tool"), "rv")
        self.assertEqual([p.name for p in plan.install_order],
                         ["shared", "app", "tool-data", "tool"])
        self.assertEqual(sum(p.name == "tool" for p in plan.build_order), 1)

    def test_build_inputs_invalidate_transitively_and_exports_are_repaired(self):
        headers = self.recipe("headers")
        self.recipe("lib", build_dependencies=["headers"])
        runtime = self.recipe("runtime")
        self.recipe("app", dependencies=["runtime"], build_dependencies=["lib"])
        app = userland.load_package("app")

        def build():
            return userland.build_package(app, self.arch, 1, "cc")

        root, key = build()
        self.assertEqual((root / "app").read_text(), "applibheaders")
        self.assertEqual(userland.package_cache_key(app, self.arch, "cc"), key)
        context = json.loads((root.parent / "context.json").read_text())
        export = Path(context["build_dependencies"]["lib"]) / "library"
        export.unlink()
        (runtime / "data").write_text("new runtime")
        self.assertEqual(build(), (root, key))
        self.assertEqual(export.read_text(), "libheaders")
        (headers / "data").write_text("v2")
        new_root, new_key = build()
        self.assertNotEqual(new_key, key)
        self.assertEqual((new_root / "app").read_text(), "applibv2")

    def test_la2k_flags_reach_context_and_cache_key(self):
        self.recipe("app")
        app = userland.load_package("app")
        original = userland.load_architecture("la", discover=False)
        os.environ["WATEROS_USER_CFLAGS"] = "-mstrict-align"
        board = userland.load_architecture("la", discover=False)
        root, key = userland.build_package(app, board, 1, "cc")
        self.assertNotEqual(key, userland.package_cache_key(app, original, "cc"))
        context = json.loads((root.parent / "context.json").read_text())
        self.assertEqual(context["cflags"], ["-mabi=lp64d", "-mstrict-align"])

    def test_named_staging_and_manifests_do_not_overlap_the_legacy_tree(self):
        for name in ("shell", "graphics", "legacy"):
            self.recipe(name)
            os.environ["WATEROS_USER_BUILD_ID"] = "" if name == "legacy" else name
            userland.build_packages(self.arch, (name,), 1)
        for name in ("shell", "graphics", "legacy"):
            suffix = "" if name == "legacy" else f"-{name}"
            directory = "" if name == "legacy" else name
            staging = self.build / "staging/rv" / directory / "rootfs"
            manifest = self.build / f"manifests/wateros-rv{suffix}.json"
            self.assertEqual((staging / name).read_text(), name)
            self.assertEqual(json.loads(manifest.read_text()), userland.file_manifest(staging))
        for name in ("..", "rootfs", "shell/../graphics"):
            os.environ["WATEROS_USER_BUILD_ID"] = name
            with self.assertRaisesRegex(userland.UserlandError, "WATEROS_USER_BUILD_ID"):
                userland.build_packages(self.arch, ("legacy",), 1)
