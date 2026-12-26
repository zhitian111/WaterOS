#!/usr/bin/env python3
"""按 os/rust-toolchain.toml 准备 Rust，检查本地交叉编译和 QEMU 回归环境。"""
from __future__ import annotations

import argparse
import os
from pathlib import Path
import shutil
import subprocess
import sys

if sys.version_info < (3, 11):
    raise SystemExit("需要 Python 3.11 或更高版本")
import tomllib

ROOT = Path(__file__).resolve().parents[2]
USER = ROOT.parent / "user"
QEMU = {"rv": "qemu-system-riscv64", "la": "qemu-system-loongarch64"}


def output(*args: str) -> str:
    # 预检只读取已安装状态。安装必须通过显式的 setup 入口。
    return subprocess.check_output(args, cwd=ROOT, text=True,
                                   env=dict(os.environ, RUSTUP_AUTO_INSTALL="0")).strip()


def check_rust(spec: dict) -> list[str]:
    channel = spec["channel"]
    toolchains = output("rustup", "toolchain", "list").splitlines()
    if not any(name.startswith(channel + "-") for name in toolchains):
        return [f"缺少 {channel}，请运行 make setup-rust"]
    active = output("rustup", "show", "active-toolchain").split()[0]
    errors = []
    if not active.startswith(channel + "-"):
        errors.append(f"实际生效 {active}，项目要求 {channel}。检查 RUSTUP_TOOLCHAIN 和 rustup override list")
    targets = set(output("rustup", "target", "list", "--installed", "--toolchain", channel).split())
    for target in spec["targets"]:
        if target not in targets:
            errors.append(f"未安装 Rust target {target}，请运行 make setup-rust")
    components = output("rustup", "component", "list", "--installed", "--toolchain", channel).split()
    for item in spec["components"]:
        if not any(c == item or c.startswith(item + "-") for c in components):
            errors.append(f"缺少 {item}，请运行 make setup-rust")
    if not errors:
        print(f"[rust] {output('rustc', '--version')}  {' '.join(spec['targets'])}")
    return errors


def check_guest(arch: str, install: bool) -> list[str]:
    if not (USER / "tools/userland.py").is_file():
        return ["回归需要完整仓库中的 user/，仅检查 Rust 请使用 --rust-only"]
    sys.path.insert(0, str(USER / "tools"))
    import userland

    try:
        spec = userland.load_architecture(arch)
        if install and not shutil.which(spec.cross_compile + "gcc"):
            variable = userland.load_toml(USER / "configs/architectures.toml")["architectures"][arch]["cross_env"]
            if variable in os.environ:
                return [f"{variable} 指定的编译器不存在，请检查前缀或取消该变量"]
            subprocess.run(["make", "-C", str(USER), "setup", f"ARCH={arch}", "FORCE=0"], check=True)
            spec = userland.load_architecture(arch)
        errors = userland.doctor(spec)
        if not errors:
            print(f"[{arch}] {userland.compiler_version(spec)}")
    except userland.UserlandError as error:
        errors = [str(error)]
    if not shutil.which("mke2fs"):
        errors.append("缺少 mke2fs，请安装 e2fsprogs 用于生成临时测试盘")
    qemu = QEMU[arch]
    if shutil.which(qemu):
        print(f"[{arch}] {output(qemu, '--version').splitlines()[0]}")
    else:
        errors.append(f"缺少 {qemu}，请安装对应架构的 QEMU system emulator")
    return errors


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--arch", choices=QEMU, default="rv", help="目标架构，默认 rv")
    parser.add_argument("--install", action="store_true", help="按清单安装 Rust，缺少 Linux 交叉编译器时调用 user 的 setup")
    parser.add_argument("--rust-only", action="store_true", help="只处理 Rust 工具链及两个裸机目标")
    args = parser.parse_args()
    spec = tomllib.loads((ROOT / "rust-toolchain.toml").read_text())["toolchain"]
    try:
        if args.install:
            subprocess.run(["rustup", "toolchain", "install", spec["channel"], "--no-self-update", "--no-update",
                            "--profile", spec["profile"], "--target", ",".join(spec["targets"]),
                            "--component", ",".join(spec["components"])], cwd=ROOT, check=True)
        errors = check_rust(spec)
        if not args.rust_only:
            errors.extend(check_guest(args.arch, args.install))
    except (OSError, subprocess.CalledProcessError) as error:
        print(f"[环境] {error}", file=sys.stderr)
        return 1
    for error in errors:
        print(f"[环境] {error}", file=sys.stderr)
    return int(bool(errors))


if __name__ == "__main__":
    sys.exit(main())
