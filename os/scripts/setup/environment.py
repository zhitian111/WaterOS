#!/usr/bin/env python3
"""准备 Rust，检查交叉编译、QEMU 回归或实体板整盘打包所需的工具。"""
from __future__ import annotations

import argparse
from dataclasses import replace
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
sys.path.insert(0, str(ROOT / "scripts"))
from wos_build.platforms import Board, board_named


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


def check_disk_tools(board: Board) -> list[str]:
    """检查与 Make 的 bootdir 和 user/tools/root_image.py 对应的打包命令。"""
    required = ["sfdisk", "mkfs.ext4", "mkfs.vfat", "mcopy"]
    if board.layout == "vf2":
        # VF2 需要 extlinux 子目录。没有 mkimage 时仍能生成 uImage 并手动启动。
        required.extend(["riscv64-linux-gnu-objcopy", "mmd"])
        if not shutil.which("mkimage"):
            print(f"[{board.id}] 未找到 mkimage，将使用 Python 生成 uImage，"
                  "不生成 boot.scr，可手动 bootm", file=sys.stderr)
    else:
        # 2K1000 的启动分区平铺裸内核、DTB 和必需的 U-Boot 脚本。
        required.extend(["loongarch64-linux-gnu-objcopy", "dtc", "mkimage"])
    missing = [tool for tool in required if not shutil.which(tool)]
    if missing:
        return [f"{board.id} 整盘镜像缺少工具 {' '.join(missing)}"]
    print(f"[{board.id}] 整盘镜像工具 {' '.join(required)}")
    return []


def check_guest(arch: str, install: bool, board: Board | None = None) -> list[str]:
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
        if board and board.user_cflags:
            extra = tuple(flag for flag in board.user_cflags if flag not in spec.cflags)
            spec = replace(spec, cflags=spec.cflags + extra)
        errors = userland.doctor(spec)
        if not errors:
            print(f"[{arch}] {userland.compiler_version(spec)}")
    except userland.UserlandError as error:
        errors = [str(error)]
    # 通用 EXT4 工具（包括 mke2fs）已由 userland.doctor 检查。
    if board:
        return errors + check_disk_tools(board)
    qemu = QEMU[arch]
    if shutil.which(qemu):
        print(f"[{arch}] {output(qemu, '--version').splitlines()[0]}")
    else:
        errors.append(f"缺少 {qemu}，请安装对应架构的 QEMU system emulator")
    return errors


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--arch", choices=QEMU, help="目标架构，默认按板卡选择，无板卡时为 rv")
    parser.add_argument("--board", help="检查实体板整盘构建环境，例如 vf2 或 la2k。省略时检查 QEMU")
    parser.add_argument("--install", action="store_true", help="按清单安装 Rust，缺少 Linux 交叉编译器时调用 user 的 setup")
    parser.add_argument("--rust-only", action="store_true", help="只处理 Rust 工具链及两个裸机目标")
    args = parser.parse_args()
    try:
        board = board_named(args.board) if args.board is not None else None
    except ValueError as error:
        parser.error(str(error))
    if board and board.qemu:
        parser.error("检查 QEMU 请仅指定 --arch rv 或 --arch la")
    if board and args.arch and board.arch != args.arch:
        parser.error(f"--board {board.id} 需要 --arch {board.arch}")
    arch = board.arch if board else args.arch or "rv"
    spec = tomllib.loads((ROOT / "rust-toolchain.toml").read_text())["toolchain"]
    try:
        if args.install:
            subprocess.run(["rustup", "toolchain", "install", spec["channel"], "--no-self-update", "--no-update",
                            "--profile", spec["profile"], "--target", ",".join(spec["targets"]),
                            "--component", ",".join(spec["components"])], cwd=ROOT, check=True)
        errors = check_rust(spec)
        if not args.rust_only:
            errors.extend(check_guest(arch, args.install, board))
    except (OSError, subprocess.CalledProcessError) as error:
        print(f"[环境] {error}", file=sys.stderr)
        return 1
    for error in errors:
        print(f"[环境] {error}", file=sys.stderr)
    return int(bool(errors))


if __name__ == "__main__":
    sys.exit(main())
