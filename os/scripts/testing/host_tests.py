#!/usr/bin/env python3
"""在宿主机离线运行 WaterOS 的 Rust 组件和独立模块测试。"""

from __future__ import annotations

import os
import shutil
import subprocess
import sys
import tempfile
from pathlib import Path

if sys.version_info < (3, 11):
    raise SystemExit("需要 Python 3.11 或更高版本")
import tomllib

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(ROOT / "scripts"))

from source.argparse_utils import ChineseArgumentParser

HARNESS = ROOT / "scripts/testing/host"
OUTPUT = ROOT / "target/host-tests"

# 组件的 CLI 名和包名来自同一份清单。两个 API 在独立模块中需要保留 Rust crate 名。
with (HARNESS / "Cargo.toml.in").open("rb") as stream:
    dependencies_in_template = tomllib.load(stream)["dependencies"]
ALIASES = {"mm-api": "mm", "syscall-api": "syscall"}
LIBRARIES = {
    ALIASES.get(key, key): spec["package"]
    for key, spec in dependencies_in_template.items()
    if isinstance(spec, dict) and "path" in spec and key != "task-api"
}
MODULES = {
    "process": "进程表与地址空间所有权",
    "abi": "系统调用布局、路径和 mmap 标志",
    "elf": "ELF 头部、程序段和 VMA",
}


def cargo(*args: str | Path) -> None:
    # Cargo 的离线模式不约束 rustup。缺失工具链时交给 setup 入口处理。
    subprocess.run(["cargo", *args], cwd=ROOT, check=True,
                   env=dict(os.environ, RUSTUP_AUTO_INSTALL="0"))


def dependencies(lock: Path) -> set[tuple[str, ...]]:
    """比较版本、来源与校验和，允许 Cargo 裁掉宿主测试不使用的依赖。"""
    with lock.open("rb") as stream:
        packages = tomllib.load(stream)["package"]
    return {
        (pkg["name"], pkg["version"], pkg.get("source", ""), pkg.get("checksum", ""))
        for pkg in packages
        if pkg["name"] != "wateros-host-tests"
    }


def prepare(directory: Path, fetch: bool) -> Path:
    # 独立工作区需要自己的根包条目，不能直接要求 Cargo --locked 使用内核锁文件。
    manifest = directory / "Cargo.toml"
    lock = directory / "Cargo.lock"
    shutil.copyfile(HARNESS / "Cargo.toml.in", manifest)
    shutil.copyfile(ROOT / "Cargo.lock", lock)
    pinned = dependencies(lock)
    mode = [] if fetch else ["--offline"]
    cargo("fetch", *mode, "--manifest-path", manifest)
    unexpected = dependencies(lock) - pinned
    if unexpected:
        versions = ", ".join(f"{name} {version}" for name, version, *_ in sorted(unexpected))
        raise ValueError(f"宿主依赖与 os/Cargo.lock 不一致，请核对组件依赖及本地补丁。涉及 {versions}")
    return manifest


def run_tests(manifest: Path, selected: list[str]) -> None:
    base = ["test", "--frozen", "--manifest-path", manifest,
            "--target-dir", OUTPUT / "build", "--target", "host-tuple"]
    libs = [LIBRARIES[key] for key in LIBRARIES if key in selected]
    modules = [key for key in MODULES if key in selected]
    if libs:
        print("[host] 运行组件测试", *libs, flush=True)
        flags = [arg for name in libs for arg in ("-p", name)]
        cargo(*base, "--lib", *flags)
    if modules:
        print("[host] 运行独立模块测试", *modules, flush=True)
        flags = [arg for name in modules for arg in ("--test", name)]
        cargo(*base, *flags)


def main() -> int:
    cases = {**LIBRARIES, **MODULES}
    parser = ChineseArgumentParser(description=__doc__)
    action = parser.add_mutually_exclusive_group()
    action.add_argument("--list", action="store_true", help="列出测试组，不调用 Cargo")
    action.add_argument("--fetch", action="store_true", help="仅预取全部依赖，允许 Cargo 联网")
    action.add_argument("--case", choices=cases, action="append", help="选择测试组，可重复。默认运行所有组")
    args = parser.parse_args()
    if args.list:
        for key, label in cases.items():
            print(f"{key:14} {label}")
        return 0
    try:
        OUTPUT.mkdir(parents=True, exist_ok=True)
        with tempfile.TemporaryDirectory(prefix="project-", dir=OUTPUT) as tmp:
            manifest = prepare(Path(tmp), args.fetch)
            if args.fetch:
                print("[host] 宿主测试依赖已预取，可离线运行")
            else:
                run_tests(manifest, args.case or list(cases))
    except subprocess.CalledProcessError as error:
        if error.cmd[1] == "fetch" and not args.fetch:
            print("[host] 离线解析失败。若 Cargo 缓存不全，请联网运行 "
                  "python3 scripts/testing/host_tests.py --fetch", file=sys.stderr)
        return 1
    except (OSError, ValueError) as error:
        print(f"[host] {error}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
