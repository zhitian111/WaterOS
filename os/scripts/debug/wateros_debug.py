#!/usr/bin/env python3
"""WaterOS QEMU/GDB 启动、停滞监测与现场报告统一入口。"""
from __future__ import annotations

import argparse
import hashlib
import json
import os
import re
import shutil
import socket
import struct
import subprocess
import sys
import threading
import time
from dataclasses import dataclass
from datetime import datetime, timezone
from functools import lru_cache
from pathlib import Path
from typing import Any

DEBUG_DIR = Path(__file__).resolve().parent
SCRIPT_DIR = DEBUG_DIR.parent
OS_ROOT = SCRIPT_DIR.parent
RUN_DIR = SCRIPT_DIR / "run"
GDB_EXTENSION = SCRIPT_DIR / "gdb" / "wateros.py"
if str(DEBUG_DIR) not in sys.path:
    sys.path.insert(0, str(DEBUG_DIR))
if str(SCRIPT_DIR) not in sys.path:
    sys.path.insert(0, str(SCRIPT_DIR))
from source.argparse_utils import ChineseArgumentParser  # noqa: E402
if str(SCRIPT_DIR) not in sys.path:
    sys.path.insert(0, str(SCRIPT_DIR))
if str(RUN_DIR) not in sys.path:
    sys.path.insert(0, str(RUN_DIR))

from source.logging_utils import error as log_error  # noqa: E402
from source.logging_utils import info as log_info  # noqa: E402
from source.logging_utils import warning as log_warning  # noqa: E402

from debug_abi import (  # noqa: E402
    HEADER_SIZE,
    DebugAbiError,
    decode_state,
    lock_wait_edges,
    parse_layout,
    render_cpus,
)
from gdb_remote_snapshot import (  # noqa: E402
    GdbRemote,
    RemoteError,
    find_register,
    read_memory,
    read_register,
    read_register_description,
    read_threads,
)
from qemu_run import QemuConfigError, build_qemu_launch  # noqa: E402


PROFILES = {
    f"{arch}-{profile}": (arch, profile, f"kernel-{arch}-{profile}-gdb")
    for arch in ("rv", "la") for profile in ("pre", "final")
}
ARCH_TO_QEMU = {"rv": "qemu-system-riscv64", "la": "qemu-system-loongarch64"}
ARCH_TO_BINUTILS = {
    "rv": ["riscv64-unknown-elf-nm", "riscv64-elf-nm", "nm"],
    "la": ["loongarch64-linux-gnu-nm", "nm"],
}
ARCH_TO_ADDR2LINE = {
    "rv": ["riscv64-unknown-elf-addr2line", "riscv64-elf-addr2line", "addr2line"],
    "la": ["loongarch64-linux-gnu-addr2line", "addr2line"],
}
DEBUG_FAULT_REASON_BASE = 0xF0170000
ACTIVE_SESSION = OS_ROOT / "debug-reports" / "active" / "session.json"
SESSION_VERSION = 1


class DebugToolError(RuntimeError):
    pass


@dataclass(frozen=True)
class DebugConnection:
    """已校验的调试连接参数。"""

    arch: str
    elf: Path
    host: str
    port: int
    serial_log: Path | None = None


def process_alive(pid: int) -> bool:
    if pid <= 0:
        return False
    try:
        os.kill(pid, 0)
    except ProcessLookupError:
        return False
    except PermissionError:
        return True
    return True


def write_active_session(
    *,
    pid: int,
    arch: str,
    profile: str,
    elf: Path,
    host: str,
    port: int,
    serial_log: Path,
    start_paused: bool,
) -> None:
    ACTIVE_SESSION.parent.mkdir(parents=True, exist_ok=True)
    payload = {
        "version": SESSION_VERSION,
        "pid": pid,
        "arch": arch,
        "profile": profile,
        "elf": str(elf.resolve()),
        "build_id": local_build_id(elf, arch),
        "host": host,
        "port": port,
        "serial_log": str(serial_log.resolve()),
        "start_paused": start_paused,
        "started_at": datetime.now(timezone.utc).isoformat(),
    }
    temporary = ACTIVE_SESSION.with_suffix(".tmp")
    temporary.write_text(json.dumps(payload, indent=2) + "\n")
    temporary.replace(ACTIVE_SESSION)


def clear_active_session(pid: int) -> None:
    try:
        payload = json.loads(ACTIVE_SESSION.read_text())
    except (FileNotFoundError, json.JSONDecodeError, OSError):
        return
    if payload.get("pid") == pid:
        ACTIVE_SESSION.unlink(missing_ok=True)


def load_active_session() -> dict[str, Any]:
    try:
        payload = json.loads(ACTIVE_SESSION.read_text())
    except FileNotFoundError as exc:
        raise DebugToolError(
            "没有活动的调试会话，请先运行 `make debug` 或 `make debug-server`"
        ) from exc
    except (json.JSONDecodeError, OSError) as exc:
        raise DebugToolError(f"活动调试会话无效：{exc}") from exc
    if payload.get("version") != SESSION_VERSION:
        raise DebugToolError(
            f"不支持活动会话版本：{payload.get('version')!r}"
        )
    pid = payload.get("pid")
    if not isinstance(pid, int) or not process_alive(pid):
        raise DebugToolError(
            "活动调试会话已经失效，请重新运行 `make debug` 或 `make debug-server`"
        )
    return payload


def resolve_connection(args: argparse.Namespace) -> DebugConnection:
    """优先使用显式参数，否则从活动会话恢复连接信息。"""

    explicit = args.arch is not None or args.elf is not None
    if explicit:
        if args.arch is None or args.elf is None:
            raise DebugToolError("--arch and --elf must be supplied together")
        connection = DebugConnection(
            args.arch,
            args.elf.resolve(),
            args.host or "127.0.0.1",
            args.port or 1234,
            getattr(args, "serial_log", None),
        )
    else:
        session = load_active_session()
        connection = DebugConnection(
            session["arch"],
            Path(session["elf"]),
            args.host or session["host"],
            args.port or int(session["port"]),
            getattr(args, "serial_log", None) or Path(session["serial_log"]),
        )
        observed = local_build_id(connection.elf, connection.arch)
        if observed != session.get("build_id"):
            raise DebugToolError(
                "活动会话的 ELF 已发生变化："
                f"session={session.get('build_id')!r} elf={observed!r}"
            )
    if not connection.elf.is_file():
        raise DebugToolError(f"ELF 文件不存在：{connection.elf}")
    return connection


def ensure_port_available(host: str, port: int) -> None:
    try:
        with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as probe:
            probe.bind((host, port))
    except OSError as exc:
        raise DebugToolError(f"GDB 端口已被占用：{host}:{port}") from exc
    else:
        return


def verify_build_id(expected: str, observed: str | None) -> None:
    """仅在运行中的 Guest 与本地 ELF 一致时允许符号化。"""
    if observed != expected:
        raise DebugToolError(
            f"ELF/guest build ID mismatch: elf={expected!r} guest={observed!r}"
        )


def first_tool(candidates: list[str]) -> str | None:
    return next((tool for name in candidates if (tool := shutil.which(name))), None)


