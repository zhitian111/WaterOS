#!/usr/bin/env bash
# 复制内核及其内嵌 initramfs 的源码。只覆盖目标同名文件，保留目标额外文件。
set -euo pipefail
WOS_LOG_COMPONENT=EXPORT

SCRIPT_DIR=$(CDPATH= cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)
# shellcheck source=/dev/null
. "${SCRIPT_DIR}/../source/console.bash"

DEST_DIR="${HOME}/project/WaterOS_gitlab"
INITRAMFS_INPUTS=(
  configs/platforms
  user/initramfs
  user/configs/architectures.toml
  user/tools/initramfs.py
  user/tools/userland.py
  user/tools/packaging_core
  user/packages/busybox
  user/vendor/busybox
  user/vendor/BUSYBOX_SOURCE.md
)

if [[ ${1:-} == --help || ${1:-} == -h ]]; then
  printf '用法: %s\n' "${0##*/}"
  printf '复制 Git 跟踪路径的工作区内容至 %s/，包括未提交的修改。\n' "$DEST_DIR"
  printf '覆盖同名文件，保留其他文件。不会提交或推送。复制范围如下。\n'
  printf '  %s\n' os "${INITRAMFS_INPUTS[@]}"
  exit 0
fi
[[ $# == 0 ]] || error "未知参数 value=$1" 2

GIT_ROOT=$(git -C "$SCRIPT_DIR" rev-parse --show-toplevel)
[[ "$SCRIPT_DIR" == "$GIT_ROOT/os/scripts/maintenance" ]] ||
  error "无法确定仓库中的 os 目录 path=$SCRIPT_DIR" 1

# Check all input groups before the first write. Keep NUL delimiters through
# tar so a tracked name containing whitespace is never split into more paths.
manifest=$(mktemp)
trap 'rm -f "$manifest"' EXIT
git -C "$GIT_ROOT" ls-files --error-unmatch -z -- os "${INITRAMFS_INPUTS[@]}" >"$manifest"
while IFS= read -r -d '' tracked; do
  [[ -f "$GIT_ROOT/$tracked" || -L "$GIT_ROOT/$tracked" ]] ||
    error "缺少 Git 跟踪的导出文件 path=$tracked" 1
done <"$manifest"

info "导出内核 destination=$DEST_DIR/os/"
info "导出 initramfs 构建源码 destination=$DEST_DIR/user/ paths=${INITRAMFS_INPUTS[*]}"
mkdir -p "$DEST_DIR"
tar -C "$GIT_ROOT" -cf - --no-recursion --null -T "$manifest" | tar -C "$DEST_DIR" -xf -
info "Git 跟踪文件导出完成 destination=$DEST_DIR"
