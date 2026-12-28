"""内核的唯一开发构建配方。旧 Make 目标只把已有变量映射到这里。"""
import os
from pathlib import Path
import shlex
import shutil
import subprocess
import tempfile
import time

from .platforms import OS, boards, read

HEAPS = ("tlsf", "linked-list")
MODES = ("auto", "shell", "run")


def extra_features():
    reserved = {"default", "heap-tlsf", "heap-linked-list", "operator-run",
                "operator-shell", "gdb-debug", "gdb-fault-injection"}
    reserved.update(b.feature for b in boards().values())
    return sorted(read(OS / "Cargo.toml")["features"].keys() - reserved)


def user_flags(board):
    flags = shlex.split(os.getenv("WATEROS_USER_CFLAGS", ""))
    flags.extend(f for f in board.user_cflags if f not in flags)
    return shlex.join(flags)


def cargo(board, action, kernel, boot, destination=None):
    """生成 argv 和环境增量。用 Cargo 输出的 ELF，避免从别的 profile 复制旧产物。"""
    declared = read(OS / "Cargo.toml")["features"]
    heap, profile = kernel["heap"], kernel["profile"]
    mode, script, shell = boot["mode"], boot["script"], boot["shell"]
    if heap not in HEAPS or profile not in ("release", "gdb"):
        raise ValueError("内核堆要求 tlsf 或 linked-list，编译配置要求 release 或 gdb")
    if mode not in MODES or (mode == "run") != bool(script):
        raise ValueError("仅 boot.mode=run 需要并接受 --script /客体路径")
    if any(v and not v.startswith("/") for v in (script, shell)):
        raise ValueError("客体脚本和 Shell 必须使用绝对路径")
    if board.feature not in declared:
        raise ValueError(f"Cargo.toml 未定义平台 {board.feature}")
    features = [board.feature]
    heaps = {f"heap-{h}" for h in HEAPS}.intersection(declared[board.feature])
    if not heaps:
        features.append("heap-" + heap)
    elif heaps != {"heap-" + heap}:
        raise ValueError(f"{board.id} 的 Cargo 平台已固定堆为 {sorted(heaps)}")
    extra = kernel["features"]
    invalid = set(extra) - set(extra_features())
    if invalid:
        raise ValueError(f"未知或由专用选项管理的内核特性 {', '.join(sorted(invalid))}")
    if "user-graphics" in extra and {"gui", "display-demo"}.intersection(extra):
        raise ValueError("user-graphics 与 gui、display-demo 互斥")
    features.extend(dict.fromkeys(extra))
    if mode != "auto":
        features.append("operator-" + mode)
    env = {"WATEROS_OPERATOR_SCRIPT": script, "WATEROS_OPERATOR_SHELL": shell,
           "WATEROS_USER_CFLAGS": user_flags(board)}
    flags = list(board.rustflags)
    if profile == "gdb":
        features.append("gdb-debug")
        flags += ["-C", "force-frame-pointers=yes"]
        env["WATEROS_DEBUG_FRAME_POINTERS"] = "1"
        if kernel["faults"]:
            features.append("gdb-fault-injection")
    elif kernel["faults"]:
        raise ValueError("故障注入要求 --profile gdb")
    if flags:
        if "CARGO_ENCODED_RUSTFLAGS" in os.environ:
            raise ValueError("CARGO_ENCODED_RUSTFLAGS 会覆盖平台专用 RUSTFLAGS，请先取消该变量")
        env["RUSTFLAGS"] = " ".join((os.environ.get("RUSTFLAGS", ""), *flags)).strip()
    argv = ["cargo", action, "--locked", "--target", board.target, "--no-default-features",
            "--features", ",".join(features), "--profile", profile]
    if board.build_std:
        argv += ["-Z", "build-std=" + ",".join(board.build_std)]
    if destination is not None:
        argv += ["-Z", "unstable-options", "--artifact-dir", str(destination)]
    return argv, env


def build_env(env):
    # 计划保持确定性，实际启动调试构建时才生成会话标识。
    if "WATEROS_DEBUG_FRAME_POINTERS" in env:
        return dict(env, WATEROS_DEBUG_BUILD_ID=os.getenv("GDB_BUILD_ID") or f"wos-{time.time_ns()}")
    return env


def legacy(board, action, output, extra):
    """从 Make 显式导出的参数恢复内核配置，不读取开发者的本地 TOML。"""
    get = os.environ.get
    gdb = get("GDB_BUILD") == "1"
    flags = (get("EXTRA_FEATURES", "") + "," + extra).replace(",", " ").split()
    k = dict(profile="gdb" if gdb else "release", faults=gdb and get("GDB_FAULTS") == "1",
             heap=get("HEAP_ALLOCATOR_FEATURE", "heap-tlsf").removeprefix("heap-"), features=flags)
    boot = dict(mode=get("MODE", "auto"), script=get("SCRIPT", ""), shell=get("GUEST_SHELL", ""))
    with tempfile.TemporaryDirectory(prefix="wos-", dir=OS) as tmp:
        argv, env = cargo(board, action, k, boot, tmp if action == "build" else None)
        subprocess.run(argv, cwd=OS, env={**os.environ, **build_env(env)}, check=True)
        if output:
            shutil.move(Path(tmp) / "wateros", OS / output)


if __name__ == "__main__":
    import argparse
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("board", choices=boards())
    parser.add_argument("action", choices=("check", "build", "user-flags"))
    parser.add_argument("--output")
    parser.add_argument("--extra", default="")
    args = parser.parse_args()
    try:
        board = boards()[args.board]
        if args.action == "user-flags":
            print(user_flags(board))
        else:
            legacy(board, args.action, args.output, args.extra)
    except (OSError, ValueError, subprocess.CalledProcessError) as exc:
        parser.exit(1, f"[内核] {exc}\n")