@lru_cache(maxsize=8)
def _nm_symbols(
    elf_name: str, arch: str, elf_size: int, elf_mtime_ns: int
) -> dict[str, tuple[int, int]]:
    del elf_size, elf_mtime_ns  # 这些值仅用于缓存键，ELF 重建后用于使缓存失效
    tool = first_tool(ARCH_TO_BINUTILS[arch])
    if tool is None:
        raise DebugToolError(f"没有适用于架构 {arch} 的 nm 工具")
    try:
        output = subprocess.check_output(
            [tool, "-S", "--defined-only", elf_name], text=True, stderr=subprocess.PIPE
        )
    except subprocess.CalledProcessError as exc:
        raise DebugToolError(exc.stderr.strip() or f"{tool} 执行失败") from exc
    symbols: dict[str, tuple[int, int]] = {}
    for line in output.splitlines():
        fields = line.split(None, 3)
        if len(fields) == 4:
            symbols[fields[3]] = (int(fields[0], 16), int(fields[1], 16))
        elif len(fields) == 3:
            # 手写汇编符号即使使用 `nm -S` 也经常没有大小列，只有地址、类型和名称
            symbols[fields[2]] = (int(fields[0], 16), 0)
    return symbols


def nm_symbol(elf: Path, arch: str, name: str) -> tuple[int, int]:
    stat = elf.stat()
    symbols = _nm_symbols(str(elf.resolve()), arch, stat.st_size, stat.st_mtime_ns)
    if name in symbols:
        return symbols[name]
    raise DebugToolError(f"{elf} has no symbol {name}")


def read_elf_virtual(elf: Path, virtual_address: int, size: int) -> bytes:
    """Read bytes for a virtual address from an ELF64 PT_LOAD segment."""
    data = elf.read_bytes()
    if data[:4] != b"\x7fELF" or data[4] != 2:
        raise DebugToolError(f"not an ELF64 file: {elf}")
    endian = "<" if data[5] == 1 else ">"
    phoff = struct.unpack_from(endian + "Q", data, 32)[0]
    phentsize = struct.unpack_from(endian + "H", data, 54)[0]
    phnum = struct.unpack_from(endian + "H", data, 56)[0]
    for index in range(phnum):
        offset = phoff + index * phentsize
        p_type, _flags = struct.unpack_from(endian + "II", data, offset)
        if p_type != 1:
            continue
        file_offset, vaddr, _paddr, file_size, _mem_size = struct.unpack_from(
            endian + "QQQQQ", data, offset + 8
        )
        if vaddr <= virtual_address and virtual_address + size <= vaddr + file_size:
            start = file_offset + virtual_address - vaddr
            return data[start : start + size]
    raise DebugToolError(f"ELF address 0x{virtual_address:x} is not file-backed")


def local_build_id(elf: Path, arch: str) -> str:
    address, size = nm_symbol(elf, arch, "WATEROS_DEBUG_BUILD_ID")
    raw = read_elf_virtual(elf, address, min(size, 64))
    return raw.split(b"\0", 1)[0].decode("ascii", "replace")


def has_forced_frame_pointers(elf: Path, arch: str) -> bool:
    address, size = nm_symbol(elf, arch, "WATEROS_DEBUG_FRAME_POINTERS")
    return size == 1 and read_elf_virtual(elf, address, 1) == b"\x01"


def missing_cfi_symbols(elf: Path, arch: str) -> list[str]:
    """返回所有未被 FDE 覆盖的架构边界符号。"""
    output = subprocess.check_output(
        ["readelf", "--debug-dump=frames", str(elf)], text=True, stderr=subprocess.PIPE
    )
    ranges = [
        (int(start, 16), int(end, 16))
        for start, end in re.findall(r"pc=([0-9a-fA-F]+)\.\.([0-9a-fA-F]+)", output)
    ]
    required = ("__alltraps", "__switch", "__arch_task_entry", "__arch_user_task_entry")
    missing = []
    for name in required:
        address, _size = nm_symbol(elf, arch, name)
        if not any(start <= address < end for start, end in ranges):
            missing.append(name)
    return missing


@lru_cache(maxsize=4096)
def symbolize_address(elf_name: str, arch: str, address: int) -> str:
    elf = Path(elf_name)
    stat = elf.stat()
    symbols = _nm_symbols(str(elf.resolve()), arch, stat.st_size, stat.st_mtime_ns)
    containing = [
        (start, size, name)
        for name, (start, size) in symbols.items()
        if start <= address < start + max(size, 1)
    ]
    symbol_text = "?"
    if containing:
        start, _size, name = max(containing, key=lambda item: item[0])
        symbol_text = f"{name}+0x{address - start:x}"
    tool = first_tool(ARCH_TO_ADDR2LINE[arch])
    if tool is None:
        return symbol_text
    result = subprocess.run(
        [tool, "-f", "-C", "-e", str(elf), f"0x{address:x}"],
        text=True,
        capture_output=True,
    )
    lines = result.stdout.strip().splitlines()
    location = lines[1] if len(lines) >= 2 else "??:0"
    return f"{symbol_text} at {location}"


@dataclass
class RemoteSample:
    stop_reason: str
    registers: list[dict[str, Any]]
    debug: dict[str, Any] | None
    build_id: str | None

    def signature(self) -> tuple[Any, ...]:
        cpu_signature = tuple(
            (item["thread"], item.get("pc"), item.get("sp")) for item in self.registers
        )
        if self.debug is None or "cpus" not in self.debug:
            return cpu_signature
        event_sequences = {
            item["cpu"]: item["next_sequence"]
            for item in self.debug.get("event_meta", [])
        }
        progress = tuple(
            (
                cpu["current_task"],
                cpu["timer_ticks"],
                cpu["context_switches"],
                cpu["syscalls"],
                cpu["traps"],
                cpu["ipi_sent"],
                cpu["ipi_received"],
                cpu["last_syscall_nr"],
                cpu["last_syscall_pc"],
                cpu["last_trap_pc"],
                event_sequences.get(cpu["cpu"], 0),
                tuple(cpu["runnable"]),
                cpu["waiting_lock"]["kind"],
                cpu["waiting_lock"]["object"],
            )
            for cpu in self.debug["cpus"]
            if cpu["online"]
        )
        return cpu_signature, progress


_REGISTER_DESCRIPTION_CACHE: dict[str, list[Any]] = {}


def remote_read_bytes(remote: GdbRemote, address: int, size: int) -> bytes | None:
    chunks = []
    offset = 0
    while offset < size:
        # QEMU 声明 PacketSize=0x1000；内存响应使用十六进制编码，因此二进制请求
        # 应控制在该大小约一半以内，并为协议框架保留空间
        chunk_size = min(1900, size - offset)
        chunk = read_memory(remote, address + offset, chunk_size)
        if chunk is None or len(chunk) != chunk_size:
            return None
        chunks.append(chunk)
        offset += chunk_size
    return b"".join(chunks)


