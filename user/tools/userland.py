#!/usr/bin/env python3
"""Build composable WaterOS userspace packages and EXT4 images.

The tool deliberately uses only the Python standard library.  Package build
scripts receive a JSON context and install into an isolated DESTDIR; only this
orchestrator is allowed to merge package outputs into a root filesystem.
"""

from __future__ import annotations

import argparse
import os
import shutil  # Kept for callers patching userland.shutil.which in host tests.
import subprocess
import sys
from collections.abc import Iterable
from functools import partial
from pathlib import Path

# The kernel also runs initramfs.py directly from a minimal source export.
if __package__:
    from .packaging_core import UserlandError, cache, dependencies, install, load_toml, toolchain
else:
    from packaging_core import UserlandError, cache, dependencies, install, load_toml, toolchain

USER_ROOT = Path(__file__).resolve().parents[1]
CONFIG_ROOT = USER_ROOT / "configs"
PACKAGE_ROOT = USER_ROOT / "packages"
BUILD_ROOT = USER_ROOT / "build"
SOURCE_DATE_EPOCH = "1704067200"

# Preserve the library entry points used by the bootstrap and image tools.
# Read roots at call time so an isolated build never uses a stale global path.
Architecture = toolchain.Architecture
Package = dependencies.Package
PackagePlan = dependencies.PackagePlan
OVERLAY_REPLACE_PREFIXES = install.OVERLAY_REPLACE_PREFIXES
_is_arch_linux = toolchain._is_arch_linux
find_tool = toolchain.find_tool
find_readelf = toolchain.find_readelf
compiler_version = toolchain.compiler_version
hash_path = cache.hash_path
parse_excluded_package_names = dependencies.parse_excluded_package_names
iter_entries = install.iter_entries
merge_package = install.merge_package
file_manifest = install.file_manifest


def load_architecture(name: str, *, discover: bool = True) -> Architecture:
    """Set discover=False for read-only planning without local toolchain probes."""
    return toolchain.load_architecture(name, config_root=CONFIG_ROOT, build_root=BUILD_ROOT,
                                       is_arch_linux=_is_arch_linux, discover=discover)


def doctor(architecture: Architecture, *, static_probe: bool = True) -> list[str]:
    return toolchain.doctor(architecture, user_root=USER_ROOT, static_probe=static_probe)


def load_package(name: str, *, validate_sources: bool = True) -> Package:
    return dependencies.load_package(name, package_root=PACKAGE_ROOT, user_root=USER_ROOT,
                                     validate_sources=validate_sources)


def available_package_names(architecture: str) -> tuple[str, ...]:
    return dependencies.available_package_names(architecture, package_root=PACKAGE_ROOT)


def parse_package_names(value: str, architecture: str) -> tuple[str, ...]:
    return dependencies.parse_package_names(value, architecture, package_root=PACKAGE_ROOT,
                                            preset_root=USER_ROOT.parent / "configs/presets")


def exclude_packages(package_names: tuple[str, ...], excluded_names: tuple[str, ...],
                     architecture: str) -> tuple[tuple[str, ...], dict[str, tuple[str, ...]]]:
    """Drop top-level requests requiring excluded packages, even before source checkout."""
    if not excluded_names:
        return package_names, {}
    _, skipped = dependencies.resolve(package_names, architecture, excluded=excluded_names,
                                      load=partial(load_package, validate_sources=False))
    kept = tuple(name for name in package_names if name not in skipped)
    if not kept:
        raise UserlandError("package exclusions removed every selected package")
    return kept, skipped


def plan_packages(package_names: Iterable[str], architecture: str, *,
                  validate_sources: bool = False) -> PackagePlan:
    """Return independent build and installation orders using metadata alone by default."""
    load = load_package if validate_sources else partial(load_package, validate_sources=False)
    plan, _ = dependencies.resolve(package_names, architecture, load=load)
    return plan


def resolve_packages(package_names: Iterable[str], architecture: str, *,
                     validate_sources: bool = True) -> list[Package]:
    """Return the runtime packages, in root filesystem merge order."""
    plan = plan_packages(package_names, architecture, validate_sources=validate_sources)
    return list(plan.install_order)


def _single_build(package: Package, architecture: Architecture) -> PackagePlan:
    def load(name: str) -> Package:
        return package if name == package.name else load_package(name)

    plan, _ = dependencies.resolve((package.name,), architecture.name, load=load, build_only=True)
    return plan


