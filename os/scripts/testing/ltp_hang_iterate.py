#!/usr/bin/env python3
"""在独立镜像副本上定位 LTP 卡死，按 libc 记录停滞用例并从下一项续跑。"""

from __future__ import annotations

import os
import re
import shlex
import subprocess
import sys
import tempfile
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
from source.argparse_utils import ChineseArgumentParser
from testing.run_workloads import ROOT, run_script

LIBCS = ("glibc", "musl")
LOG_DIR = ROOT / "ltp_log"


def runner(libc: str, resume: str, legacy_skip: bool) -> str:
    skip = ""
    if legacy_skip:
        names = set()
        for group in (("common", "musl") if libc == "musl" else ("common",)):
            path = Path(__file__).with_name(f"ltp-legacy-{group}.txt")
            names.update(path.read_text().splitlines())
        # Split the case arms to keep shell input lines short on both guests.
        cases = "\n".join(f'    {shlex.quote(name)}) echo "SKIP LTP CASE $base"; continue ;;'
                          for name in sorted(names) if name)
        skip = f'case "$base" in\n{cases}\n  esac'
    return f"""#!/bin/sh
cd /{libc} || exit 1
echo "#### OS COMP TEST GROUP START ltp-{libc} ####"
resume={shlex.quote(resume)}
for file in ltp/testcases/bin/*; do
  [ -f "$file" ] || continue
  base=${{file##*/}}
  if [ -n "$resume" ]; then
    [ "$base" = "$resume" ] && resume=""
    continue
  fi
  {skip}
  echo "RUN LTP CASE $base"
  "$file"
  ret=$?
  echo "FAIL LTP CASE $base : $ret"
  echo "$base" > .ltp_resume_after
done
[ -z "$resume" ] || {{ echo "Unknown LTP checkpoint $resume" >&2; exit 1; }}
[ -d ltp/testcases/bin ] || exit 1
rm -f .ltp_resume_after
echo "#### OS COMP TEST GROUP END ltp-{libc} ####"
"""


def inject(image: Path, libc: str, script: str) -> None:
    """Only replace the runner on our private copy. debugfs may exit 0 on failure."""
    guest = f"/{libc}/ltp_testcode.sh"
    with tempfile.NamedTemporaryFile() as local:
        local.write(script.encode())
        local.flush()
        os.fchmod(local.fileno(), 0o755)
        for command in (f"rm {guest}", f'write "{local.name}" {guest}'):
            subprocess.run(["debugfs", "-w", "-R", command, image], check=True,
                           capture_output=True)
    if subprocess.check_output(["debugfs", "-R", f"cat {guest}", image],
                               stderr=subprocess.DEVNULL) != script.encode():
        raise RuntimeError(f"无法在副本 {image} 写入 {guest}")


def pending_case(output: str) -> str | None:
    pending = None
    for line in output.splitlines():
        start = re.fullmatch(r"RUN LTP CASE (\S+)", line)
        if start:
            pending = start[1]
        elif pending and line.startswith(f"FAIL LTP CASE {pending} : "):
            pending = None
    return pending


def iterate(args, image: Path, directory: Path) -> int:
    resume = {"glibc": args.resume_after, "musl": ""}
    for libc in LIBCS:
        inject(image, libc, runner(libc, resume[libc], args.legacy_skip))
    if args.inject_only:
        print(f"[ltp] 已写入独立副本 {image}")
        return 0
    stalled = directory / "stalled.txt"
    for libc in LIBCS:
        round_id = 0
        while True:
            round_id += 1
            log = directory / f"{libc}-{round_id}.log"
            result = run_script("rv", "pre", f"/{libc}/ltp_testcode.sh", log, image=image,
                                idle=args.stable, poll=args.poll)
            if result.ok and f"#### OS COMP TEST GROUP END ltp-{libc} ####" in result.output:
                break
            case = pending_case(result.output)
            if result.status != "idle" or not case or case == resume[libc]:
                print(f"[ltp] {libc} 未正常完成 status={result.status} log={log}", file=sys.stderr)
                return 1
            print(f"[ltp] 停滞 libc={libc} case={case} log={log}")
            with stalled.open("a") as output:
                print(libc, case, file=output)
            if args.once or (args.max_rounds and round_id >= args.max_rounds):
                return 1
            # QEMU writes are ephemeral. Resume from the last observed guest
            # marker instead of modifying the kernel or deleting test binaries.
            resume[libc] = case
            inject(image, libc, runner(libc, case, args.legacy_skip))
    return int(stalled.exists())


def main() -> int:
    parser = ChineseArgumentParser(description=__doc__)
    parser.add_argument("--img", type=Path, help="基础镜像，默认 WOS_SDCARD 或 os/sdcard-rv.img")
    parser.add_argument("--reset-img", action="store_true", help="从 test_case/sdcard-rv.img 建立副本")
    parser.add_argument("--once", action="store_true", help="遇到第一次停滞即停止")
    parser.add_argument("--inject-only", action="store_true", help="保留写入续跑脚本的副本，不启动 QEMU")
    parser.add_argument("--legacy-skip", action="store_true", help="显式启用历史 LTP 排除清单，默认运行全部")
    parser.add_argument("--resume-after", default="", help="从指定 glibc 用例之后开始")
    parser.add_argument("--poll", type=int, default=os.getenv("LTP_HANG_POLL_SEC", "60"))
    parser.add_argument("--stable", type=int, default=os.getenv("LTP_HANG_STABLE_SEC", "120"))
    parser.add_argument("--max-rounds", type=int, default=os.getenv("LTP_HANG_MAX_ROUNDS", "0"),
                        help="每个 libc 的最大轮数，0 表示不限")
    args = parser.parse_args()
    if args.poll < 1 or args.stable < 1 or args.max_rounds < 0:
        parser.error("轮询和停滞时间须为正，最大轮数不能为负")
    if args.img and args.reset_img:
        parser.error("--img 与 --reset-img 不可同时指定")
    base = args.img or Path(os.getenv("WOS_SDCARD") or ROOT / "sdcard-rv.img")
    if args.reset_img or (not base.is_file() and not args.img and not os.getenv("WOS_SDCARD")):
        base = ROOT.parent / "test_case/sdcard-rv.img"
    if not base.is_file():
        parser.error(f"找不到基础镜像 {base}")
    LOG_DIR.mkdir(exist_ok=True)
    directory = Path(tempfile.mkdtemp(prefix="ltp-", dir=LOG_DIR))
    image = directory / "sdcard-rv.img"
    try:
        subprocess.run(["cp", "--reflink=auto", "--sparse=always", base, image], check=True)
        image.chmod(0o600)
        return iterate(args, image, directory)
    finally:
        if not args.inject_only:
            image.unlink(missing_ok=True)


if __name__ == "__main__":
    sys.exit(main())
