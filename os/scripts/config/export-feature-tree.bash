#!/bin/sh
# 扫描所有本地 Cargo 清单，输出完整 feature 树以及当前默认启用的配置。
set -eu
WOS_LOG_COMPONENT=CONFIG

SCRIPT_DIR=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
# shellcheck source=/dev/null
. "${SCRIPT_DIR}/../source/console.bash"

ROOT_DIR_DEFAULT=$(CDPATH= cd -- "${SCRIPT_DIR}/../.." && pwd)
if [ "${1:-}" = "-h" ] || [ "${1:-}" = "--help" ]; then
  printf '用法: %s [OS_DIR]\n\n' "${0##*/}"
  printf '导出 OS_DIR 的完整 Cargo feature 树和默认启用配置。已有 config.conf 会保留。\n'
  printf '输出文件: OS_DIR/feature-tree.txt、OS_DIR/config.conf\n'
  exit 0
fi
ROOT_DIR="${1:-$ROOT_DIR_DEFAULT}"

OUT_DIR="${ROOT_DIR}"
TREE_OUT="${OUT_DIR}/feature-tree.txt"
CONF_OUT="${OUT_DIR}/config.conf"

info "开始扫描 Cargo 清单 root=${ROOT_DIR}"

PYTHONPATH="${SCRIPT_DIR}/.." python3 -B - <<'PY' "${ROOT_DIR}" "${TREE_OUT}" "${CONF_OUT}"
from __future__ import annotations

import os
import sys
from pathlib import Path
from typing import List, Set

from source.feature_tools import (
    build_index,
    default_enabled,
    discover_manifests,
    feature_tree_lines,
    is_api_or_impl_package,
    local_dep_packages,
    selectable_api_impl_features,
)


def write_text(path: Path, lines: List[str]) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text("\n".join(lines).rstrip() + "\n", encoding="utf-8")


def main() -> int:
    root = Path(sys.argv[1]).resolve()
    tree_out = Path(sys.argv[2]).resolve()
    conf_out = Path(sys.argv[3]).resolve()

    manifests = discover_manifests(root)
    crates, _ = build_index(manifests)
    kernel_pkg = "wateros"
    if kernel_pkg not in crates:
        raise SystemExit("ERROR: 未找到根 crate 'wateros'，请检查 os/Cargo.toml")

    # 1) feature 树（按 package 分组）
    tree_lines = []
    tree_lines.append("# WaterOS feature tree (按 package 分组)")
    tree_lines.append("# > 依赖名 = 包名 [启用该依赖时请求的 features]，? 表示可选依赖。")
    tree_lines.append("")
    tree_lines.extend(feature_tree_lines(root, crates))
    write_text(tree_out, tree_lines)

    if conf_out.exists():
        print(f"保留已有配置 {conf_out}", file=sys.stderr)
        return 0

    # 2) 单一总配置文件：只导出“非 api/impl crate”，并用缩进体现依赖树
    conf_lines: List[str] = []
    conf_lines.append("# WaterOS config.conf (只导出非 api/impl crate)")
    conf_lines.append("# 规则：未注释行 = 启用；以 # 开头 = 禁用。")
    conf_lines.append("# 结构：crate 行以 ':' 结尾；其下缩进两格的是 feature。")
    conf_lines.append("# 组件 crate 只列出 api-* / impl-* 选择项；kernel crate 会列出全部 feature。")
    conf_lines.append("# 子组件默认值由 Cargo 处理。仅取消注释需要额外指定的实现。")
    conf_lines.append("")

    seen: Set[str] = set()

    def add_crate(pkg: str, depth: int) -> None:
        if pkg in seen:
            return
        c = crates.get(pkg)
        if c is None:
            return
        if is_api_or_impl_package(pkg):
            return
        if pkg != kernel_pkg and not Path(c.manifest_path).is_relative_to(root / "components"):
            return
        seen.add(pkg)

        conf_lines.append("  " * depth + f"{pkg}:")
        conf_lines.append("  " * (depth + 1) + f"# manifest: {os.path.relpath(c.manifest_path, start=str(root))}")

        defaults = default_enabled(c) if pkg == kernel_pkg else set()
        if kernel_pkg is not None and pkg == kernel_pkg:
            # kernel crate 的 feature 都是“可直接配置”的
            choices = [k for k in c.features.keys() if k != "default"]
            choices.sort()
        else:
            # 组件 crate：只导出 api-* / impl-* 选择项
            choices = selectable_api_impl_features(c)
        if not choices:
            conf_lines.append("  " * (depth + 1) + "# (no api/impl selectable features)")
        else:
            for f in choices:
                if f in defaults:
                    conf_lines.append("  " * (depth + 1) + f)
                else:
                    conf_lines.append("  " * (depth + 1) + f"# {f}")

        # 递归依赖：只沿本地 crate 走（并且只显示非 api/impl crate）
        for dpkg in local_dep_packages(c, crates):
            add_crate(dpkg, depth + 1)


    # 从 kernel_pkg 向下递归，输出“缩进树”
    add_crate(kernel_pkg, 0)
    conf_lines.append("")

    write_text(conf_out, conf_lines)

    return 0


if __name__ == "__main__":
    raise SystemExit(main())
PY

info "feature 树已写入 path=${TREE_OUT}"
info "feature 配置路径 path=${CONF_OUT}"
