#!/bin/bash
# 将 config.conf 转换为编辑器设置，使 rust-analyzer 使用相同的 feature 组合。
# 该脚本会写入工作区的 .cursor/settings.json。
set -eu
WOS_LOG_COMPONENT=CONFIG

SCRIPT_DIR="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)"
# shellcheck source=/dev/null
source "${SCRIPT_DIR}/../source/console.bash"

OS_DIR_DEFAULT="$(cd -- "${SCRIPT_DIR}/../.." && pwd)"
if [[ "${1:-}" == "-h" || "${1:-}" == "--help" ]]; then
  cat <<EOF
用法: ${0##*/} [OS_DIR]

读取 OS_DIR/config.conf，并把 rust-analyzer Cargo features 写入
OS_DIR/../.cursor/settings.json。OS_DIR 默认为 ${OS_DIR_DEFAULT}。
EOF
  exit 0
fi
OS_DIR="${1:-${OS_DIR_DEFAULT}}"

CONF_PATH="${OS_DIR}/config.conf"
if [[ ! -f "${CONF_PATH}" ]]; then
  error "配置文件不存在 path=${CONF_PATH} action=先运行_make_configure" 2
fi

WORKSPACE_ROOT="$(cd -- "${OS_DIR}/.." && pwd)"
SETTINGS_PATH="${WORKSPACE_ROOT}/.cursor/settings.json"

info "开始更新 rust-analyzer features config=${CONF_PATH} output=${SETTINGS_PATH}"

PYTHONPATH="${SCRIPT_DIR}/.." python3 -B - "${OS_DIR}" "${CONF_PATH}" "${SETTINGS_PATH}" <<'INNER'
import json
import sys
from pathlib import Path
from source.feature_tools import configured_features

root, config, settings = map(Path, sys.argv[1:])
features = configured_features(root.resolve(), config)
try:
    data = json.loads(settings.read_text(encoding="utf-8")) if settings.exists() else {}
except json.JSONDecodeError as error:
    raise SystemExit(f"无法解析 {settings}，保留现有设置: {error}") from error
if not isinstance(data, dict):
    raise SystemExit(f"设置文件顶层必须是对象，保留 {settings}")
data["rust-analyzer.cargo.noDefaultFeatures"] = True
data["rust-analyzer.cargo.features"] = features
settings.parent.mkdir(parents=True, exist_ok=True)
settings.write_text(json.dumps(data, ensure_ascii=False, indent=2) + "\n", encoding="utf-8")
INNER
info "rust-analyzer features 已更新 action=重新加载_rust-analyzer"
