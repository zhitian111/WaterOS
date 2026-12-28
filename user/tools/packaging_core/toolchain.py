"""Resolve target flags, discover cross tools, and verify static linking."""

from __future__ import annotations

import dataclasses
import os
import shlex
import shutil
import subprocess
import sys
import tempfile
from collections.abc import Callable
from pathlib import Path

from . import UserlandError, load_toml


@dataclasses.dataclass(frozen=True)
class Architecture:
    name: str
    triple: str
    cross_compile: str
    kernel_arch: str
    cflags: tuple[str, ...]
    elf_machine: str


def _is_arch_linux() -> bool:
    try:
        return "ID=arch" in Path("/etc/os-release").read_text(encoding="utf-8")
    except OSError:
        return False


def _archlinux_rv_musl_prefix(build_root: Path) -> str | None:
    """Return a complete RV musl prefix for Arch's split toolchain packages."""
    tools = {
        "gcc": shutil.which("riscv64-linux-musl-gcc"),
        "ar": shutil.which("riscv64-linux-gnu-ar"),
        "ranlib": shutil.which("riscv64-linux-gnu-ranlib"),
        "strip": shutil.which("riscv64-linux-gnu-strip"),
        "readelf": shutil.which("riscv64-linux-gnu-readelf"),
    }
    if not all(tools.values()):
        return None
    directory = build_root / "toolchains" / "rv" / "archlinux-compat" / "bin"
    directory.mkdir(parents=True, exist_ok=True)
    prefix = directory / "riscv64-linux-musl-"
    for suffix, target in tools.items():
        link = Path(f"{prefix}{suffix}")
        try:
            link.symlink_to(target)
        except FileExistsError:
            # Two different images can discover the same host tools concurrently.
            if not link.is_symlink() or os.readlink(link) != target:
                raise UserlandError(f"unexpected Arch RV compatibility tool: {link}")
    return str(prefix)


def _archlinux_la_glibc_prefix() -> str | None:
    """Return Arch's complete LoongArch GNU toolchain prefix when installed."""
    prefix = "loongarch64-unknown-linux-gnu-"
    required = ("gcc", "ar", "ranlib", "strip", "readelf")
    if not all(shutil.which(f"{prefix}{suffix}") for suffix in required):
        return None
    return prefix


def load_architecture(name: str, *, config_root: Path, build_root: Path,
                      is_arch_linux: Callable[[], bool], discover: bool) -> Architecture:
    """Read the target. With discovery off, never probe or write host toolchains."""
    raw = load_toml(config_root / "architectures.toml").get("architectures", {})
    if name not in raw:
        raise UserlandError(f"unknown architecture {name!r}; choose one of {sorted(raw)}")
    entry = raw[name]
    cross = os.environ.get(entry["cross_env"])
    if cross is None and discover:
        managed = build_root / "toolchains" / name / "bin" / entry["cross_compile"]
        if Path(f"{managed}gcc").is_file():
            cross = str(managed)
        elif is_arch_linux():
            cross = (_archlinux_rv_musl_prefix(build_root) if name == "rv"
                     else _archlinux_la_glibc_prefix())
    if cross is None:
        cross = entry["cross_compile"]
    if not cross:
        raise UserlandError(f"empty cross compiler prefix for architecture {name}")
    try:
        flags = shlex.split(os.environ.get("WATEROS_USER_CFLAGS", ""))
    except ValueError as error:
        raise UserlandError(f"invalid WATEROS_USER_CFLAGS: {error}") from error
    return Architecture(name=name, triple=entry["triple"], cross_compile=cross,
                        kernel_arch=entry["kernel_arch"],
                        cflags=(*entry.get("cflags", ()), *flags),
                        elf_machine=entry["elf_machine"])


def find_tool(name: str) -> str:
    result = shutil.which(name)
    if result is None:
        raise UserlandError(f"required tool not found: {name}")
    return result


def find_readelf(architecture: Architecture) -> str:
    cross = shutil.which(f"{architecture.cross_compile}readelf")
    return cross or find_tool("readelf")


