#!/usr/bin/env python3
"""交叉编译用户态回归程序，在临时 ext4 快照中逐项验证内核接口。"""

from __future__ import annotations

import subprocess
import sys
import tempfile
from pathlib import Path

from initramfs_smoke import ROOT, ChineseArgumentParser, boot, executable, ext4, userland

SOURCES = Path(__file__).resolve().with_name("kernel_design")


def run(arch: str, cases: list[str], tree: Path, settings: list[str], timeout: int) -> None:
    architecture = userland.load_architecture(arch)
    compiler = architecture.cross_compile + "gcc"
    directory = tree / "glibc"
    directory.mkdir(parents=True)
    program = "/glibc/design_testcode.sh"
    expected = [f"[init] program={program} start"]
    commands = []
    for case in cases:
        subprocess.run([compiler, *architecture.cflags, "-O2", "-Wall", "-Wextra",
                        "-static", "-pthread", SOURCES / f"{case}.c", "-o", directory / case],
                       check=True)
        commands.extend([f"/glibc/{case} || exit $?", f"echo '[smoke] {case} passed'"])
        expected.append(f"[smoke] {case} passed")
    executable(tree / program.lstrip("/"), "\n".join(commands))
    expected.extend([f"[init] program={program} exit_code=0", "[init] workload exit_code=0"])
    boot(settings, f"{arch} {' '.join(cases)}", expected, timeout, disk=ext4(tree))


def main() -> int:
    cases = sorted(source.stem for source in SOURCES.glob("*.c"))
    parser = ChineseArgumentParser(description=__doc__)
    parser.add_argument("--arch", choices=("rv", "la"), required=True, help="目标架构")
    parser.add_argument("--case", choices=cases, action="append", help="只运行指定用例，可重复")
    parser.add_argument("--smp", type=int, choices=range(1, 9), default=2, help="Guest CPU 数量")
    parser.add_argument("--timeout", type=int, default=60, help="单次启动至关机的限时秒数")
    parser.add_argument("--no-build", action="store_true", help="使用已构建的 auto 内核")
    args = parser.parse_args()
    if args.timeout < 1:
        parser.error("--timeout 必须为正数")
    settings = [f"ARCH={args.arch}", "PROFILE=pre", "MODE=auto", f"SMP={args.smp}",
                "SNAPSHOT=1", "WRITE_DISK=0", "GRAPHICS=0", "SCRIPT=", "GUEST_SHELL="]
    try:
        if not args.no_build:
            subprocess.run(["make", "build", *settings], cwd=ROOT, check=True)
        with tempfile.TemporaryDirectory(prefix="wateros-design-") as tmp:
            run(args.arch, args.case or cases, Path(tmp) / "disk", settings, args.timeout)
    except (OSError, RuntimeError, subprocess.CalledProcessError) as error:
        print(f"[smoke] {error}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
