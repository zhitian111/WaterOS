#!/usr/bin/env bash
# 只在 ltp_log/ 下新建的镜像副本中裁剪 LTP，用输入镜像做只读基准。
#
# 删除规则与镜像内 ltp_testcode.sh 一致：对 ltp/testcases/bin/* 按字典序遍历，
# 删除所有 basename 严格小于 --before 的常规文件（保留 --before 本身及之后的用例）。
#
# 用法（在 os/ 目录）:
#   ./scripts/testing/ltp_prune_sdcard_before.sh
#   ./scripts/testing/ltp_prune_sdcard_before.sh --before mmapstress01
#   ./scripts/testing/ltp_prune_sdcard_before.sh --img sdcard-la.img --before open01 --libc glibc
#   ./scripts/testing/ltp_prune_sdcard_before.sh --dry-run --before mmapstress01
#   ./scripts/testing/ltp_prune_sdcard_before.sh --reset-from ../test_case/sdcard-la.img --before mmapstress01
#
# 选项:
#   --img PATH          输入镜像，默认 os/sdcard-la.img
#   --before NAME       保留此用例及之后；删除字典序更小的用例，默认 unlink08
#   --libc glibc|musl|both  处理哪套 libc 树，默认 both
#   --dry-run           只列出将删除的用例，不写镜像
#   --reset-from PATH   兼容旧参数，改用此路径作为输入镜像
#   --list              同 --dry-run

set -euo pipefail

ROOT="$(cd "$(dirname "$0")/../.." && pwd)"
cd "$ROOT"
WOS_LOG_COMPONENT=LTP
source "$ROOT/scripts/source/console.bash"

IMG="$ROOT/sdcard-la.img"
BEFORE="unlink08"
LIBC="both"
DRY_RUN=0
RESET_FROM=""

usage() {
    sed -n '2,20p' "$0"
}

while [ $# -gt 0 ]; do
    case "$1" in
        --img)
            shift
            IMG="${1:-}"
            [ -n "$IMG" ] || error "缺少参数值 option=--img" 2
            [[ "$IMG" = /* ]] || IMG="$ROOT/$IMG"
            shift
            ;;
        --img=*)
            IMG="${1#--img=}"
            [[ "$IMG" = /* ]] || IMG="$ROOT/$IMG"
            shift
            ;;
        --before)
            shift
            BEFORE="${1:-}"
            [ -n "$BEFORE" ] || error "缺少参数值 option=--before" 2
            shift
            ;;
        --before=*)
            BEFORE="${1#--before=}"
            shift
            ;;
        --libc)
            shift
            LIBC="${1:-}"
            shift
            ;;
        --libc=*)
            LIBC="${1#--libc=}"
            shift
            ;;
        --reset-from)
            shift
            RESET_FROM="${1:-}"
            [ -n "$RESET_FROM" ] || error "缺少参数值 option=--reset-from" 2
            [[ "$RESET_FROM" = /* ]] || RESET_FROM="$ROOT/$RESET_FROM"
            shift
            ;;
        --reset-from=*)
            RESET_FROM="${1#--reset-from=}"
            [[ "$RESET_FROM" = /* ]] || RESET_FROM="$ROOT/$RESET_FROM"
            shift
            ;;
        --dry-run|--list) DRY_RUN=1; shift ;;
        -h|--help) usage; exit 0 ;;
        *) usage >&2; error "未知参数 value=$1" 2 ;;
    esac
done

case "$LIBC" in
    glibc|musl|both) ;;
    *) error "无效的 libc 类型 value=${LIBC} allowed=glibc,musl,both" 2 ;;
esac

if ! command -v debugfs >/dev/null 2>&1; then
    error "未找到 debugfs command=debugfs package=e2fsprogs" 1
fi

log() { info "$*"; }

if [ -n "$RESET_FROM" ]; then
    IMG="$RESET_FROM"
fi

[ -f "$IMG" ] || error "目标镜像不存在 path=${IMG}" 1

LIBC_PREFIXES=()
case "$LIBC" in
    glibc) LIBC_PREFIXES=(glibc) ;;
    musl) LIBC_PREFIXES=(musl) ;;
    both) LIBC_PREFIXES=(glibc musl) ;;
esac

entries="$(
    python3 - "$IMG" "$BEFORE" "${LIBC_PREFIXES[@]}" <<'PY'
import re
import subprocess
import sys

img = sys.argv[1]
before = sys.argv[2]
prefixes = sys.argv[3:]

def list_binaries(prefix: str) -> list[str]:
    remote = f"/{prefix}/ltp/testcases/bin"
    try:
        out = subprocess.check_output(
            ["debugfs", "-R", f"ls -p {remote}", img],
            stderr=subprocess.STDOUT,
            text=True,
        )
    except subprocess.CalledProcessError as exc:
        print(f"错误：debugfs 无法列出 {remote}：\n{exc.output}", file=sys.stderr)
        sys.exit(1)
    names: list[str] = []
    for line in out.splitlines():
        if line.startswith("debugfs") or not line.strip():
            continue
        if "Directory block checksum does not match" in line:
            print(
                f"警告：{remote} 可能已损坏，建议使用 --reset-from test_case/sdcard-*.img 重置",
                file=sys.stderr,
            )
        fields = line.split("/")
        if len(fields) >= 7 and fields[2].startswith("10"):
            name = fields[5]
            if not re.fullmatch(r"[A-Za-z0-9_.+-]+", name):
                sys.exit(f"debugfs 不支持的用例名称: {name!r}")
            names.append(name)
    return sorted(set(names))

seen: set[tuple[str, str]] = set()
for prefix in prefixes:
    names = list_binaries(prefix)
    if before not in names:
        print(
            f"警告：/{prefix}/ltp/testcases/bin 中不存在 {before}，"
            f"({len(names)} entries); deleting all names < {before!r}",
            file=sys.stderr,
        )
    for name in names:
        if name < before:
            key = (prefix, name)
            if key not in seen:
                seen.add(key)
                print(f"{prefix}\t{name}")
PY
)"
TO_DELETE=()
if [[ -n "$entries" ]]; then
    mapfile -t TO_DELETE <<< "$entries"
fi

if [ "${#TO_DELETE[@]}" -eq 0 ]; then
    log "nothing to delete before '$BEFORE' in $IMG ($LIBC)"
    exit 0
fi

log "使用只读基准镜像 path=${IMG}"
log "设置保留起点 case=${BEFORE} order=glob"
log "libc: $LIBC"
log "裁剪候选统计 count=${#TO_DELETE[@]}"

if [ "$DRY_RUN" -eq 1 ]; then
    printf '%s\n' "${TO_DELETE[@]}" | sed 's/^/  /'
    exit 0
fi

mkdir -p "$ROOT/ltp_log"
copy="$(mktemp "$ROOT/ltp_log/pruned-XXXXXXXX.img")"
cp --reflink=auto --sparse=always "$IMG" "$copy"
tmp_cmds="$(mktemp)"
trap 'rm -f "$tmp_cmds"' EXIT
{
    for entry in "${TO_DELETE[@]}"; do
        prefix="${entry%%$'\t'*}"
        name="${entry#*$'\t'}"
        printf 'rm /%s/ltp/testcases/bin/%s\n' "$prefix" "$name"
    done
} >"$tmp_cmds"

log "debugfs batch rm (${#TO_DELETE[@]} files) ..."
debugfs -w -f "$tmp_cmds" "$copy" >/dev/null

log "裁剪完成 SDCARD=${copy}"