def collect_remote_sample(
    arch: str,
    elf: Path,
    host: str,
    port: int,
    timeout: float,
    *,
    leave_stopped: bool = False,
    full_events: bool = False,
) -> RemoteSample:
    remote: GdbRemote | None = None
    detached = False
    try:
        remote = GdbRemote(host, port, timeout)
        stop = remote.command("?")
        description = _REGISTER_DESCRIPTION_CACHE.get(arch)
        if description is None:
            description = read_register_description(remote)
            _REGISTER_DESCRIPTION_CACHE[arch] = description
        pc_reg = find_register(description, "pc", "era")
        sp_reg = find_register(description, "sp", "x2", "r3")
        ra_reg = find_register(description, "ra", "x1", "r1")
        fp_reg = find_register(description, "fp", "s0", "x8", "r22")
        if pc_reg is None:
            raise RemoteError("target description has no PC register")
        register_rows = []
        for cpu_index, thread in enumerate(read_threads(remote)):
            if remote.command(f"Hg{thread}") != "OK":
                raise RemoteError(f"无法选择 QEMU 线程 {thread}")
            register_rows.append(
                {
                    "cpu": cpu_index,
                    "thread": thread,
                    "pc": read_register(remote, pc_reg),
                    "sp": read_register(remote, sp_reg) if sp_reg else None,
                    "ra": read_register(remote, ra_reg) if ra_reg else None,
                    "fp": read_register(remote, fp_reg) if fp_reg else None,
                }
            )

        debug_snapshot = None
        remote_build_id = None
        try:
            physical = remote.command("Qqemu.PhyMemMode:1")
            if physical != "OK":
                raise DebugToolError(f"QEMU 不支持物理内存模式：{physical!r}")
            state_address, _ = nm_symbol(elf, arch, "WATEROS_DEBUG_STATE")
            header = remote_read_bytes(remote, state_address, HEADER_SIZE)
            if header is None:
                raise DebugAbiError("无法读取调试区头部")
            layout = parse_layout(header)
            expected_arch = 1 if arch == "rv" else 2
            if layout.arch != expected_arch:
                raise DebugToolError(
                    f"调试 ABI 架构不一致：requested={arch} header={layout.arch}"
                )
            # watch 模式只需要紧凑的 CPU 双缓冲区。通过停等式远程协议读取全部
            # 32×256 条事件会使每次采样暂停 Guest 数十秒。
            raw = bytearray(layout.total_size)
            raw[:HEADER_SIZE] = header
            # QEMU 为每个 vCPU 暴露一个 Remote 线程。两种机器的 CPU ID 都连续，
            # 因此 `-smp 1/2/4/8` 的 Guest 无需读取当前容量为 32 的未使用槽位；
            # 解码器仍会接收到以零补齐的完整 ABI 镜像。
            observed_cpus = min(layout.max_cpus, max(1, len(register_rows)))
            cpu_bytes = observed_cpus * layout.cpu_slots_size
            cpu_raw = remote_read_bytes(remote, state_address + HEADER_SIZE, cpu_bytes)
            if cpu_raw is None:
                raise DebugAbiError("无法读取 CPU 调试状态")
            raw[HEADER_SIZE : HEADER_SIZE + cpu_bytes] = cpu_raw
            events_base = HEADER_SIZE + layout.max_cpus * layout.cpu_slots_size
            # 轻量采样也读取每 CPU 的 16-byte 环头，使 event sequence 能参与
            # 进展判定，而不必为每次 watch 传输完整的 256 项事件环。
            for cpu in range(observed_cpus):
                offset = events_base + cpu * layout.cpu_events_size
                event_header = remote_read_bytes(remote, state_address + offset, 16)
                if event_header is None:
                    raise DebugAbiError(f"无法读取 CPU {cpu} 的调试事件头部")
                raw[offset : offset + 16] = event_header
            debug_snapshot = decode_state(raw, event_limit=0)
            debug_snapshot["observed_vcpus"] = observed_cpus
            if full_events:
                for cpu_state in debug_snapshot["cpus"]:
                    if not cpu_state["online"]:
                        continue
                    cpu = cpu_state["cpu"]
                    offset = events_base + cpu * layout.cpu_events_size
                    event_raw = remote_read_bytes(
                        remote, state_address + offset, layout.cpu_events_size
                    )
                    if event_raw is None:
                        raise DebugAbiError(f"无法读取 CPU {cpu} 的调试事件")
                    raw[offset : offset + layout.cpu_events_size] = event_raw
                debug_snapshot = decode_state(raw, event_limit=layout.event_capacity)
                debug_snapshot["observed_vcpus"] = observed_cpus
            build_address, _ = nm_symbol(elf, arch, "WATEROS_DEBUG_BUILD_ID")
            build_raw = remote_read_bytes(remote, build_address, layout.build_id_size)
            if build_raw:
                remote_build_id = build_raw.split(b"\0", 1)[0].decode("ascii", "replace")
            expected = local_build_id(elf, arch)
            verify_build_id(expected, remote_build_id)
            verify_build_id(remote_build_id, layout.build_id)
            debug_snapshot["build_id"] = remote_build_id
        except DebugAbiError as exc:
            raise DebugToolError(
                f"无法解析运行中 Guest 的 WATEROS_DEBUG_STATE：{exc}"
            ) from exc
        finally:
            try:
                remote.command("Qqemu.PhyMemMode:0")
            except Exception:
                pass

        if not leave_stopped:
            response = remote.command("D")
            detached = response == "OK"
        return RemoteSample(stop, register_rows, debug_snapshot, remote_build_id)
    finally:
        if remote is not None:
            if not leave_stopped and not detached:
                try:
                    remote.command("D")
                except Exception:
                    pass
            remote.close()


def gdb_command() -> str:
    tool = shutil.which("gdb-multiarch")
    if tool is None:
        raise DebugToolError(
            "缺少 gdb-multiarch，可使用 sudo apt install gdb-multiarch 安装"
        )
    return tool


def run_full_gdb(
    elf: Path, host: str, port: int, output: Path, *, leave_stopped: bool
) -> None:
    final_command = "disconnect" if leave_stopped else "detach"
    commands = [
        "set pagination off",
        "set confirm off",
        "set print pretty on",
        "set print frame-arguments all",
        f"file {elf.resolve()}",
        f"target remote {host}:{port}",
        f"source {GDB_EXTENSION.resolve()}",
        "wos-snapshot 128",
        "info threads",
        "thread apply all info all-registers",
        "thread apply all bt full",
        "thread apply all x/12i $pc-16",
        "thread apply all x/32gx $sp",
        final_command,
    ]
    argv = [gdb_command(), "--batch", "--nx"]
    for command in commands:
        argv.extend(["-ex", command])
    result = subprocess.run(argv, cwd=OS_ROOT, text=True, capture_output=True)
    output.write_text(result.stdout + "\n--- GDB STDERR ---\n" + result.stderr)
    if result.returncode != 0:
        raise DebugToolError(f"GDB 快照采集失败，请检查 {output}")


