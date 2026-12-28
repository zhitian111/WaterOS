from __future__ import annotations

import dataclasses
import hashlib
import runpy
import tempfile
import unittest
import json
import shlex
import subprocess
import sys
from pathlib import Path
from unittest import mock

from tools import userland


class ConfigurationTests(unittest.TestCase):
    def test_architecture_environment_override(self) -> None:
        with mock.patch.dict("os.environ", {"RV_CROSS_COMPILE": "custom-rv-"}):
            architecture = userland.load_architecture("rv")
        self.assertEqual(architecture.cross_compile, "custom-rv-")
        self.assertEqual(architecture.cflags, ("-march=rv64gc", "-mabi=lp64d"))

    def test_managed_toolchain_is_discovered_without_environment(self) -> None:
        with tempfile.TemporaryDirectory() as temporary:
            build_root = Path(temporary)
            compiler = (build_root / "toolchains/rv/bin/"
                        "riscv64-buildroot-linux-musl-gcc")
            compiler.parent.mkdir(parents=True)
            compiler.write_text("managed", encoding="utf-8")
            with mock.patch.object(userland, "BUILD_ROOT", build_root), \
                    mock.patch.dict("os.environ", {}, clear=True):
                architecture = userland.load_architecture("rv")
            self.assertEqual(
                architecture.cross_compile,
                str(compiler.parent / "riscv64-buildroot-linux-musl-"),
            )

    def test_archlinux_loongarch_toolchain_is_discovered(self) -> None:
        prefix = "loongarch64-unknown-linux-gnu-"

        def which(tool: str) -> str | None:
            return f"/usr/bin/{tool}" if tool.startswith(prefix) else None

        with tempfile.TemporaryDirectory() as temporary, \
                mock.patch.object(userland, "BUILD_ROOT", Path(temporary)), \
                mock.patch.object(userland, "_is_arch_linux", return_value=True), \
                mock.patch.object(userland.shutil, "which", side_effect=which), \
                mock.patch.dict("os.environ", {}, clear=True):
            architecture = userland.load_architecture("la")
        self.assertEqual(architecture.cross_compile, prefix)

    def test_incomplete_archlinux_loongarch_toolchain_uses_default(self) -> None:
        with tempfile.TemporaryDirectory() as temporary, \
                mock.patch.object(userland, "BUILD_ROOT", Path(temporary)), \
                mock.patch.object(userland, "_is_arch_linux", return_value=True), \
                mock.patch.object(userland.shutil, "which", return_value=None), \
                mock.patch.dict("os.environ", {}, clear=True):
            architecture = userland.load_architecture("la")
        self.assertEqual(architecture.cross_compile, "loongarch64-linux-gnu-")

    def test_packages_resolve_dependencies_once(self) -> None:
        packages = userland.resolve_packages(("operator-tools",), "rv")
        self.assertEqual([package.name for package in packages],
                         ["base-layout", "busybox", "operator-tools"])
        self.assertIn("/var/lib/wateros", userland.OVERLAY_REPLACE_PREFIXES)

    def test_graphics_package_is_supported_and_dependency_ordered_on_both_arches(self) -> None:
        packages = userland.resolve_packages(("microwindows",), "rv")
        self.assertEqual([package.name for package in packages],
                         ["base-layout", "busybox", "operator-tools", "microwindows"])
        la_packages = userland.resolve_packages(("microwindows",), "la")
        self.assertEqual([package.name for package in la_packages],
                         ["base-layout", "busybox", "operator-tools", "microwindows"])

    def test_nanox_apps_are_supported_and_dependency_ordered_on_both_arches(self) -> None:
        for arch in ("rv", "la"):
            with self.subTest(arch=arch):
                packages = userland.resolve_packages(("waterfm",), arch)
                self.assertEqual([package.name for package in packages],
                                 ["base-layout", "busybox", "operator-tools",
                                  "microwindows", "waterfm"])
                self.assertEqual(packages[-1].build_dependencies, ("microwindows",))
                self.assertEqual(packages[-1].optional_dependencies, ("mgba",))
                # Planning both clients works before the optional submodule is checked out.
                plan = userland.plan_packages(("waterfm", "mgba"), arch)
                names = [package.name for package in plan.build_order]
                self.assertEqual(names.count("microwindows"), 1)
                for client in ("waterfm", "mgba"):
                    self.assertLess(names.index("microwindows"), names.index(client))
                    recipe = plan.build_order[names.index(client)]
                    self.assertEqual(recipe.build_dependencies, ("microwindows",))

    def test_all_selects_every_package_supported_by_architecture(self) -> None:
        rv = userland.parse_package_names("all", "rv")
        la = userland.parse_package_names("all", "la")
        self.assertIn("microwindows", rv)
        self.assertIn("microwindows", la)
        self.assertIn("mgba", rv)
        self.assertIn("mgba", la)
        self.assertIn("waterfm", rv)
        self.assertIn("waterfm", la)
        self.assertIn("openjdk21", rv)
        self.assertIn("openjdk21", la)
        self.assertNotIn("minecraft-server", rv)
        self.assertNotIn("minecraft-server", la)
        self.assertIn("pacman", rv)
        self.assertNotIn("pacman", la)
        self.assertEqual(userland.parse_package_names("busybox, operator-tools", "rv"),
                         ("busybox", "operator-tools"))

    def test_exclusion_cascades_only_to_required_dependencies(self) -> None:
        for arch in ("rv", "la"):
            with self.subTest(arch=arch):
                selected = userland.parse_package_names("all", arch)
                kept, skipped = userland.exclude_packages(selected, ("mgba",), arch)
                self.assertNotIn("mgba", kept)
                self.assertIn("waterfm", kept)
                self.assertEqual(skipped, {"mgba": ("mgba",)})
                self.assertIn("microwindows", kept)
                _, skipped = userland.exclude_packages(
                    ("busybox", "waterfm"), ("microwindows",), arch)
                self.assertEqual(skipped["waterfm"], ("microwindows",))

    def test_empty_exclusion_keeps_selection(self) -> None:
        selected = ("base-layout", "busybox")
        self.assertEqual(userland.exclude_packages(selected, (), "rv"),
                         (selected, {}))

    def test_openjdk21_is_supported_and_dependency_ordered_on_both_arches(self) -> None:
        packages = userland.resolve_packages(("openjdk21",), "rv")
        self.assertEqual([package.name for package in packages],
                         ["base-layout", "busybox", "ca-certificates", "openjdk21"])
        la_packages = userland.resolve_packages(("openjdk21",), "la")
        self.assertEqual([package.name for package in la_packages],
                         ["base-layout", "busybox", "ca-certificates", "openjdk21"])

        package = userland.PACKAGE_ROOT / "openjdk21"
        build = (package / "build.py").read_text(encoding="utf-8")
        self.assertIn("openjdk21-jre-headless-21.0.11_p10-r0.apk", build)
        self.assertIn("41e1a3a1234c6cf5014d46288ed0d3c0b475e162d1384e42018eb13fbf47726c",
                      build)
        self.assertIn("loongson21.11.38-fx-jdk21.0.11_10-linux-loongarch64-glibc2.34.tar.gz",
                      build)
        self.assertIn("3fd0b56e2e060d668f5392c9fb9f2c6f243b4fcc6daaea01dabfdea6e5d153fb",
                      build)
        self.assertIn("zlib-1.3.2.tar.gz", build)
        self.assertIn("bb329a0a2cd0274d05519d61c667c062e06990d72e125ee2dfa8de64f0119d16",
                      build)
        self.assertIn("d8688143c6107456a13d959ae23c9f375ee2b743c8bb5f59be77d9b5ac956173",
                      build)
        self.assertIn("94034130a5be3970f06739c6653922b77e4652d82af1f660752d416236e51c28",
                      build)
        self.assertTrue((package / "scripts/wos-jvm-smoke").is_file())
        smoke = (package / "scripts/wos-jvm-smoke").read_text(encoding="utf-8")
        self.assertIn("-XX:-UseCompressedOops", smoke)
        self.assertIn("-XX:-UseCompressedClassPointers", smoke)
        self.assertTrue((package / "scripts/wos-jvm-network").is_file())
        self.assertTrue((package / "scripts/wos-jvm-application").is_file())
        self.assertTrue((package / "scripts/wos-jvm-strict").is_file())
        self.assertTrue((package / "tests/RuntimeProbe.class.b64").is_file())
        self.assertTrue((package / "tests/NetworkProbe.class.b64").is_file())
        self.assertTrue((package / "tests/ExceptionProbe.class.b64").is_file())
        self.assertTrue((package / "tests/JitProbe.class.b64").is_file())
        self.assertTrue((package / "tests/ApplicationProbe.jar.b64").is_file())
        self.assertTrue((package / "assets/cacerts").is_file())

    def test_minecraft_server_is_explicit_and_uses_openjdk_on_both_arches(self) -> None:
        expected = ["base-layout", "busybox", "ca-certificates", "openjdk21",
                    "minecraft-server"]
        self.assertEqual(
            [package.name for package in
             userland.resolve_packages(("minecraft-server",), "rv")],
            expected,
        )
        self.assertEqual(
            [package.name for package in
             userland.resolve_packages(("minecraft-server",), "la")],
            expected,
        )

        package = userland.PACKAGE_ROOT / "minecraft-server"
        build = (package / "build.py").read_text(encoding="utf-8")
        self.assertIn("64bb6d763bed0a9f1d632ec347938594144943ed", build)
        self.assertIn("MINECRAFT_EULA_DOWNLOAD_ACCEPTED", build)
        self.assertIn('root / "usr/bin" / command', build)
        self.assertIn('f"/opt/wateros/bin/{command}"', build)
        self.assertTrue((package / "scripts/minecraft-server").is_file())
        smoke = (package / "scripts/wos-minecraft-smoke").read_text(
            encoding="utf-8"
        )
        self.assertIn("WATEROS_MINECRAFT_SERVER_OK", smoke)
        self.assertIn("sync-chunk-writes=true", smoke)
        self.assertIn("Minecraft smoke still running", smoke)
        launcher = (package / "scripts/minecraft-server").read_text(
            encoding="utf-8"
        )
        self.assertIn('case "$(uname -m)"', launcher)
        self.assertIn("riscv64|riscv*", launcher)
        self.assertIn("TieredStopAtLevel=1", launcher)
        self.assertIn("ACTIVE_PROCESSORS=4", launcher)
        self.assertIn("generate-structures=false", launcher)
        self.assertIn("simulation-distance=2", launcher)
        self.assertIn("view-distance=2", launcher)
        self.assertIn('if [ ! -e "$PROPERTIES_FILE" ]', launcher)
        self.assertNotIn("-Xint", launcher)
        preflight = (package / "scripts/wos-minecraft-preflight").read_text(
            encoding="utf-8"
        )
        self.assertIn("WATEROS_MINECRAFT_PREFLIGHT_OK", preflight)
        self.assertIn("Minecraft preflight still running", preflight)
        self.assertIn("eula=false", preflight)
        self.assertIn("TieredStopAtLevel=1", preflight)
        diagnostic = (package / "scripts/wos-minecraft-jit-diagnostic").read_text(
            encoding="utf-8"
        )
        self.assertIn("-XX:ErrorFile=", diagnostic)
        self.assertNotIn("-Xint", diagnostic)
        vm_info = (package / "scripts/wos-minecraft-vm-info").read_text(
            encoding="utf-8"
        )
        self.assertIn("SelfDestructTimer", vm_info)
        self.assertIn("WATEROS_MINECRAFT_VM_INFO_OK", vm_info)

    def test_nanox_doom_payload_and_launcher_are_present(self) -> None:
        wad = (userland.USER_ROOT / "vendor/microwindows/src/contrib/doom/"
               "doom1.wad")
        self.assertTrue(wad.is_file())
        self.assertIn(wad.read_bytes()[:4], (b"IWAD", b"PWAD"))
        launcher = (userland.PACKAGE_ROOT / "microwindows/scripts/"
                    "start-doom")
        self.assertTrue(launcher.is_file())
        subprocess.run(["sh", "-n", str(launcher)], check=True)
        menu = (userland.PACKAGE_ROOT / "microwindows/config/"
                "nxlaunch.cnf").read_text(encoding="utf-8")
        entries = [shlex.split(line, comments=True) for line in menu.splitlines()]
        self.assertEqual([entry[2:] for entry in entries if entry[:1] == ["Doom"]],
                         [["/bin/sh", "/usr/bin/start-doom"]])

    def test_nanox_desktop_assets_are_reproducible_ppm(self) -> None:
        package = userland.PACKAGE_ROOT / "microwindows"
        with tempfile.TemporaryDirectory() as temporary:
            output = Path(temporary)
            subprocess.run([
                sys.executable, str(package / "tools/prepare_assets.py"),
                "--source", str(package / "assets/wateros-waves.png"),
                "--output", str(output),
            ], check=True)
            wallpaper = output / "wallpapers/wateros-waves.ppm"
            self.assertTrue(wallpaper.read_bytes().startswith(b"P6\n1280 800\n255\n"))
            for name in ("terminal", "files", "editor", "calculator",
                         "clock", "doom", "mgba"):
                icon = output / f"icons/{name}.ppm"
                self.assertTrue(icon.read_bytes().startswith(b"P6\n40 40\n255\n"))

            menu = (package / "config/nxlaunch.cnf").read_text(encoding="utf-8")
            for line in menu.splitlines():
                fields = shlex.split(line, comments=True)
                if fields and (fields[0] == "$window_background_image"
                               or not fields[0].startswith("$")):
                    asset = Path(fields[1]).relative_to("/usr/share/wateros")
                    self.assertTrue((output / asset).is_file(), asset)

    def test_dependency_cycle_is_rejected(self) -> None:
        def package(name: str) -> userland.Package:
            dependency = "right" if name == "left" else "left"
            return userland.Package(name, "1", Path("."), None, ("rv",),
                                    (dependency,), Path(__file__), "/", (), ())

        with mock.patch.object(userland, "load_package", side_effect=package):
            with self.assertRaisesRegex(userland.UserlandError, "dependency cycle"):
                userland.resolve_packages(("left",), "rv")


