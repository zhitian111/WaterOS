"""Merge runtime packages into a root filesystem and record the installed files."""

from __future__ import annotations

import hashlib
import json
import os
import shutil
from collections.abc import Iterable
from pathlib import Path

from . import UserlandError, remove
from .dependencies import Package
from .toolchain import Architecture


OVERLAY_REPLACE_PREFIXES = (
    "/bin", "/sbin", "/usr/bin", "/usr/sbin", "/etc/wateros",
    "/opt/wateros", "/root", "/var/lib/wateros",
)


def iter_entries(root: Path) -> Iterable[Path]:
    return sorted(root.rglob("*"), key=lambda path: (len(path.relative_to(root).parts),
                                                     path.relative_to(root).as_posix()))


def _lexists(path: Path) -> bool:
    return path.exists() or path.is_symlink()


def merge_package(source: Path, staging: Path, *, package: Package,
                  owners: dict[str, str]) -> None:
    allowed = set(package.allow_overwrite)
    preserved = set(package.preserve_existing)
    for entry in iter_entries(source):
        relative = entry.relative_to(source)
        logical = "/" + relative.as_posix()
        target = staging / relative
        previous = owners.get(logical)
        if entry.is_dir() and not entry.is_symlink():
            if _lexists(target) and not target.is_dir():
                raise UserlandError(f"{package.name}: directory conflicts with {logical} from {previous}")
            target.mkdir(parents=True, exist_ok=True)
            shutil.copystat(entry, target, follow_symlinks=False)
            owners.setdefault(logical, package.name)
            continue
        if _lexists(target):
            if logical in preserved:
                continue
            if logical not in allowed:
                # Independent packages may ship an identical shared asset
                # (for example the CA bundle).  It has a single owner in the
                # composed rootfs, so keep that copy without requiring an
                # arbitrary overwrite declaration.
                if (entry.is_file() and target.is_file()
                        and entry.read_bytes() == target.read_bytes()):
                    continue
                raise UserlandError(f"{package.name}: path {logical} is already owned by {previous}")
            remove(target)
        target.parent.mkdir(parents=True, exist_ok=True)
        if entry.is_symlink():
            target.symlink_to(os.readlink(entry))
        else:
            shutil.copy2(entry, target)
        owners[logical] = package.name


def file_manifest(root: Path) -> list[dict[str, object]]:
    manifest: list[dict[str, object]] = []
    for entry in iter_entries(root):
        relative = "/" + entry.relative_to(root).as_posix()
        stat = entry.lstat()
        item: dict[str, object] = {"path": relative, "mode": stat.st_mode & 0o7777}
        if entry.is_symlink():
            item.update(kind="symlink", target=os.readlink(entry))
        elif entry.is_dir():
            item.update(kind="directory")
        else:
            digest = hashlib.sha256(entry.read_bytes()).hexdigest()
            item.update(kind="file", size=stat.st_size, sha256=digest)
        manifest.append(item)
    return manifest


def staging_paths(build_root: Path, arch: str, build_id: str) -> tuple[Path, Path]:
    """A named build has its own staging tree and manifest, sharing package caches."""
    staging = build_root / "staging" / arch
    name = f"wateros-{arch}"
    if build_id:
        # The unnamed build clears <arch>/rootfs. A named staging tree must
        # never live under that directory or alias its parent via a path.
        if build_id in (".", "..", "rootfs") or Path(build_id).name != build_id:
            raise UserlandError(f"invalid WATEROS_USER_BUILD_ID: {build_id!r}")
        staging /= build_id
        name += f"-{build_id}"
    return staging / "rootfs", build_root / "manifests" / f"{name}.json"


def install_packages(outputs: list[tuple[Package, Path, str]], architecture: Architecture,
                     package_names: tuple[str, ...], toolchain: str, *,
                     staging: Path, manifest_path: Path) -> Path:
    remove(staging)
    staging.mkdir(parents=True)
    owners: dict[str, str] = {}
    for package, root, _ in outputs:
        merge_package(root, staging, package=package, owners=owners)
    metadata_dir = staging / "var/lib/wateros"
    metadata_dir.mkdir(parents=True, exist_ok=True)
    package_metadata = {
        "schema": 2,
        "architecture": architecture.name,
        "triple": architecture.triple,
        "requested_packages": list(package_names),
        "toolchain": toolchain,
        "packages": [
            {
                "name": package.name,
                "version": package.version,
                "input_sha256": key,
                "output_sha256": hashlib.sha256(
                    json.dumps(file_manifest(root), sort_keys=True,
                               separators=(",", ":")).encode()
                ).hexdigest(),
            }
            for package, root, key in outputs
        ],
    }
    (metadata_dir / "packages.json").write_text(
        json.dumps(package_metadata, indent=2, sort_keys=True) + "\n", encoding="utf-8")
    manifest = file_manifest(staging)
    manifest_path.parent.mkdir(parents=True, exist_ok=True)
    manifest_path.write_text(json.dumps(manifest, indent=2, sort_keys=True) + "\n",
                             encoding="utf-8")
    print(f"[userland] staging: {staging}")
    print(f"[userland] manifest: {manifest_path}")
    return staging