def sha256(path: Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as stream:
        for chunk in iter(lambda: stream.read(1024 * 1024), b""):
            digest.update(chunk)
    return digest.hexdigest()


def report_directory(arch: str, build_id: str | None) -> Path:
    timestamp = datetime.now().strftime("%Y%m%d-%H%M%S")
    safe_build = (build_id or "unknown").replace("/", "_")
    path = OS_ROOT / "debug-reports" / f"{timestamp}-{arch}-{safe_build}"
    path.mkdir(parents=True, exist_ok=False)
    return path


def write_report(
    arch: str,
    elf: Path,
    sample: RemoteSample,
    reason: str,
    host: str,
    port: int,
    *,
    serial_log: Path | None = None,
    leave_stopped: bool = True,
) -> Path:
    report = report_directory(arch, sample.build_id)
    snapshot = {
        "stop_reason": sample.stop_reason,
        "registers": sample.registers,
        "debug": sample.debug,
    }
    (report / "snapshot.json").write_text(json.dumps(snapshot, indent=2))
    events = sample.debug.get("events", []) if sample.debug and "cpus" in sample.debug else []
    (report / "events.json").write_text(json.dumps(events, indent=2))
    metadata = {
        "timestamp_utc": datetime.now(timezone.utc).isoformat(),
        "arch": arch,
        "reason": reason,
        "host": host,
        "port": port,
        "elf": str(elf.resolve()),
        "elf_sha256": sha256(elf),
        "build_id": sample.build_id,
        "git_commit": subprocess.check_output(
            ["git", "rev-parse", "HEAD"], cwd=OS_ROOT, text=True
        ).strip(),
        "git_dirty": bool(
            subprocess.check_output(["git", "status", "--porcelain"], cwd=OS_ROOT)
        ),
        "gdb": subprocess.check_output([gdb_command(), "--version"], text=True)
        .splitlines()[0],
    }
    (report / "metadata.json").write_text(json.dumps(metadata, indent=2))
    register_note = (
        "RISC-V trap 寄存器：sepc=返回 PC，scause=trap 原因，"
        "stval=故障地址，sstatus=特权级与中断状态。"
        if arch == "rv"
        else "LoongArch trap 寄存器：era=返回 PC，estat=trap 与中断状态，"
        "badv=故障地址，crmd/prmd=特权级与中断状态。"
    )
    summary_lines = [
        f"WaterOS 停滞诊断：{reason}",
        f"ELF: {elf}",
        register_note,
    ]
    if sample.debug and "cpus" in sample.debug:
        summary_lines.extend(["", render_cpus(sample.debug)])
        edges = lock_wait_edges(sample.debug)
        if edges:
            summary_lines.extend(["", "锁等待关系：", json.dumps(edges, indent=2)])
    for row in sample.registers:
        location = (
            symbolize_address(str(elf.resolve()), arch, row["pc"])
            if row["pc"] is not None
            else "<unavailable>"
        )
        summary_lines.append(
            f"cpu-thread={row['thread']} pc={_hex(row['pc'])} sp={_hex(row['sp'])} "
            f"ra={_hex(row['ra'])} fp={_hex(row['fp'])} {location}"
        )
    (report / "summary.txt").write_text("\n".join(summary_lines) + "\n")
    (report / "reproduce.txt").write_text(
        f"./scripts/debug/wateros_debug.py gdb --arch {arch} --elf {elf} "
        f"--host {host} --port {port}\n"
    )
    if serial_log and serial_log.exists():
        shutil.copyfile(serial_log, report / "serial.log")
        lines = serial_log.read_text(errors="replace").splitlines()[-300:]
        (report / "serial-tail.txt").write_text("\n".join(lines) + "\n")
    else:
        (report / "serial.log").write_text("")
        (report / "serial-tail.txt").write_text("")
    run_full_gdb(elf, host, port, report / "gdb.txt", leave_stopped=leave_stopped)
    return report


def _hex(value: int | None) -> str:
    return "-" if value is None else f"0x{value:016x}"


def is_quiescent(sample: RemoteSample) -> bool:
    if not sample.debug or "cpus" not in sample.debug:
        return False
    online = [cpu for cpu in sample.debug["cpus"] if cpu["online"]]
    return bool(online) and all(cpu["idle"] and not any(cpu["runnable"]) for cpu in online)


def stagnation_reasons(previous: RemoteSample, current: RemoteSample) -> set[str]:
    """Return per-CPU reasons that made no meaningful progress this interval.

    A global signature is insufficient on SMP: seven healthy/idle CPUs may keep
    ticking while one CPU is deadlocked.  Conversely, a CPU doing user computation
    is healthy when its PC or timer/trap progress changes.  Separate reason keys let
    ``watch`` require the *same* condition for the full confirmation window.
    """
    if (
        not previous.debug
        or "cpus" not in previous.debug
        or not current.debug
        or "cpus" not in current.debug
    ):
        return {"remote:fixed"} if previous.signature() == current.signature() else set()

    old_cpus = {cpu["cpu"]: cpu for cpu in previous.debug["cpus"]}
    old_registers = {
        row.get("cpu", index): row for index, row in enumerate(previous.registers)
    }
    new_registers = {
        row.get("cpu", index): row for index, row in enumerate(current.registers)
    }
    old_event_meta = {
        item["cpu"]: item for item in previous.debug.get("event_meta", [])
    }
    new_event_meta = {
        item["cpu"]: item for item in current.debug.get("event_meta", [])
    }
    reasons: set[str] = set()
    for cpu in current.debug["cpus"]:
        cpu_id = cpu["cpu"]
        old = old_cpus.get(cpu_id)
        if old is None or not cpu["online"]:
            continue
        waiting = cpu["waiting_lock"]
        relevant = (
            not cpu["idle"]
            or any(cpu["runnable"])
            or cpu["need_resched"]
            or bool(waiting["kind"])
        )
        if not relevant:
            continue
        prefix = f"cpu{cpu_id}"
        if cpu["timer_ticks"] == old["timer_ticks"]:
            reasons.add(f"{prefix}:timer")
        if waiting["kind"] and waiting == old["waiting_lock"]:
            reasons.add(f"{prefix}:lock")
        if (
            any(cpu["runnable"])
            and cpu["need_resched"]
            and cpu["current_task"] == old["current_task"]
            and cpu["context_switches"] == old["context_switches"]
        ):
            reasons.add(f"{prefix}:scheduler")

        old_reg = old_registers.get(cpu_id, {})
        new_reg = new_registers.get(cpu_id, {})
        old_seq = old_event_meta.get(cpu_id, {}).get("next_sequence")
        new_seq = new_event_meta.get(cpu_id, {}).get("next_sequence")
        semantic_fields = (
            "timer_ticks",
            "context_switches",
            "syscalls",
            "traps",
            "ipi_sent",
            "ipi_received",
        )
        if (
            old_reg.get("pc") == new_reg.get("pc")
            and old_reg.get("sp") == new_reg.get("sp")
            and all(cpu[field] == old[field] for field in semantic_fields)
            and old_seq == new_seq
        ):
            reasons.add(f"{prefix}:fixed")
    return reasons


def classify_stall(sample: RemoteSample, baseline: RemoteSample | None = None) -> str:
    if sample.debug and "cpus" in sample.debug:
        edges = lock_wait_edges(sample.debug)
        edge_map = {edge["waiter_cpu"]: edge["owner_cpu"] for edge in edges}
        for start in edge_map:
            seen = set()
            cpu = start
            while cpu is not None and cpu in edge_map:
                if cpu in seen:
                    return "lock-deadlock"
                seen.add(cpu)
                cpu = edge_map[cpu]
        if any(cpu["waiting_lock"]["kind"] for cpu in sample.debug["cpus"]):
            return "lock-wait-stall"
        fault_modes = {
            cpu["last_schedule_reason"] & 0xFFFF
            for cpu in sample.debug["cpus"]
            if cpu["last_schedule_reason"] & 0xFFFF0000 == DEBUG_FAULT_REASON_BASE
        }
        if 1 in fault_modes:
            return "fixed-pc-loop"
        if 2 in fault_modes:
            return "lock-deadlock"
        if 3 in fault_modes:
            return "interrupt-or-timer-stall"
        if 4 in fault_modes:
            return "scheduler-starvation"
        if any(any(cpu["runnable"]) and cpu["need_resched"] for cpu in sample.debug["cpus"]):
            return "scheduler-starvation"
        if baseline and baseline.debug and "cpus" in baseline.debug:
            old_by_cpu = {cpu["cpu"]: cpu for cpu in baseline.debug["cpus"]}
            if any(
                cpu["online"]
                and cpu["timer_ticks"] == old_by_cpu[cpu["cpu"]]["timer_ticks"]
                for cpu in sample.debug["cpus"]
            ):
                return "interrupt-or-timer-stall"
        recent_names = {event["name"] for event in sample.debug.get("events", [])[-16:]}
        if "tlb-shootdown" in recent_names:
            return "tlb-shootdown-wait"
        if "ipi-send" in recent_names and "ipi-receive" not in recent_names:
            return "ipi-delivery-wait"
    if baseline and [row.get("pc") for row in baseline.registers] == [
        row.get("pc") for row in sample.registers
    ]:
        return "fixed-pc-loop"
    if len({row.get("pc") for row in sample.registers}) <= 2:
        return "fixed-pc-loop"
    return "unknown-stall"


def render_watch_cpus(snapshot: dict[str, Any]) -> str:
    """watch 精简面板：竖线分隔的 CPU 状态表（省略 syscall/trap/ipi/drop/wait）。"""
    visible = snapshot["cpus"][: snapshot.get("observed_vcpus", len(snapshot["cpus"]))]
    header = ["CPU", "ON", "MODE", "TASK", "RUNNABLE", "TICKS", "SWITCH"]
    align = [">", "<", "<", ">", "<", ">", ">"]
    rows: list[list[str]] = []
    for cpu in visible:
        mode = "OFF"
        if cpu["online"]:
            mode = "IDLE" if cpu["idle"] else ("USER" if cpu["user"] else "KERN")
        task = "-" if cpu["current_task"] is None else str(cpu["current_task"])
        runnable = "/".join(str(value) for value in cpu["runnable"])
        rows.append([
            str(cpu["cpu"]),
            "Y" if cpu["online"] else "N",
            mode,
            task,
            runnable,
            str(cpu["timer_ticks"]),
            str(cpu["context_switches"]),
        ])
    widths: list[int] = []
    for index in range(len(header)):
        width = len(header[index])
        for row in rows:
            width = max(width, len(row[index]))
        widths.append(width)

    def render_row(row: list[str]) -> str:
        cells = [
            f"{cell:{align[index]}{widths[index]}}" for index, cell in enumerate(row)
        ]
        return "| " + " | ".join(cells) + " |"

    separator = "+" + "+".join("-" * (width + 2) for width in widths) + "+"
    lines = [separator, render_row(header), separator]
    lines.extend(render_row(row) for row in rows)
    lines.append(separator)
    return "\n".join(lines)


def render_watch_frame(
    sample: RemoteSample,
    stagnant: int,
    confirm: int,
    reason: str,
) -> str:
    """生成 dashboard 风格的采样帧：边框标题 + CPU 状态表 + PC 摘要。"""
    build_id = sample.build_id or "?"
    title = (
        f"+--- WaterOS Watch build={build_id} "
        f"stable={stagnant}/{confirm} reason={reason} ---+"
    )
    pcs = ", ".join(_hex(row["pc"]) for row in sample.registers)
    lines = [title]
    if sample.debug and "cpus" in sample.debug:
        lines.extend(render_watch_cpus(sample.debug).splitlines())
    else:
        lines.append("(debug ABI unavailable; register summary only)")
    lines.append(f" pc=[{pcs}] ")
    width = max(len(line) for line in lines)
    lines.append("+" + "-" * (width - 2) + "+")
    return "\n".join(lines)


def watch(
    arch: str,
    elf: Path,
    host: str,
    port: int,
    interval: float,
    confirm: int,
    timeout: float,
    *,
    serial_log: Path | None = None,
    process: subprocess.Popen | None = None,
) -> int:
    previous_sample: RemoteSample | None = None
    reason_streaks: dict[str, int] = {}
    reason_baselines: dict[str, RemoteSample] = {}
    startup_deadline = time.monotonic() + 30
    while process is None or process.poll() is None:
        try:
            sample = collect_remote_sample(arch, elf, host, port, timeout)
        except (OSError, RemoteError) as exc:
            if time.monotonic() < startup_deadline:
                time.sleep(min(interval, 0.5))
                continue
            raise DebugToolError(f"无法从 QEMU GDB stub 采样：{exc}") from exc
        reasons = (
            stagnation_reasons(previous_sample, sample)
            if previous_sample is not None and not is_quiescent(sample)
            else set()
        )
        next_streaks: dict[str, int] = {}
        for reason_key in reasons:
            if reason_key in reason_streaks:
                next_streaks[reason_key] = reason_streaks[reason_key] + 1
            else:
                next_streaks[reason_key] = 1
                reason_baselines[reason_key] = previous_sample or sample
        reason_streaks = next_streaks
        for reason_key in list(reason_baselines):
            if reason_key not in reason_streaks:
                del reason_baselines[reason_key]
        previous_sample = sample
        leading_reason, stagnant = max(
            reason_streaks.items(), key=lambda item: item[1], default=("none", 0)
        )
        print(
            render_watch_frame(sample, stagnant, confirm, leading_reason),
            flush=True,
        )
        if stagnant >= confirm:
            baseline = reason_baselines.get(leading_reason)
            reason = classify_stall(sample, baseline)
            log_warning(f"确认内核停滞 reason={reason} action=采集完整_GDB_报告", component="DEBUG")
            sample = collect_remote_sample(
                arch, elf, host, port, timeout, full_events=True
            )
            # 轻量采样会分离并恢复 Guest；随后由 GDB 执行权威的全停式采集，且采集后
            # 保持 Guest 停止。
            report = write_report(
                arch,
                elf,
                sample,
                reason,
                host,
                port,
                serial_log=serial_log,
                leave_stopped=True,
            )
            log_info(f"调试报告已生成 path={report}", component="DEBUG")
            serial_tail = report / "serial-tail.txt"
            if serial_tail.is_file():
                lines = serial_tail.read_text(errors="replace").splitlines()
                log_info("输出串口日志末尾 lines=40", component="DEBUG")
                print("\n".join(lines[-40:]))
            log_info(
                f"guest 已暂停 action=连接_GDB command={gdb_command()} "
                f"target={host}:{port} elf={elf}",
                component="DEBUG",
            )
            return 2
        time.sleep(interval)
    return process.returncode or 0


def doctor(arch: str | None, elf: Path | None) -> int:
    arches = [arch] if arch else ["rv", "la"]
    missing = []
    required = ["gdb-multiarch", "readelf", "python3"]
    required.extend(ARCH_TO_QEMU[item] for item in arches)
    for tool in required:
        path = shutil.which(tool)
        print(f"[{'OK' if path else 'MISSING'}] {tool}: {path or '-'}")
        if not path:
            missing.append(tool)
    for item in arches:
        tool = first_tool(ARCH_TO_BINUTILS[item])
        print(f"[{'OK' if tool else 'MISSING'}] {item} nm: {tool or '-'}")
        if not tool:
            missing.append(f"{item}-nm")
        addr2line = first_tool(ARCH_TO_ADDR2LINE[item])
        print(f"[{'OK' if addr2line else 'MISSING'}] {item} addr2line: {addr2line or '-'}")
        if not addr2line:
            missing.append(f"{item}-addr2line")
    if elf is not None:
        if not elf.is_file():
            print(f"[MISSING] ELF: {elf}")
            missing.append("elf")
        else:
            inferred = arch or ("la" if "la" in elf.name else "rv")
            try:
                build = local_build_id(elf, inferred)
                sections = subprocess.check_output(["readelf", "-S", str(elf)], text=True)
                has_debug = ".debug_info" in sections
                has_frame = ".debug_frame" in sections or ".eh_frame" in sections
                has_symbols = ".symtab" in sections
                has_frame_pointers = has_forced_frame_pointers(elf, inferred)
                missing_cfi = missing_cfi_symbols(elf, inferred) if has_frame else []
                print(f"[OK] build ID: {build}")
                print(f"[{'OK' if has_debug else 'MISSING'}] DWARF .debug_info")
                print(f"[{'OK' if has_frame else 'MISSING'}] frame information")
                print(f"[{'OK' if has_symbols else 'MISSING'}] ELF symbol table")
                print(
                    f"[{'OK' if not missing_cfi else 'MISSING'}] trap/switch/task CFI"
                    + (f": {', '.join(missing_cfi)}" if missing_cfi else "")
                )
                print(
                    f"[{'OK' if has_frame_pointers else 'MISSING'}] forced frame pointers"
                )
                if (
                    not has_debug
                    or not has_frame
                    or not has_symbols
                    or bool(missing_cfi)
                    or not has_frame_pointers
                ):
                    missing.append("elf-debug-info")
            except DebugToolError as exc:
                print(f"[INVALID] ELF: {exc}")
                missing.append("elf-debug-abi")
    if missing:
        print(
            "\nInstall host tools on Ubuntu with:\n"
            "  sudo apt install gdb-multiarch binutils-riscv64-unknown-elf "
            "binutils-loongarch64-linux-gnu qemu-system-misc"
        )
        return 2
    log_info("调试环境检查通过", component="DEBUG")
    return 0


def tee_output(process: subprocess.Popen, destination: Path) -> None:
    assert process.stdout is not None
    with destination.open("wb") as stream:
        while True:
            chunk = process.stdout.read1(4096)
            if not chunk:
                break
            stream.write(chunk)
            stream.flush()
            sys.stdout.buffer.write(chunk)
            sys.stdout.buffer.flush()


def build_debug_elf(
    profile_name: str, faults: bool, build_timeout: float = 600.0, kernel: Path | None = None
) -> tuple[str, str, Path]:
    arch, profile, elf_name = PROFILES[profile_name]
    if kernel is not None:
        if faults:
            raise DebugToolError("预构建内核的故障注入由编译配置决定")
        elf = kernel.resolve()
        if not elf.is_file() or doctor(arch, elf) != 0:
            raise DebugToolError(f"调试 ELF 校验失败：{elf}")
        return arch, profile, elf
    if doctor(arch, None) != 0:
        raise DebugToolError("host debug dependencies are incomplete")
    command = [
        "make",
        "--no-print-directory",
        "build",
        f"ARCH={arch}",
        f"PROFILE={profile}",
        "GDB_BUILD=1",
        f"GDB_FAULTS={1 if faults else 0}",
    ]
    mode = os.environ.get("WATEROS_MODE", "auto")
    if mode in {"auto", "shell", "run"}:
        command.append(f"MODE={mode}")
    script = os.environ.get("WATEROS_OPERATOR_SCRIPT", "").strip()
    if script:
        command.append(f"SCRIPT={script}")
    shell = os.environ.get("WATEROS_OPERATOR_SHELL", "").strip()
    if shell:
        command.append(f"GUEST_SHELL={shell}")
    extra_features = os.environ.get("WOS_EXTRA_FEATURES", "").strip()
    if extra_features:
        command.append(f"EXTRA_FEATURES={extra_features}")
    subprocess.run(
        command,
        cwd=OS_ROOT,
        check=True,
        timeout=build_timeout,
    )
    elf = OS_ROOT / elf_name
    if not elf.is_file():
        raise DebugToolError(f"未生成调试 ELF：{elf}")
    if doctor(arch, elf) != 0:
        raise DebugToolError(f"调试 ELF 校验失败：{elf}")
    return arch, profile, elf


def debug_environment(
    args: argparse.Namespace, elf: Path, *, start_paused: bool
) -> dict[str, str]:
    environment = os.environ.copy()
    snapshot = environment.get(
        "WOS_QEMU_SNAPSHOT", "0" if args.write_disk else "1"
    )
    environment.update(
        {
            "WOS_KERNEL": str(elf),
            "WOS_SMP": str(args.smp),
            "WOS_QEMU_GDB": "1",
            "WOS_QEMU_GDB_WAIT": "1" if start_paused else "0",
            "WOS_QEMU_GDB_PORT": str(args.port),
            "WOS_QEMU_SNAPSHOT": snapshot,
            "WOS_WRITE_DISK": "1" if args.write_disk else "0",
        }
    )
    return environment


def serial_log_path(profile_name: str) -> Path:
    directory = ACTIVE_SESSION.parent
    directory.mkdir(parents=True, exist_ok=True)
    timestamp = datetime.now().strftime("%Y%m%d-%H%M%S")
    return directory / f"{profile_name}-{timestamp}.log"


def write_exit_report(
    arch: str,
    elf: Path,
    reason: str,
    *,
    serial_log: Path | None = None,
    returncode: int | None = None,
) -> Path:
    """QEMU 已退出时生成的分析报告：完整 serial 日志 + ELF 静态分析。

    此时 GDB stub 已不可达，因此不做运行时快照，而是对 ELF 做一次静态
    分析（debug 信息、CFI、frame pointer 等），并把完整串口日志归档。
    """
    timestamp = datetime.now().strftime("%Y%m%d-%H%M%S")
    report = OS_ROOT / "debug-reports" / f"{timestamp}-{arch}-exit"
    report.mkdir(parents=True, exist_ok=False)
    if serial_log and serial_log.exists():
        shutil.copyfile(serial_log, report / "serial.log")
        lines = serial_log.read_text(errors="replace").splitlines()[-300:]
        (report / "serial-tail.txt").write_text("\n".join(lines) + "\n")
    else:
        (report / "serial.log").write_text("")
        (report / "serial-tail.txt").write_text("")

    static: dict[str, Any] = {}
    if not elf.is_file():
        static["unavailable"] = "ELF 文件不存在"
    else:
        try:
            static["build_id"] = local_build_id(elf, arch)
        except (DebugToolError, OSError, subprocess.CalledProcessError) as exc:
            static["build_id"] = f"<unavailable: {exc}>"
        try:
            sections = subprocess.check_output(
                ["readelf", "-S", str(elf)], text=True
            )
            static["has_debug_info"] = ".debug_info" in sections
            static["has_frame_info"] = (
                ".debug_frame" in sections or ".eh_frame" in sections
            )
            static["has_symbol_table"] = ".symtab" in sections
            static["forced_frame_pointers"] = has_forced_frame_pointers(elf, arch)
            static["missing_cfi"] = missing_cfi_symbols(elf, arch)
        except (DebugToolError, OSError, subprocess.CalledProcessError) as exc:
            static["analysis_error"] = str(exc)

    metadata = {
        "timestamp_utc": datetime.now(timezone.utc).isoformat(),
        "arch": arch,
        "reason": reason,
        "elf": str(elf.resolve()),
        "elf_sha256": sha256(elf) if elf.is_file() else None,
        "git_commit": subprocess.check_output(
            ["git", "rev-parse", "HEAD"], cwd=OS_ROOT, text=True
        ).strip(),
        "git_dirty": bool(
            subprocess.check_output(["git", "status", "--porcelain"], cwd=OS_ROOT)
        ),
        "returncode": returncode,
        "static": static,
    }
    (report / "metadata.json").write_text(json.dumps(metadata, indent=2))
    summary = [
        f"WaterOS 调试退出报告：{reason}",
        f"ELF: {elf}",
        f"Build ID：{static.get('build_id')}",
        f"DWARF .debug_info: {static.get('has_debug_info')}",
        f"帧信息：{static.get('has_frame_info')}",
        f"符号表：{static.get('has_symbol_table')}",
        f"强制帧指针：{static.get('forced_frame_pointers')}",
    ]
    missing_cfi = static.get("missing_cfi")
    if missing_cfi:
        summary.append(f"缺少 CFI：{', '.join(missing_cfi)}")
    summary.append(
        "说明：QEMU 已退出，无法连接 GDB stub，故未抓取运行时快照；"
        "完整串口日志见 serial.log / serial-tail.txt。"
    )
    (report / "summary.txt").write_text("\n".join(summary) + "\n")
    return report


def collect_live_report(
    arch: str,
    elf: Path,
    args: argparse.Namespace,
    serial_log: Path,
    process: subprocess.Popen | None,
) -> Path | None:
    """QEMU 仍在运行时抓取完整 GDB 分析报告；失败时降级为静态退出报告。"""
    if process is not None and process.poll() is not None:
        return write_exit_report(
            arch,
            elf,
            "manual-interrupt",
            serial_log=serial_log,
            returncode=process.returncode,
        )
    try:
        sample = collect_remote_sample(
            arch,
            elf,
            args.host,
            args.port,
            args.timeout,
            full_events=True,
            leave_stopped=True,
        )
        return write_report(
            arch,
            elf,
            sample,
            "manual-interrupt",
            args.host,
            args.port,
            serial_log=serial_log,
            leave_stopped=True,
        )
    except (OSError, RemoteError, DebugToolError, subprocess.CalledProcessError) as exc:
        log_warning(
            f"实时快照失败 reason={exc} fallback=静态退出报告",
            component="DEBUG",
        )
        return write_exit_report(
            arch, elf, "manual-interrupt", serial_log=serial_log
        )


def command_run(args: argparse.Namespace) -> int:
    arch, profile, elf = build_debug_elf(
        args.profile, args.faults, args.build_timeout, args.kernel
    )
    ensure_port_available(args.host, args.port)
    environment = debug_environment(args, elf, start_paused=False)
    launch = build_qemu_launch(arch, profile, environment)
    serial_log = serial_log_path(args.profile)
    process: subprocess.Popen | None = None
    output_thread: threading.Thread | None = None
    keep_running = False
    try:
        process = subprocess.Popen(
            launch.argv,
            cwd=OS_ROOT,
            env=environment,
            stdin=subprocess.DEVNULL,
            stdout=subprocess.PIPE,
            stderr=subprocess.STDOUT,
            start_new_session=True,
        )
        write_active_session(
            pid=process.pid,
            arch=arch,
            profile=profile,
            elf=elf,
            host=args.host,
            port=args.port,
            serial_log=serial_log,
            start_paused=False,
        )
        log_info(f"QEMU 已启动 pid={process.pid} serial_log={serial_log}", component="DEBUG")
        output_thread = threading.Thread(
            target=tee_output, args=(process, serial_log), daemon=True
        )
        output_thread.start()
        result = watch(
            arch,
            elf,
            args.host,
            args.port,
            args.interval,
            args.confirm,
            args.timeout,
            serial_log=serial_log,
            process=process,
        )
        keep_running = result == 2 and process.poll() is None
        if result != 2:
            report = write_exit_report(
                arch,
                elf,
                "guest-exit",
                serial_log=serial_log,
                returncode=result,
            )
            log_info(f"退出报告已生成 path={report}", component="DEBUG")
        return result
    except KeyboardInterrupt:
        report = collect_live_report(arch, elf, args, serial_log, process)
        if report is not None:
            log_info(f"分析报告已生成 path={report}", component="DEBUG")
        return 130
    finally:
        if output_thread is not None:
            output_thread.join(timeout=1)
        launch.cleanup()
        if process is not None:
            if not keep_running and process.poll() is None:
                process.terminate()
                process.wait(timeout=5)
            if process.poll() is not None:
                clear_active_session(process.pid)


def command_server(args: argparse.Namespace) -> int:
    arch, profile, elf = build_debug_elf(
        args.profile, args.faults, args.build_timeout, args.kernel
    )
    ensure_port_available(args.host, args.port)
    environment = debug_environment(args, elf, start_paused=args.start_paused)
    launch = build_qemu_launch(arch, profile, environment)
    serial_log = serial_log_path(args.profile)
    process: subprocess.Popen | None = None
    output_thread: threading.Thread | None = None
    try:
        process = subprocess.Popen(
            launch.argv,
            cwd=OS_ROOT,
            env=environment,
            stdout=subprocess.PIPE,
            stderr=subprocess.STDOUT,
        )
        write_active_session(
            pid=process.pid,
            arch=arch,
            profile=profile,
            elf=elf,
            host=args.host,
            port=args.port,
            serial_log=serial_log,
            start_paused=args.start_paused,
        )
        output_thread = threading.Thread(
            target=tee_output, args=(process, serial_log), daemon=True
        )
        output_thread.start()
        state = "paused" if args.start_paused else "running"
        log_info(
            f"GDB server 已启动 pid={process.pid} state={state} next=make_gdb",
            component="DEBUG",
        )
        return process.wait()
    except KeyboardInterrupt:
        if process is not None and process.poll() is None:
            process.terminate()
            process.wait(timeout=5)
        return 130
    finally:
        if output_thread is not None:
            output_thread.join(timeout=1)
        launch.cleanup()
        if process is not None and process.poll() is not None:
            clear_active_session(process.pid)


def add_connection_arguments(parser: argparse.ArgumentParser) -> None:
    parser.add_argument("--arch", choices=["rv", "la"], help="Guest 架构；可从活动调试会话推断")
    parser.add_argument("--elf", type=Path, help="内核 ELF 路径；可从活动调试会话推断")
    parser.add_argument("--host", help="GDB server 地址；默认读取会话或使用 127.0.0.1")
    parser.add_argument("--port", type=int, help="GDB server 端口；默认读取活动会话")
    parser.add_argument("--timeout", type=float, default=5.0, help="单次 GDB 操作超时秒数，默认为 5")


def build_parser() -> argparse.ArgumentParser:
    parser = ChineseArgumentParser(description=__doc__)
    subparsers = parser.add_subparsers(dest="command", required=True)

    doctor_parser = subparsers.add_parser("doctor", help="检查宿主工具和可选的 ELF 文件")
    doctor_parser.add_argument("--arch", choices=["rv", "la"], help="只检查指定架构的工具")
    doctor_parser.add_argument("--elf", type=Path, help="额外检查指定内核 ELF 的诊断 ABI")

    run_parser = subparsers.add_parser("run", help="构建、启动并监测调试内核")
    run_parser.add_argument("--kernel", type=Path, help="复用完整的 GDB ELF，不再构建")
    run_parser.add_argument("profile", choices=sorted(PROFILES), help="调试配置，例如 rv-pre 或 la-final")
    run_parser.add_argument("--smp", type=int, default=8, choices=range(1, 9), help="Guest CPU 数量，默认为 8")
    run_parser.add_argument("--host", default="127.0.0.1", help="GDB server 地址，默认为 127.0.0.1")
    run_parser.add_argument("--port", type=int, default=1234, help="GDB server 端口，默认为 1234")
    run_parser.add_argument("--interval", type=float, default=1.0, help="状态采样间隔秒数，默认为 1")
    run_parser.add_argument("--confirm", type=int, default=10, help="确认停滞所需的连续样本数，默认为 10")
    run_parser.add_argument("--timeout", type=float, default=5.0, help="单次 GDB 操作超时秒数，默认为 5")
    run_parser.add_argument("--build-timeout", type=float, default=600.0, help="内核构建超时秒数，默认为 600")
    run_parser.add_argument("--write-disk", action="store_true", help="允许测试写入磁盘镜像")
    run_parser.add_argument(
        "--faults",
        action="store_true",
        help="启用仅供测试的确定性故障注入",
    )

    server_parser = subparsers.add_parser(
        "server", help="构建并启动供双终端调试使用的 GDB server"
    )
    server_parser.add_argument("--kernel", type=Path, help="复用完整的 GDB ELF，不再构建")
    server_parser.add_argument("profile", choices=sorted(PROFILES), help="调试配置，例如 rv-pre 或 la-final")
    server_parser.add_argument("--smp", type=int, default=8, choices=range(1, 9), help="Guest CPU 数量，默认为 8")
    server_parser.add_argument("--host", default="127.0.0.1", help="GDB server 地址，默认为 127.0.0.1")
    server_parser.add_argument("--port", type=int, default=1234, help="GDB server 端口，默认为 1234")
    server_parser.add_argument("--write-disk", action="store_true", help="允许测试写入磁盘镜像")
    server_parser.add_argument("--faults", action="store_true", help="启用仅供测试的确定性故障注入")
    server_parser.add_argument("--build-timeout", type=float, default=600.0, help="内核构建超时秒数，默认为 600")
    server_parser.add_argument(
        "--start-paused",
        action=argparse.BooleanOptionalAction,
        default=True,
        help="向 QEMU 传入 -S，默认启用",
    )

    snapshot_parser = subparsers.add_parser("snapshot", help="采集一份完整调试报告")
    add_connection_arguments(snapshot_parser)
    snapshot_parser.add_argument("--leave-stopped", action="store_true", help="采集完成后保持 Guest 暂停")
    snapshot_parser.add_argument("--serial-log", type=Path, help="关联的串口日志路径")

    watch_parser = subparsers.add_parser("watch", help="检测停滞并采集报告")
    add_connection_arguments(watch_parser)
    watch_parser.add_argument("--interval", type=float, default=1.0, help="状态采样间隔秒数，默认为 1")
    watch_parser.add_argument("--confirm", type=int, default=10, help="确认停滞所需的连续样本数，默认为 10")
    watch_parser.add_argument("--serial-log", type=Path, help="关联的串口日志路径")

    gdb_parser = subparsers.add_parser("gdb", help="打开包含 WaterOS 命令的交互式 GDB")
    add_connection_arguments(gdb_parser)
    return parser


def main() -> int:
    args = build_parser().parse_args()
    try:
        if args.command == "doctor":
            return doctor(args.arch, args.elf)
        if args.command == "run":
            return command_run(args)
        if args.command == "server":
            return command_server(args)
        connection = resolve_connection(args)
        # snapshot/watch 最终都必须执行完整的全线程 GDB 抓取；在改变 Guest
        # 状态前先失败，避免缺少依赖时留下一个半成品报告目录。
        gdb_command()
        if args.command == "snapshot":
            sample = collect_remote_sample(
                connection.arch,
                connection.elf,
                connection.host,
                connection.port,
                args.timeout,
                full_events=True,
            )
            report = write_report(
                connection.arch,
                connection.elf,
                sample,
                "manual-snapshot",
                connection.host,
                connection.port,
                serial_log=connection.serial_log,
                leave_stopped=args.leave_stopped,
            )
            print((report / "summary.txt").read_text(), end="")
            log_info(f"调试报告已生成 path={report}", component="DEBUG")
            return 0
        if args.command == "watch":
            return watch(
                connection.arch,
                connection.elf,
                connection.host,
                connection.port,
                args.interval,
                args.confirm,
                args.timeout,
                serial_log=connection.serial_log,
            )
        if args.command == "gdb":
            os.execv(
                gdb_command(),
                [
                    gdb_command(),
                    "--nx",
                    str(connection.elf),
                    "-ex",
                    f"source {GDB_EXTENSION.resolve()}",
                    "-ex",
                    f"target remote {connection.host}:{connection.port}",
                    "-ex",
                    "wos-cpus",
                ],
            )
    except (
        DebugToolError,
        DebugAbiError,
        QemuConfigError,
        RemoteError,
        OSError,
        subprocess.CalledProcessError,
        subprocess.TimeoutExpired,
    ) as exc:
        log_error(str(exc), component="DEBUG")
        return 2
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