class CompositionTests(unittest.TestCase):
    def package(self, name: str, overwrite: tuple[str, ...] = ()) -> userland.Package:
        return userland.Package(name, "1", Path("."), None, ("rv",), (),
                                Path(__file__), "/", overwrite, ())

    def test_path_collision_is_rejected(self) -> None:
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            first = root / "first"
            second = root / "second"
            staging = root / "staging"
            for source, content in ((first, "one"), (second, "two")):
                (source / "bin").mkdir(parents=True)
                (source / "bin/tool").write_text(content, encoding="utf-8")
            owners: dict[str, str] = {}
            userland.merge_package(first, staging, package=self.package("first"),
                                   owners=owners)
            with self.assertRaisesRegex(userland.UserlandError, "already owned"):
                userland.merge_package(second, staging, package=self.package("second"),
                                       owners=owners)

    def test_explicit_overwrite_is_allowed(self) -> None:
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            first = root / "first"
            second = root / "second"
            staging = root / "staging"
            for source, content in ((first, "one"), (second, "two")):
                (source / "bin").mkdir(parents=True)
                (source / "bin/tool").write_text(content, encoding="utf-8")
            owners: dict[str, str] = {}
            userland.merge_package(first, staging, package=self.package("first"),
                                   owners=owners)
            userland.merge_package(second, staging,
                                   package=self.package("second", ("/bin/tool",)),
                                   owners=owners)
            self.assertEqual((staging / "bin/tool").read_text(encoding="utf-8"), "two")
            self.assertEqual(owners["/bin/tool"], "second")

    def test_identical_file_from_two_packages_is_shared(self) -> None:
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            first = root / "first"
            second = root / "second"
            staging = root / "staging"
            for source in (first, second):
                (source / "etc").mkdir(parents=True)
                (source / "etc/certificates").write_text("same", encoding="utf-8")
            owners: dict[str, str] = {}
            userland.merge_package(first, staging, package=self.package("first"),
                                   owners=owners)
            userland.merge_package(second, staging, package=self.package("second"),
                                   owners=owners)
            self.assertEqual(owners["/etc/certificates"], "first")

    def test_preserve_existing_keeps_compatible_shared_loader(self) -> None:
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            first = root / "first"
            second = root / "second"
            staging = root / "staging"
            for source, content in ((first, "compatible"), (second, "other")):
                (source / "lib").mkdir(parents=True)
                (source / "lib/ld-musl-riscv64.so.1").write_text(content, encoding="utf-8")
            owners: dict[str, str] = {}
            userland.merge_package(first, staging, package=self.package("first"),
                                   owners=owners)
            package = self.package("second")
            package = dataclasses.replace(package,
                                          preserve_existing=("/lib/ld-musl-riscv64.so.1",))
            userland.merge_package(second, staging, package=package, owners=owners)
            self.assertEqual((staging / "lib/ld-musl-riscv64.so.1").read_text(encoding="utf-8"),
                             "compatible")

    def test_cache_key_changes_with_input(self) -> None:
        architecture = userland.load_architecture("rv")
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            package_dir = root / "package"
            package_dir.mkdir()
            build_script = package_dir / "build.py"
            build_script.write_text("# first\n", encoding="utf-8")
            package = userland.Package("sample", "1", package_dir, None, ("rv",), (),
                                       build_script, "/", (), ())
            before = userland.package_cache_key(package, architecture, "cc 1")
            build_script.write_text("# second\n", encoding="utf-8")
            after = userland.package_cache_key(package, architecture, "cc 1")
            self.assertNotEqual(before, after)

    def test_cache_key_ignores_python_bytecode(self) -> None:
        architecture = userland.load_architecture("rv")
        with tempfile.TemporaryDirectory() as temporary:
            package_dir = Path(temporary) / "package"
            package_dir.mkdir()
            build_script = package_dir / "build.py"
            build_script.write_text("# source\n", encoding="utf-8")
            package = userland.Package("sample", "1", package_dir, None, ("rv",), (),
                                       build_script, "/", (), ())
            before = userland.package_cache_key(package, architecture, "cc 1")
            bytecode = package_dir / "__pycache__/build.cpython-312.pyc"
            bytecode.parent.mkdir()
            bytecode.write_bytes(b"host-specific bytecode")
            after = userland.package_cache_key(package, architecture, "cc 1")
            self.assertEqual(before, after)

    def test_manifest_is_path_sorted_and_hashes_files(self) -> None:
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            (root / "z").write_bytes(b"z")
            (root / "a").mkdir()
            (root / "a/file").write_bytes(b"wateros")
            manifest = userland.file_manifest(root)
            paths = [entry["path"] for entry in manifest]
            self.assertEqual(paths, ["/a", "/z", "/a/file"])
            file_entry = next(entry for entry in manifest if entry["path"] == "/a/file")
            self.assertEqual(file_entry["sha256"], hashlib.sha256(b"wateros").hexdigest())


