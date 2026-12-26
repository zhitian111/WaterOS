#!/bin/bash
# 输出 config.conf 中某个 package 的直接 feature 选择。这是底层兼容工具；
# 生成顶层配置时优先使用 config-to-features.bash。
set -eu
WOS_LOG_COMPONENT=CONFIG

SCRIPT_DIR="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)"
# shellcheck source=/dev/null
source "${SCRIPT_DIR}/../source/console.bash"

if [[ "${WATEROS_SCRIPTS_QUIET:-0}" == "1" ]]; then
  trace() { :; }
  info() { :; }
  warning() { :; }
  debug() { :; }
fi

if [[ "${1:-}" == "-h" || "${1:-}" == "--help" ]]; then
  cat <<EOF
用法: ${0##*/} CONFIG_FILE PACKAGE

输出 CONFIG_FILE 中 PACKAGE 直接启用的 feature，结果以逗号分隔并写入 stdout。
该工具不沿依赖树传播 feature；生成顶层构建参数时应使用 config-to-features.bash。
EOF
  exit 0
fi

if [[ $# -lt 1 ]]; then
  error "参数不足 usage=${0##*/}_<config.conf>_<package> output=逗号分隔的_features" 2
fi

CONF_PATH="$1"
PKG="${2:-}"
if [[ ! -f "${CONF_PATH}" ]]; then
  error "配置文件不存在 path=${CONF_PATH}" 3
fi
if [[ -z "${PKG}" ]]; then
  error "缺少 package 参数 reason=config.conf_包含多个_crate" 4
fi

info "读取 feature 配置 path=${CONF_PATH} package=${PKG}"

PYTHONPATH="${SCRIPT_DIR}/.." python3 -B - "${CONF_PATH}" "${PKG}" <<'INNER'
import sys
from pathlib import Path
from source.feature_tools import parse_config_tree_enabled

selected = parse_config_tree_enabled(Path(sys.argv[1]))
if sys.argv[2] not in selected:
    raise SystemExit(f"找不到 package {sys.argv[2]}")
print(",".join(sorted(selected[sys.argv[2]])), end="")
INNER
