#!/usr/bin/env python3
"""交叉编译用户态回归程序，在临时 ext4 快照中逐项验证内核接口。"""

from __future__ import annotations

import secrets
import shutil
import socket
import subprocess
import sys
import tempfile
import threading
from collections.abc import Iterator
from concurrent.futures import ThreadPoolExecutor
from contextlib import ExitStack, contextmanager
from pathlib import Path

from initramfs_smoke import ROOT, ChineseArgumentParser, boot, executable, ext4, userland

SOURCES = Path(__file__).resolve().with_name("kernel_design")


@contextmanager
def udp_echo() -> Iterator[str]:
    """只在宿主回环地址监听，向本次 guest 提供动态端口和独立的校验串。"""
    token = secrets.token_hex(16)
    expected = token.encode("ascii")
    stop = threading.Event()
    with socket.socket(socket.AF_INET, socket.SOCK_DGRAM) as server:
        server.bind(("127.0.0.1", 0))
        server.settimeout(0.2)
        port = server.getsockname()[1]

        def serve() -> bool:
            echoed = False
            while not stop.is_set():
                try:
                    data, peer = server.recvfrom(len(expected) + 1)
                except socket.timeout:
                    continue
                if data != expected:
                    continue
                if server.sendto(data, peer) != len(expected):
                    raise RuntimeError("宿主 UDP 回显长度错误")
                echoed = True
            return echoed

        with ThreadPoolExecutor(max_workers=1) as worker:
            response = worker.submit(serve)
            try:
                yield f"{port} {token}"
            finally:
                stop.set()
            if not response.result():
                raise RuntimeError("宿主未收到来自 guest 的 UDP 校验串")


def prepare_compat(arch: str, compiler: str, flags: tuple[str, ...], tree: Path) -> str:
    """使用工具链提供的原版动态链接器，额外构造一个解释器缺失的反例。"""
    bundle = "musl" if arch == "rv" else "glibc"
    libs = tree / bundle / "lib"
    libs.mkdir(parents=True)
    libraries = ("libc.so",) if arch == "rv" else ("ld-linux-loongarch-lp64d.so.1", "libc.so.6")
    for library in libraries:
        source = subprocess.check_output([compiler, *flags, f"-print-file-name={library}"],
                                         text=True).strip()
        if not Path(source).is_file():
            raise RuntimeError(f"{compiler} 缺少动态运行库 {library}")
        shutil.copy2(source, libs / library)
    (tree / "musl").mkdir(exist_ok=True)
    (tree / "musl/sort.src").write_bytes(b"fixture")
    for name, content in (("plain", "exit 81"),
                          ("script", '#!/busybox sh\n[ "$1" = kept ] && [ "$0" = /glibc/script ]')):
        script = tree / "glibc" / name
        script.write_text(content + "\n", encoding="utf-8")
        script.chmod(0o755)
    build = [compiler, *flags, "-O2", SOURCES / "compat.c"]
    subprocess.run([*build, "-o", tree / bundle / "dynamic"], check=True)
    subprocess.run([*build, "-Wl,--dynamic-linker=/lib/not-installed.so",
                    "-o", tree / "glibc/missing-loader"], check=True)
    # 缩短加载器路径的工具会保留原 p_filesz。额外验证只含 NUL 的尾部填充。
    padded = tree / bundle / "padded"
    loader = f"/{bundle}/lib/{libraries[0]}"
    marker = f"{loader}.pad"
    subprocess.run([*build, f"-Wl,--dynamic-linker={marker}", "-o", padded], check=True)
    image = padded.read_bytes()
    if image.count(marker.encode()) != 1:
        raise RuntimeError("无法定位测试程序中的 PT_INTERP")
    padded.write_bytes(image.replace(marker.encode(), loader.encode() + bytes(4)))
    return "\n".join(f"LD_LIBRARY_PATH=/{bundle}/lib /{bundle}/{name} dynamic || exit $?"
                     for name in ("dynamic", "padded"))


def run(arch: str, cases: list[str], tree: Path, settings: list[str], timeout: int) -> None:
    architecture = userland.load_architecture(arch)
    compiler = architecture.cross_compile + "gcc"
    directory = tree / "glibc"
    directory.mkdir(parents=True)
    program = "/glibc/design_testcode.sh"
    expected = [f"[init] program={program} start"]
    commands = []
    with ExitStack() as resources:
        for case in cases:
            subprocess.run([compiler, *architecture.cflags, "-O2", "-Wall", "-Wextra",
                            "-static", "-pthread", SOURCES / f"{case}.c", "-o", directory / case],
                           check=True)
            if case == "compat":
                commands.append(prepare_compat(arch, compiler, architecture.cflags, tree))
            command = f"/glibc/{case}"
            if case == "net":
                command += " " + resources.enter_context(udp_echo())
            commands.extend([f"{command} || exit $?", f"echo '[smoke] {case} passed'"])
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
