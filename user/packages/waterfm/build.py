#!/usr/bin/env python3
"""Build the small WaterOS Nano-X file manager as a static user program."""

from __future__ import annotations

import argparse
import json
import os
import shutil
import subprocess
from pathlib import Path


def run(command: list[str], *, cwd: Path, env: dict[str, str]) -> None:
    print("[userland]", " ".join(command), flush=True)
    subprocess.run(command, cwd=cwd, env=env, check=True)


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--context", required=True, type=Path)
    args = parser.parse_args()
    context = json.loads(args.context.read_text(encoding="utf-8"))
    work = Path(context["work_dir"])
    package = Path(context["package_dir"])
    nano = Path(context["build_dependencies"]["microwindows"])
    destdir = Path(context["destdir"])
    cross = context["cross_compile"]
    env = os.environ.copy()
    env["SOURCE_DATE_EPOCH"] = context["source_date_epoch"]
    for inherited in ("MAKEFLAGS", "MFLAGS", "MAKEOVERRIDES"):
        env.pop(inherited, None)

    output = work / "waterfm"
    run([f"{cross}gcc", "-std=c11", "-D_POSIX_C_SOURCE=200809L", "-O2", "-static",
         *context["cflags"], "-I", str(nano / "include"),
         str(package / "wateros/main.c"), str(nano / "lib/libnano-X.a"),
         "-o", str(output)], cwd=work, env=env)
    installed = destdir / "usr/bin/waterfm"
    installed.parent.mkdir(parents=True, exist_ok=True)
    shutil.copy2(output, installed)
    installed.chmod(0o755)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
