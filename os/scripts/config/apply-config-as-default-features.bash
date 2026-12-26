#!/bin/bash
# 将生成的 feature 配置写入各 Cargo.toml 的默认项，或从相邻的 .wosbak
# 备份恢复。该脚本会修改清单文件，不属于日常构建步骤。
set -eu
WOS_LOG_COMPONENT=CONFIG

SCRIPT_DIR="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)"
# shellcheck source=/dev/null
source "${SCRIPT_DIR}/../source/console.bash"

OS_DIR_DEFAULT="$(cd -- "${SCRIPT_DIR}/../.." && pwd)"
if [[ "${1:-}" == "-h" || "${1:-}" == "--help" ]]; then
  cat <<EOF
用法: ${0##*/} [OS_DIR] [apply|revert] [CONFIG_FILE]

将配置写入显式选择的顶层及组件 Cargo.toml 的 default features，或从 .wosbak 备份恢复。
  OS_DIR       OS 工程目录，默认为 ${OS_DIR_DEFAULT}
  apply        应用配置并创建备份，默认操作
  revert       恢复已有 Cargo.toml.wosbak 并移除用过的备份
  CONFIG_FILE  相对 OS_DIR 的配置路径，默认为 config.conf

该脚本会批量修改 Cargo.toml，执行前应确认 Git 工作区状态。
EOF
  exit 0
fi
OS_DIR="${1:-${OS_DIR_DEFAULT}}"

MODE="${2:-apply}" # apply | revert

CONF_REL="${3:-config.conf}"
case "${MODE}" in
  apply|revert) ;;
  *) error "未知操作 ${MODE}，只支持 apply 或 revert" 2 ;;
esac

PYTHONPATH="${SCRIPT_DIR}/.." python3 -B - "${OS_DIR}" "${MODE}" "${CONF_REL}" <<'INNER'
import sys
from pathlib import Path
from source.feature_defaults import apply, revert

root = Path(sys.argv[1]).resolve()
if sys.argv[2] == "revert":
    print(f"reverted {revert(root)} files")
else:
    config = root / sys.argv[3]
    if not config.is_file():
        raise SystemExit(f"配置文件不存在 {config}")
    print(f"done. updated_crates={apply(root, config)}")
INNER

info "Cargo 默认 features 已更新 action=重新加载_rust-analyzer"
