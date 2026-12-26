#!/usr/bin/env python3
"""Pack the early userspace tree and static BusyBox into an uncompressed newc archive."""

from __future__ import annotations

import argparse
import os
import stat
import subprocess
from pathlib import Path

if __package__:
    from . import userland
else:
    import userland


DIRECTORIES = (
    "bin", "dev", "etc", "lib", "lib/wateros", "newroot", "proc", "root", "run",
    "sbin", "sys", "tmp", "usr", "usr/bin", "usr/sbin",
)
APPLETS = {
    "bin": ("ash", "cat", "chmod", "cp", "date", "echo", "grep", "kill", "ln", "ls",
            "mkdir", "mount", "mv", "ps", "pwd", "rm", "sh", "sleep", "stty",
            "sync", "umount", "uname"),
    "sbin": ("init", "poweroff", "reboot", "switch_root"),
    "usr/bin": ("[", "env", "head", "printf", "readlink", "setsid", "sort", "test", "timeout"),
    "usr/sbin": ("chroot",),
}


def append_entry(archive: bytearray, ino: int, name: str, mode: int, data: bytes) -> None:
    """Write the 110-byte newc header and separately align name and payload."""
    path = name.encode("utf-8") + b"\0"
    nlink = 2 if stat.S_ISDIR(mode) else 1
    # A single synthetic device, root ownership and fixed timestamps keep host
    # metadata out of the kernel image. newc has no payload checksum.
    fields = (ino, mode, 0, 0, nlink, 0, len(data), 0, 0, 0, 0, len(path), 0)
    archive.extend(b"070701")
    archive.extend("".join(f"{field:08x}" for field in fields).encode("ascii"))
    archive.extend(path)
    archive.extend(bytes(-len(archive) % 4))
    archive.extend(data)
    archive.extend(bytes(-len(archive) % 4))


def pack(root: Path, package: Path) -> bytearray:
    """Use the BusyBox package directly, independent of the selected EXT4 profile."""
    entries = {name: (stat.S_IFDIR | 0o755, b"") for name in DIRECTORIES}
    entries["tmp"] = (stat.S_IFDIR | 0o1777, b"")
    entries["bin/busybox"] = (stat.S_IFREG | 0o755, (package / "bin/busybox").read_bytes())
    for directory, required in APPLETS.items():
        # Keep the installed command set (including awk, sed, etc.) available
        # for arbitrary workload scripts. Only early boot dependencies are mandatory.
        for link in (package / directory).iterdir():
            if link.is_symlink() and link.resolve() == package / "bin/busybox":
                name = f"{directory}/{link.name}"
                entries[name] = (stat.S_IFLNK | 0o777, os.readlink(link).encode())
        for applet in required:
            relative = f"{directory}/{applet}"
            if relative not in entries:
                raise userland.UserlandError(f"missing BusyBox applet link: {relative}")

    if not (root / "init").is_file() or (root / "init").is_symlink():
        raise userland.UserlandError(f"missing regular file: {root / 'init'}")
    for source in userland.iter_entries(root):
        name = source.relative_to(root).as_posix()
        mode = source.lstat().st_mode
        if name in entries and stat.S_ISDIR(mode) and stat.S_ISDIR(entries[name][0]):
            continue
        if name == "TRAILER!!!" or name in entries:
            raise userland.UserlandError(f"reserved initramfs path: {name}")
        if stat.S_ISDIR(mode):
            entries[name] = (stat.S_IFDIR | 0o755, b"")
        elif stat.S_ISREG(mode):
            permissions = 0o755 if name == "init" or mode & 0o111 else 0o644
            entries[name] = (stat.S_IFREG | permissions, source.read_bytes())
        elif stat.S_ISLNK(mode):
            entries[name] = (stat.S_IFLNK | 0o777, os.readlink(source).encode())
        else:
            raise userland.UserlandError(f"unsupported initramfs entry: {source}")

    archive = bytearray()
    for ino, name in enumerate(sorted(entries), 1):
        append_entry(archive, ino, name, *entries[name])
    append_entry(archive, 0, "TRAILER!!!", 0, b"")
    archive.extend(bytes(-len(archive) % 512))
    return archive


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--arch", choices=("rv", "la"), required=True)
    parser.add_argument("--output", type=Path, required=True)
    parser.add_argument("--jobs", type=int, default=os.cpu_count() or 1)
    args = parser.parse_args()
    if args.jobs < 1:
        parser.error("--jobs must be positive")
    try:
        arch = userland.load_architecture(args.arch)
        package, _ = userland.build_package(userland.load_package("busybox"), arch, args.jobs,
                                            userland.compiler_version(arch))
        archive = pack(userland.USER_ROOT / "initramfs", package)
        args.output.parent.mkdir(parents=True, exist_ok=True)
        args.output.write_bytes(archive)
    except (userland.UserlandError, OSError, subprocess.CalledProcessError) as error:
        parser.error(str(error))
    print(f"[initramfs] {args.arch} {args.output} ({len(archive)} bytes)")


if __name__ == "__main__":
    main()
