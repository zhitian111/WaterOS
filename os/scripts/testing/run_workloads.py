#!/usr/bin/env python3
"""每次用独立的 QEMU 快照运行一个脚本，按阶段保留日志和宿主测得的耗时。"""

from __future__ import annotations

import os
import re
import select
import signal
import subprocess
import sys
import time
from dataclasses import dataclass
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(ROOT / "scripts"))
from source.argparse_utils import ChineseArgumentParser
from testing.parse_qemu_test_log import strip_ansi

PHASES = {
    "P1": ("basic",),
    "P2": ("busybox", "lua"),
    "P3": ("lmbench", "unixbench", "libcbench", "iozone"),
    "P4": ("iperf", "netperf"),
    "P5": ("libctest", "cyclictest"),
    "P6": ("ltp",),
}
PERF = {
    "p1_func": ("basic", "busybox", "lua", "iperf", "netperf", "libctest", "cyclictest"),
    "p2_bench": ("iozone", "libcbench", "lmbench", "unixbench"),
    "p3_ltp": ("ltp",),
}
PERF_LIMITS = {"iozone": 60, "libcbench": 90, "lmbench": 60, "unixbench": 90}
PANIC = re.compile(r"Kernel panic|Panicked at|RefCell already borrowed", re.I)


@dataclass
class Result:
    status: str
    elapsed: float
    output: str

    @property
    def ok(self) -> bool:
        return self.status == "exit_code=0"


def run_script(arch: str, profile: str, script: str, log: Path, *, image: Path | None = None,
               timeout: int = 0, idle: int = 0, poll: int = 1, echo: bool = False) -> Result:
    command = ["make", "run", f"ARCH={arch}", f"PROFILE={profile}", "MODE=run",
               f"SCRIPT={script}", "SNAPSHOT=1", "WRITE_DISK=0"]
    if image:
        command.append(f"SDCARD={image.resolve()}")
    print(f"[test] {' '.join(command)} log={log}", flush=True)
    log.parent.mkdir(parents=True, exist_ok=True)
    start_marker = f"[init] program={script} start".encode()
    data = bytearray()
    launch = last_output = time.monotonic()
    started = None
    failure = ""
    with log.open("ab") as stream, subprocess.Popen(
        command, cwd=ROOT, start_new_session=True, stdin=subprocess.DEVNULL,
        stdout=subprocess.PIPE, stderr=subprocess.STDOUT,
    ) as process:
        try:
            while True:
                if select.select([process.stdout], [], [], poll)[0]:
                    chunk = os.read(process.stdout.fileno(), 65536)
                    if not chunk:
                        break
                    stream.write(chunk)
                    stream.flush()
                    if echo:
                        sys.stdout.buffer.write(chunk)
                        sys.stdout.buffer.flush()
                    data.extend(chunk)
                    last_output = time.monotonic()
                    if started is None and start_marker in data:
                        started = last_output
                now = time.monotonic()
                if started is None and now - launch >= 600:
                    failure = "boot_timeout"
                elif started is not None and timeout and now - started >= timeout:
                    failure = "timeout"
                elif started is not None and idle and now - last_output >= idle:
                    failure = "idle"
                if failure:
                    break
        finally:
            # Stop only this invocation, never other QEMU instances or builds.
            if process.poll() is None:
                if failure or sys.exc_info()[0] is not None:
                    os.killpg(process.pid, signal.SIGTERM)
                try:
                    process.wait(timeout=5)
                except subprocess.TimeoutExpired:
                    os.killpg(process.pid, signal.SIGKILL)
                    failure = "shutdown_timeout"
    output = strip_ansi(data.decode(errors="replace")).replace("\r", "")
    end = re.search(rf"^\[init\] program={re.escape(script)} (exit_code=-?\d+)$", output, re.M)
    if PANIC.search(output):
        status = "panic"
    elif failure:
        status = failure
    elif process.returncode:
        status = f"make_failed={process.returncode}"
    elif not end or started is None:
        status = "incomplete"
    else:
        status = end.group(1)
    return Result(status, time.monotonic() - (started or launch), output)