class PackageBuildTests(unittest.TestCase):
    def test_loongarch_jvm_works_with_lib64_only_search_path(self) -> None:
        with mock.patch.object(sys, "path", sys.path.copy()):
            recipe = runpy.run_path(str(userland.PACKAGE_ROOT / "openjdk21/build.py"))
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            libraries = [root / "lib" / name for name in recipe["GLIBC_RUNTIME_LIBRARIES"]]
            libraries.append(root / "usr/lib/libz.so.1")
            for library in libraries:
                library.parent.mkdir(parents=True, exist_ok=True)
                library.touch()
            recipe["link_loongarch_runtime"](root)
            for directory in ("lib64", "usr/lib64"):
                for library in libraries:
                    self.assertTrue((root / directory / library.name).samefile(library))

    def test_base_layout_permissions_and_mount_points(self) -> None:
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            destination = root / "destdir"
            destination.mkdir()
            context = root / "context.json"
            context.write_text(json.dumps({
                "user_root": str(userland.USER_ROOT),
                "destdir": str(destination),
            }), encoding="utf-8")
            subprocess.run([sys.executable,
                            str(userland.PACKAGE_ROOT / "base-layout/build.py"),
                            "--context", str(context)], check=True)
            self.assertEqual((destination / "root").stat().st_mode & 0o7777, 0o700)
            for path in ("tmp", "var/tmp", "dev/shm"):
                self.assertEqual((destination / path).stat().st_mode & 0o7777, 0o1777)
            self.assertEqual((destination / "var/run").readlink(), Path("../run"))
            self.assertTrue((destination / "etc/profile.d").is_dir())
            self.assertTrue((destination / "etc/init.d/wateros-console").is_file())
            for script in ("dispatch.sh", "shell.sh", "competition.sh", "rescue.sh"):
                relative = Path("lib/wateros") / script
                self.assertEqual((destination / relative).read_bytes(),
                                 (userland.USER_ROOT / "initramfs" / relative).read_bytes())


if __name__ == "__main__":
    unittest.main()