def package_cache_key(package: Package, architecture: Architecture,
                      toolchain_version: str) -> str:
    plan = _single_build(package, architecture)
    return cache.cache_keys(plan, architecture, toolchain_version, SOURCE_DATE_EPOCH)[package.name]


def _build(plan: PackagePlan, architecture: Architecture, jobs: int,
           toolchain_version: str) -> dict[str, cache.PackageOutput]:
    return cache.build(plan, architecture, jobs, toolchain_version,
                       build_root=BUILD_ROOT, user_root=USER_ROOT,
                       source_date_epoch=SOURCE_DATE_EPOCH, readelf=find_readelf(architecture))


def build_package(package: Package, architecture: Architecture, jobs: int,
                  toolchain_version: str) -> tuple[Path, str]:
    """Build one recipe and its build inputs without installing runtime dependencies."""
    plan = _single_build(package, architecture)
    output = _build(plan, architecture, jobs, toolchain_version)[package.name]
    return output.root, output.key


def build_packages(architecture: Architecture, package_names: tuple[str, ...],
                   jobs: int) -> Path:
    staging, manifest = install.staging_paths(
        BUILD_ROOT, architecture.name, os.environ.get("WATEROS_USER_BUILD_ID", ""))
    plan = plan_packages(package_names, architecture.name, validate_sources=True)
    errors = doctor(architecture)
    if errors:
        raise UserlandError("environment check failed:\n  - " + "\n  - ".join(errors))
    version = compiler_version(architecture)
    built = _build(plan, architecture, jobs, version)
    outputs = [(p, built[p.name].root, built[p.name].key) for p in plan.install_order]
    return install.install_packages(outputs, architecture, package_names, version,
                                    staging=staging, manifest_path=manifest)


def default_jobs() -> int:
    return max(1, os.cpu_count() or 1)


def add_build_arguments(parser: argparse.ArgumentParser) -> None:
    parser.add_argument("--arch", choices=("rv", "la"), required=True)
    parser.add_argument("--packages", default="all",
                        help="all, a preset, or a comma-separated package list")
    parser.add_argument("--exclude-packages", default="",
                        help="comma-separated packages to skip; dependents are skipped too")
    parser.add_argument("--jobs", type=int, default=default_jobs())


def parse_arguments() -> argparse.Namespace:
    parser = argparse.ArgumentParser(description=__doc__)
    commands = parser.add_subparsers(dest="command", required=True)
    commands.add_parser("presets", help="list package groups from configs/presets")
    doctor_parser = commands.add_parser("doctor", help="check host and cross tools")
    doctor_parser.add_argument("--arch", choices=("rv", "la"), required=True)
    build_parser = commands.add_parser("build", help="build and merge a rootfs staging tree")
    add_build_arguments(build_parser)
    image_parser = commands.add_parser("image", help="build a standalone EXT4 image")
    add_build_arguments(image_parser)
    def image_size(value: str) -> int | None:
        if value.lower() == "auto":
            return None
        try:
            return int(value)
        except ValueError as error:
            raise argparse.ArgumentTypeError("must be a positive MiB value or auto") from error
    image_parser.add_argument("--image-size-mb", type=image_size, default=None)
    image_parser.add_argument("--block-size", type=int, default=4096)
    image_parser.add_argument("--inode-size", type=int, default=256)
    image_parser.add_argument("--output", type=Path,
                              help="EXT4 path. With --disk, NAME.img also creates NAME.ext4")
    image_parser.add_argument("--disk", action="store_true",
                              help="also build a partitioned GPT/MBR disk image (.img)")
    image_parser.add_argument("--partition-table", choices=("gpt", "mbr"), default="gpt")
    image_parser.add_argument("--disk-size-mb", type=int, default=0,
                              help="disk image size in MiB (auto-sized with --filesystem-image)")
    image_parser.add_argument("--boot-dir", type=Path,
                              help="VisionFive 2 layout: P3 FAT boot from this dir, P4 ext4 rootfs")
    image_parser.add_argument("--boot-size-mb", type=int, default=64)
    image_parser.add_argument("--boot-layout", choices=("vf2", "boot-root"), default="vf2")
    image_parser.add_argument("--filesystem-image", dest="filesystem_images", action="append",
                              type=Path, default=[],
                              help="raw unpartitioned filesystem image for P2+")
    image_parser.add_argument("--filesystem-type", dest="filesystem_types", action="append",
                              default=[],
                              help="partition type for each --filesystem-image")
    overlay_parser = commands.add_parser("overlay", help="copy and augment an EXT4 image")
    add_build_arguments(overlay_parser)
    overlay_parser.add_argument("--base-image", type=Path, required=True)
    overlay_parser.add_argument("--output", type=Path)
    inspect_parser = commands.add_parser("inspect", help="inspect an image and embedded metadata")
    add_build_arguments(inspect_parser)
    inspect_parser.add_argument("--image", type=Path)
    return parser.parse_args()