def workloads(suite: str, arch: str):
    if suite == "iozone":
        yield "iozone", arch, "/glibc/iozone_testcode.sh", 0
    elif suite == "execve":
        for name in ("basic", "busybox", "lmbench"):
            yield "rv", "rv", f"/glibc/{name}_testcode.sh", 120 if name == "lmbench" else 0
        yield "la", "la", "/glibc/basic_testcode.sh", 0
    else:
        groups = PERF if suite == "perf" else PHASES
        for group, names in groups.items():
            for name in names:
                for libc in ("glibc", "musl"):
                    limit = 0
                    if suite == "perf":
                        if name == "libctest" and libc == "glibc":
                            continue  # The historical performance plan uses musl libctest only.
                        limit = PERF_LIMITS.get(name, 0)
                        if name == "ltp":
                            limit = 600 if libc == "glibc" else 60
                    yield group, arch, f"/{libc}/{name}_testcode.sh", limit


def main() -> int:
    parser = ChineseArgumentParser(description=__doc__)
    parser.add_argument("suite", choices=("phases", "perf", "iozone", "execve"))
    parser.add_argument("log", nargs="?", type=Path, help="iozone 日志路径")
    parser.add_argument("--arch", choices=("rv", "la"), default="rv", help="execve 固定运行双架构")
    parser.add_argument("--profile", choices=("pre", "final"), default="pre")
    parser.add_argument("--log-dir", type=Path, help="阶段日志目录")
    parser.add_argument("--sdcard", type=Path, help="根镜像路径，默认由 Makefile 选择")
    args = parser.parse_args()
    if args.log and args.suite != "iozone":
        parser.error("仅 iozone 接受单文件日志")
    if args.sdcard and args.suite == "execve":
        parser.error("双架构测试请分别设置 RV_PRE_IMAGE 和 LA_PRE_IMAGE")
    directories = {"phases": "wateros_phase_runs", "iozone": "",
                   "perf": "wateros_perf_phases" + ("_la" if args.arch == "la" else ""),
                   "execve": "execve-lazy-min-accept"}
    directory = args.log_dir or Path("/tmp") / directories[args.suite]
    directory.mkdir(parents=True, exist_ok=True)
    summary = directory / ("summary.txt" if args.suite == "execve" else "summary.log")
    results = []
    passed = True
    previous = None
    for group, arch, script, limit in workloads(args.suite, args.arch):
        log = directory / f"{group}.log"
        if args.suite == "iozone":
            log = args.log or directory / "wave1_blockcache_iozone.log"
        if group != previous:
            if previous and args.suite == "phases":
                summarize(directory / f"{previous}.log")
            log.parent.mkdir(parents=True, exist_ok=True)
            log.write_bytes(b"")
            previous = group
        result = run_script(arch, args.profile, script, log, image=args.sdcard,
                            timeout=limit, echo=args.suite == "iozone")
        if args.suite == "iozone" and result.ok and "iozone test complete" not in result.output:
            result.status = "missing_iozone_marker"
        if args.suite == "execve":
            if "basic_testcode" in script and "execve success" not in result.output:
                results.append(f"[test] {arch} WARN: execve success not seen")
            results.extend(re.findall(r"^.*fork.*/bin/sh.*$", result.output, re.M)[:3])
        passed &= result.ok
        line = f"[test] {group} {arch} {script} {result.status} host_elapsed={result.elapsed:.3f}s"
        print(line, flush=True)
        results.append(line)
        if args.suite != "iozone":
            summary.write_text("\n".join(results) + "\n")
    if args.suite == "phases":
        summarize(log)
    return int(not passed)


def summarize(log: Path) -> None:
    subprocess.run([sys.executable, Path(__file__).with_name("parse_qemu_test_log.py"), log],
                   check=True)


if __name__ == "__main__":
    sys.exit(main())
