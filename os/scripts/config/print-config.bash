#!/bin/bash
# 按 crate 分组，以紧凑形式打印 config.conf 中启用的 features。
set -eu
WOS_LOG_COMPONENT=CONFIG

SCRIPT_DIR="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)"
# shellcheck source=/dev/null
source "${SCRIPT_DIR}/../source/console.bash"

ROOT_DIR_DEFAULT="$(cd -- "${SCRIPT_DIR}/../.." && pwd)"
ROOT_DIR="${ROOT_DIR_DEFAULT}"

if [[ "${1:-}" == "-h" || "${1:-}" == "--help" ]]; then
  cat <<EOF
用法: ${0##*/} [CONFIG_FILE]

按 crate 分组打印已启用的 feature。CONFIG_FILE 默认为 ${ROOT_DIR}/config.conf。
EOF
  exit 0
fi

CONF_PATH="${1:-${ROOT_DIR}/config.conf}"

if [[ ! -f "${CONF_PATH}" ]]; then
  error "配置文件不存在 path=${CONF_PATH} action=先运行_make_configure" 2
fi

info "读取 feature 配置 path=${CONF_PATH}"

PYTHONPATH="${SCRIPT_DIR}/.." python3 -B - "${CONF_PATH}" <<'INNER'
import sys
from pathlib import Path
from source.feature_tools import config_items

for path, feature in config_items(Path(sys.argv[1])):
    if feature is not None:
        print(f"{'/'.join(path)}: {feature}")
INNER
