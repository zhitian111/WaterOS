"""Build immutable package outputs, shared between initramfs and disk images.

Each recipe owns two trees: root (runtime files) and export (build inputs
for direct consumers). No package lock is held while waiting on a dependency.
"""

from __future__ import annotations

import dataclasses
import fcntl
import hashlib
import json
import os
import shutil
import subprocess
import sys
from pathlib import Path

from . import UserlandError, remove
from .dependencies import Package, PackagePlan
from .toolchain import Architecture, find_tool


def _cache_entry_is_ignored(path: Path) -> bool:
    """Exclude interpreter/VCS artifacts which are not package inputs."""
    return ("__pycache__" in path.parts or ".git" in path.parts
            or path.suffix in (".pyc", ".pyo"))


def hash_path(path: Path, digest: "hashlib._Hash") -> None:
    if not path.exists() and not path.is_symlink():
        raise UserlandError(f"cache input is missing: {path}")
    if path.is_symlink():
        digest.update(f"{path.lstat().st_mode & 0o7777:o}\0".encode())
        digest.update(b"L\0" + os.readlink(path).encode() + b"\0")
        return
    if path.is_file():
        digest.update(b"F\0" + path.name.encode() + b"\0")
        digest.update(f"{path.stat().st_mode & 0o7777:o}\0".encode())
        with path.open("rb") as source:
            for chunk in iter(lambda: source.read(1024 * 1024), b""):
                digest.update(chunk)
        return
    digest.update(b"D\0" + f"{path.stat().st_mode & 0o7777:o}\0".encode())
    for entry in sorted(path.rglob("*"), key=lambda item: item.as_posix()):
        if _cache_entry_is_ignored(entry.relative_to(path)):
            continue
        relative = entry.relative_to(path).as_posix().encode()
        digest.update(relative + b"\0")
        if entry.is_symlink():
            digest.update(f"{entry.lstat().st_mode & 0o7777:o}\0".encode())
            digest.update(b"L\0" + os.readlink(entry).encode() + b"\0")
        elif entry.is_file():
            digest.update(b"F\0")
            digest.update(f"{entry.stat().st_mode & 0o7777:o}\0".encode())
            with entry.open("rb") as source:
                for chunk in iter(lambda: source.read(1024 * 1024), b""):
                    digest.update(chunk)
        elif entry.is_dir():
            digest.update(b"D\0" + f"{entry.stat().st_mode & 0o7777:o}\0".encode())


def cache_keys(plan: PackagePlan, architecture: Architecture,
               toolchain_version: str, source_date_epoch: str) -> dict[str, str]:
    """Propagate recipe changes through build edges only, in topological order."""
    keys: dict[str, str] = {}
    for package in plan.build_order:
        digest = hashlib.sha256()
        # Bump when the framework changes how identical recipe inputs are built.
        digest.update(b"wateros-userland-package-v2\0")
        inputs = {
            "architecture": dataclasses.asdict(architecture),
            "toolchain": toolchain_version,
            "epoch": source_date_epoch,
            "build_dependencies": {dep: keys[dep] for dep in package.build_dependencies},
        }
        digest.update(json.dumps(inputs, sort_keys=True).encode())
        hash_path(package.directory, digest)
        if package.source is not None:
            hash_path(package.source, digest)
        for extra in package.inputs:
            hash_path(extra, digest)
        keys[package.name] = digest.hexdigest()
    return keys


def apply_patches(work: Path, patches: Path) -> None:
    """Apply a source tree's patches in stable order, including unpacked downloads."""
    for patch in sorted(patches.glob("*.patch")):
        subprocess.run([find_tool("patch"), "-p1", "-i", str(patch.resolve())],
                       cwd=work, check=True)


@dataclasses.dataclass(frozen=True)
class PackageOutput:
    root: Path
    key: str
    export_dir: Path
    export_sha256: str


def _export_digest(path: Path) -> str:
    digest = hashlib.sha256()
    hash_path(path, digest)
    return digest.hexdigest()


