#!/usr/bin/env python3
"""用临时 newc 和 ext4 镜像验证 PID 1、换根、比赛队列及关机。"""

from __future__ import annotations

import os
import shutil
import signal
import subprocess
import sys
import tempfile
from dataclasses import dataclass
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(ROOT / "scripts"))
sys.path.insert(0, str(ROOT.parent / "user" / "tools"))

import initramfs
import userland
from source.argparse_utils import ChineseArgumentParser
from testing.parse_qemu_test_log import strip_ansi
from testing.run_workloads import PANIC


def executable(path: Path, body: str) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text("#!/bin/sh\n" + body + "\n", encoding="utf-8")
    path.chmod(0o755)


def ext4(tree: Path) -> Path:
    image = tree.with_suffix(".img")
    with image.open("xb") as stream:
        stream.truncate(128 * 1024 * 1024)
    subprocess.run(["mke2fs", "-q", "-F", "-t", "ext4", "-b", "4096",
                    "-d", tree, image], check=True)
    return image


@dataclass(frozen=True)
class SmokeKernel:
    arch: str
    smp: int
    path: Path

    @classmethod
    def prepare(cls, args) -> SmokeKernel:
        if args.kernel:
            path = args.kernel.resolve()
        else:
            if not getattr(args, "no_build", False):
                subprocess.run(["make", "build", f"ARCH={args.arch}", "PROFILE=pre",
                                "MODE=auto", "SCRIPT=", "GUEST_SHELL=", f"SMP={args.smp}",
                                "SNAPSHOT=1", "WRITE_DISK=0", "GRAPHICS=0"], cwd=ROOT, check=True)
            suffix = "-gdb" if os.environ.get("GDB_BUILD") == "1" else ""
            path = ROOT / f"kernel-{args.arch}-pre{suffix}"
        if not path.is_file():
            raise RuntimeError(f"内核不存在 {path}")
        return cls(args.arch, args.smp, path)


def boot(settings: SmokeKernel, name: str, expected: list[str], timeout: int, *,
         disk: Path | None = None, archive: Path | None = None) -> None:
    command = [sys.executable, "-B", "scripts/run/qemu_run.py", "--arch", settings.arch,
               "--profile", "pre"]
    environment = dict(os.environ, WOS_QEMU_HOSTFWD="", WOS_QEMU_SNAPSHOT="1",
                       WOS_WRITE_DISK="0", WOS_QEMU_GDB="0", WOS_GRAPHICS="0",
                       WOS_QEMU_DISPLAY="none", WOS_SMP=str(settings.smp),
                       WOS_KERNEL=str(settings.path), WOS_SDCARD=str(disk or "none"),
                       WOS_INITRD=str(archive or ""))
    print(f"[smoke] {name}", flush=True)
    timed_out = False
    with subprocess.Popen(command, cwd=ROOT, env=environment,
                          stdin=subprocess.DEVNULL, stdout=subprocess.PIPE, stderr=subprocess.STDOUT,
                          start_new_session=True) as process:
        try:
            output, _ = process.communicate(timeout=timeout)
        except (subprocess.TimeoutExpired, KeyboardInterrupt) as error:
            # 启动脚本与 QEMU 位于同一个独立进程组。
            os.killpg(process.pid, signal.SIGKILL)
            output, _ = process.communicate()
            if isinstance(error, KeyboardInterrupt):
                raise
            timed_out = True

    serial = strip_ansi(output.decode(errors="replace")).replace("\r", "")
    if PANIC.search(serial) or "fatal kernel trap" in serial:
        raise RuntimeError(f"{name} 内核异常\n{serial}")
    if timed_out:
        raise RuntimeError(f"{name} 未在 {timeout} 秒内关机\n{serial}")
    if process.returncode:
        raise RuntimeError(f"{name} 启动失败，退出码 {process.returncode}\n{serial}")
    # 完整比较实际执行的脚本序列，检查漏跑、重复运行及失败后仍继续的情况。
    prefixes = ("[smoke]", "[init] program=", "[init] workload exit_code=")
    markers = [line for line in serial.splitlines() if line.startswith(prefixes)]
    if markers != expected:
        raise RuntimeError(f"{name} 预期输出 {expected!r}\n{serial}")
    print(f"[smoke] {name} 通过", flush=True)