def main() -> int:
    args = parse_arguments()
    # The standalone initramfs builder only imports package APIs.
    if __package__:
        from . import image as image_tool
    else:
        import image as image_tool
    try:
        if args.command == "presets":
            for path in sorted((USER_ROOT.parent / "configs/presets").glob("*.toml")):
                packages = load_toml(path).get("user", {}).get("packages")
                if packages:
                    print(f"  {path.stem:<10}= {','.join(packages)}")
            return 0
        architecture = load_architecture(args.arch)
        if args.command == "doctor":
            errors = doctor(architecture)
            if errors:
                print("[userland] doctor failed:", file=sys.stderr)
                for error in errors:
                    print(f"  - {error}", file=sys.stderr)
                return 1
            print(f"[userland] doctor passed: arch={architecture.name} "
                  f"cross={architecture.cross_compile}")
            return 0
        package_names = parse_package_names(args.packages, architecture.name)
        excluded_names = parse_excluded_package_names(args.exclude_packages)
        package_names, skipped = exclude_packages(package_names, excluded_names,
                                                   architecture.name)
        for name, reasons in skipped.items():
            print(f"[userland] skip {name}: excluded dependency "
                  f"{','.join(reasons)}")
        if args.jobs < 1:
            raise UserlandError("--jobs must be positive")
        if args.command == "build":
            build_packages(architecture, package_names, args.jobs)
            return 0
        if args.command == "image":
            if args.filesystem_images and not args.disk:
                raise UserlandError("--filesystem-image requires --disk")
            if args.filesystem_types and len(args.filesystem_types) != len(args.filesystem_images):
                raise UserlandError("--filesystem-type count must match --filesystem-image count")
            if args.boot_dir is not None and args.partition_table == "mbr":
                max_filesystem_images = 0 if args.boot_layout == "vf2" else 2
            else:
                max_filesystem_images = 3
            if args.partition_table == "mbr" and len(args.filesystem_images) > max_filesystem_images:
                raise UserlandError("MBR does not have enough primary partitions for the requested layout")
            output = args.output or image_tool.default_image_path(architecture.name)
            if args.disk and output.suffix == ".img":
                # The partitioned disk replaces <stem>.img. Keep the raw
                # filesystem and its checksum associated with a different file.
                disk = output
                output = disk.with_suffix(".ext4")
                print(f"[userland] --disk: {disk} is the whole disk, "
                      f"writing the raw filesystem and sidecars at {output}", file=sys.stderr)
            staging = build_packages(architecture, package_names, args.jobs)
            image_size_mb = image_tool.resolve_image_size(
                staging, args.image_size_mb, args.block_size, args.inode_size)
            image_tool.create_image(staging, output, architecture.name,
                                    image_size_mb, args.block_size, args.inode_size)
            if args.disk:
                disk_output = output.with_suffix(".img")
                disk_size = args.disk_size_mb or None
                image_tool.create_disk_image(staging, disk_output, architecture.name,
                                             image_size_mb, args.partition_table,
                                             args.boot_dir, args.boot_size_mb,
                                             args.filesystem_images, args.filesystem_types,
                                             disk_size, args.boot_layout)
            return 0
        if args.command == "overlay":
            staging = build_packages(architecture, package_names, args.jobs)
            output = args.output or image_tool.default_overlay_path(args.base_image,
                                                                    architecture.name)
            image_tool.create_overlay(staging, args.base_image, output,
                                      OVERLAY_REPLACE_PREFIXES,
                                      architecture.name)
            return 0
        if args.command == "inspect":
            image_path = args.image or image_tool.default_image_path(architecture.name)
            image_tool.inspect_image(image_path)
            return 0
        raise UserlandError(f"unhandled command {args.command}")
    except (UserlandError, image_tool.ImageError, subprocess.CalledProcessError, OSError) as error:
        print(f"[userland] error: {error}", file=sys.stderr)
        return 2


if __name__ == "__main__":
    raise SystemExit(main())