def build(plan: PackagePlan, architecture: Architecture, jobs: int, toolchain_version: str,
          *, build_root: Path, user_root: Path, source_date_epoch: str,
          readelf: str) -> dict[str, PackageOutput]:
    keys = cache_keys(plan, architecture, toolchain_version, source_date_epoch)
    results: dict[str, PackageOutput] = {}
    for package in plan.build_order:
        cache_key = keys[package.name]
        cache = build_root / "packages" / architecture.name / package.name / cache_key
        work = build_root / "work" / architecture.name / f"{package.name}-{cache_key[:12]}"
        dependencies = {name: results[name] for name in package.build_dependencies}
        # Keep the lock outside the tree removed on a failed build. The next
        # consumer sees only committed exports after this producer has returned.
        cache.parent.mkdir(parents=True, exist_ok=True)
        with (cache.parent / ".build.lock").open("a") as lock:
            fcntl.flock(lock, fcntl.LOCK_EX)
            results[package.name] = _build_locked(
                package, architecture, jobs, cache, cache_key, work, dependencies,
                user_root=user_root, source_date_epoch=source_date_epoch, readelf=readelf)
    return results


def _build_locked(package: Package, architecture: Architecture, jobs: int,
                  cache: Path, cache_key: str, work: Path,
                  dependencies: dict[str, PackageOutput], *,
                  user_root: Path, source_date_epoch: str, readelf: str) -> PackageOutput:
    destdir = cache / "root"
    export_dir = cache / "export"
    complete = cache / ".complete"
    exports = cache / "exports.json"
    # A toolchain may recreate different files under an unchanged recipe key.
    # Validate both what we consumed and what we are about to expose.
    consumed = {name: output.export_sha256 for name, output in dependencies.items()}

    def provenance(digest: str) -> bytes:
        return json.dumps({"export": digest, "dependencies": consumed},
                          sort_keys=True).encode()

    if (complete.is_file() and complete.read_bytes() == (cache_key + "\n").encode()
            and destdir.is_dir() and export_dir.is_dir() and exports.is_file()):
        digest = _export_digest(export_dir)
        if exports.read_bytes() == provenance(digest):
            print(f"[userland] cache hit {package.name} {cache_key[:12]}")
            return PackageOutput(destdir, cache_key, export_dir, digest)

    remove(cache)
    destdir.mkdir(parents=True)
    export_dir.mkdir()
    remove(work)
    if package.source is not None:
        shutil.copytree(package.source, work, symlinks=True)
    else:
        work.mkdir(parents=True)
    apply_patches(work, package.directory / "patches")
    context = {
        "arch": architecture.name,
        "triple": architecture.triple,
        "cross_compile": architecture.cross_compile,
        "kernel_arch": architecture.kernel_arch,
        "cflags": list(architecture.cflags),
        "elf_machine": architecture.elf_machine,
        "readelf": readelf,
        "jobs": jobs,
        "source_date_epoch": source_date_epoch,
        "user_root": str(user_root),
        "package_dir": str(package.directory),
        "install_prefix": package.install_prefix,
        "source_dir": str(package.source) if package.source else "",
        "work_dir": str(work),
        "destdir": str(destdir),
        "export_dir": str(export_dir),
        "build_dependencies": {name: str(output.export_dir)
                               for name, output in dependencies.items()},
    }
    context_path = cache / "context.json"
    context_path.write_text(json.dumps(context, indent=2, sort_keys=True) + "\n",
                            encoding="utf-8")
    print(f"[userland] build {package.name} {cache_key[:12]}")
    try:
        subprocess.run([sys.executable, str(package.build_script), "--context",
                        str(context_path)], cwd=user_root, check=True)
        digest = _export_digest(export_dir)
        exports.write_bytes(provenance(digest))
        complete.write_text(cache_key + "\n", encoding="utf-8")
    except Exception:
        remove(cache)
        raise
    return PackageOutput(destdir, cache_key, export_dir, digest)