def compiler_version(architecture: Architecture) -> str:
    compiler = find_tool(f"{architecture.cross_compile}gcc")
    completed = subprocess.run([compiler, "--version"], check=True, text=True,
                               capture_output=True)
    return completed.stdout.splitlines()[0]


def target_library(context: dict, name: str, fallback: Path) -> Path:
    """Locate a target shared library or loader and reject host-architecture files."""
    compiler = f"{context['cross_compile']}gcc"
    result = subprocess.run([compiler, *context.get("cflags", ()), f"-print-file-name={name}"],
                            check=True, text=True, capture_output=True)
    path = Path(result.stdout.strip())
    # GCC echoes the bare name when the requested file is outside its sysroot.
    if not path.is_absolute() or not path.is_file():
        path = fallback
    if not path.is_file():
        raise UserlandError(f"target library {name} not found via {compiler} or at {path}")
    header = subprocess.run([context["readelf"], "-h", str(path)], check=True,
                            env={**os.environ, "LC_ALL": "C"}, text=True, capture_output=True)
    expected = context["elf_machine"]
    machine = next((line.partition(":")[2].strip() for line in header.stdout.splitlines()
                    if line.strip().startswith("Machine:")), "")
    if machine.lower() != expected.lower():
        raise UserlandError(f"{path}: expected ELF machine {expected}, got {machine!r}")
    return path


def doctor(architecture: Architecture, *, user_root: Path, static_probe: bool = True) -> list[str]:
    errors: list[str] = []
    if sys.version_info < (3, 11):
        errors.append("Python 3.11 or newer is required")
    for tool in ("gcc", "make", "patch", "mke2fs", "debugfs", "e2fsck", "dumpe2fs"):
        if shutil.which(tool) is None:
            errors.append(f"missing host tool: {tool}")
    for suffix in ("gcc", "ar", "strip"):
        if shutil.which(f"{architecture.cross_compile}{suffix}") is None:
            errors.append(f"missing cross tool: {architecture.cross_compile}{suffix}")
    busybox_required = ("Makefile", "Config.in", "LICENSE")
    if not all((user_root / "vendor/busybox" / item).is_file()
               for item in busybox_required):
        errors.append("vendored BusyBox source is incomplete")
    compiler = shutil.which(f"{architecture.cross_compile}gcc")
    readelf = None
    try:
        readelf = find_readelf(architecture)
    except UserlandError as error:
        errors.append(str(error))
    if compiler:
        try:
            machine = subprocess.run([compiler, "-dumpmachine"], check=True, text=True,
                                     capture_output=True).stdout.strip()
            expected = "riscv64" if architecture.name == "rv" else "loongarch64"
            if expected not in machine:
                errors.append(f"compiler target {machine!r} is not {expected}")
        except subprocess.CalledProcessError as error:
            errors.append(f"cannot query compiler target: {error}")
    if static_probe and compiler and readelf:
        try:
            with tempfile.TemporaryDirectory(prefix="wateros-user-doctor-") as temporary:
                root = Path(temporary)
                source = root / "probe.c"
                binary = root / "probe"
                source.write_text("int main(void) { return 0; }\n", encoding="utf-8")
                subprocess.run([compiler, *architecture.cflags, "-static", str(source),
                                "-o", str(binary)], check=True, capture_output=True)
                header = subprocess.run([readelf, "-h", str(binary)], check=True,
                                        text=True, capture_output=True).stdout
                program = subprocess.run([readelf, "-l", str(binary)], check=True,
                                         text=True, capture_output=True).stdout
                dynamic = subprocess.run([readelf, "-d", str(binary)], check=True,
                                         text=True, capture_output=True).stdout
                if architecture.elf_machine.lower() not in header.lower():
                    errors.append("static probe has the wrong ELF architecture")
                if "INTERP" in program:
                    errors.append("static probe unexpectedly contains PT_INTERP")
                if "NEEDED" in dynamic:
                    errors.append("static probe unexpectedly needs a shared library")
        except subprocess.CalledProcessError as error:
            detail = error.stderr.decode(errors="replace") if isinstance(error.stderr, bytes) else error.stderr
            errors.append(f"static link probe failed: {(detail or error).strip()}")
    return errors