def run(settings: SmokeKernel, arch: str, tmp: Path, timeout: int) -> None:
    architecture = userland.load_architecture(arch)
    package, _ = userland.build_package(userland.load_package("busybox"), architecture,
                                        userland.default_jobs(), userland.compiler_version(architecture))

    external = tmp / "external"
    executable(external / "init", 'echo "[smoke] external pid=$$"\nexec /sbin/poweroff -f')
    archive = tmp / "custom.cpio"
    archive.write_bytes(initramfs.pack(external, package))
    boot(settings, "外部无盘 initrd", ["[smoke] external pid=1"], timeout, archive=archive)

    root = tmp / "disk"
    for directory in ("bin", "proc", "sys", "dev"):
        (root / directory).mkdir(parents=True)
    shutil.copy2(package / "bin/busybox", root / "bin/busybox")
    (root / "bin/sh").symlink_to("busybox")
    executable(root / "sbin/init", """
echo "[smoke] disk pid=$$ cwd=$(pwd)"
/bin/busybox cat /proc/mounts
/bin/busybox grep -q '^/dev/vda / ext4 ' /proc/mounts && echo '[smoke] ext4'
/bin/busybox grep -q '^proc /proc proc ' /proc/mounts && [ -d /proc/1 ] && echo '[smoke] proc'
/bin/busybox grep -q '^sysfs /sys sysfs ' /proc/mounts && echo '[smoke] sysfs'
[ ! -e /newroot ] && [ ! -e /init ] && echo '[smoke] old root hidden'
exec /bin/busybox poweroff -f""")
    boot(settings, "内置 initramfs 换根", [
        "[smoke] disk pid=1 cwd=/", "[smoke] ext4", "[smoke] proc", "[smoke] sysfs",
        "[smoke] old root hidden",
    ], timeout, disk=ext4(root))

    custom = tmp / "custom"
    executable(custom / "etc/wateros/competition.sh", """
test -f /glibc/cagent_testcode.sh || exit 2
test -f /root/sentinel || exit 3
echo '[smoke] custom queue'""")
    executable(custom / "glibc/cagent_testcode.sh", "echo '[smoke] unexpected workload'")
    (custom / "root").mkdir()
    (custom / "root/sentinel").touch()
    boot(settings, "镜像自定义队列优先", [
        "[smoke] custom queue", "[init] workload exit_code=0",
    ], timeout, disk=ext4(custom))

    for name, queue, skipped in (
        ("初赛", [("glibc/alpha", 0), ("glibc/beta", 0), ("musl/alpha", 7)], "musl/beta"),
        ("决赛", [("glibc/cagent", 0), ("glibc/buildstorm", 0)], "glibc/extra"),
    ):
        tree = tmp / name
        expected = []
        for program, code in queue:
            path = f"{program}_testcode.sh"
            executable(tree / path, f'echo "[smoke] {program} cwd=$(pwd)"\nexit {code}')
            expected.extend([f"[init] program=/{path} start",
                             f"[smoke] {program} cwd=/{program.split('/')[0]}",
                             f"[init] program=/{path} exit_code={code}"])
        executable(tree / f"{skipped}_testcode.sh", "echo '[smoke] unexpected workload'")
        expected.append(f"[init] workload exit_code={queue[-1][1]}")
        boot(settings, name, expected, timeout, disk=ext4(tree))


def main() -> int:
    parser = ChineseArgumentParser(description=__doc__)
    parser.add_argument("--arch", required=True, choices=("rv", "la"), help="目标架构")
    parser.add_argument("--smp", type=int, choices=range(1, 9), default=2, help="Guest CPU 数量")
    parser.add_argument("--timeout", type=int, default=60, help="单次启动和关机限时，单位为秒")
    parser.add_argument("--kernel", type=Path, help="复用指定的 auto 内核 ELF，跳过构建")
    args = parser.parse_args()
    if args.timeout < 1:
        parser.error("--timeout 必须为正数")
    try:
        settings = SmokeKernel.prepare(args)
        with tempfile.TemporaryDirectory(prefix="wateros-initramfs-") as tmp:
            run(settings, args.arch, Path(tmp), args.timeout)
    except (OSError, RuntimeError, subprocess.CalledProcessError) as error:
        print(f"[smoke] {error}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
