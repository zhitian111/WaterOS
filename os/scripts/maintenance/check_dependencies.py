#!/usr/bin/env python3
"""检查所有组件清单声明的本地依赖，包含未选中的平台与可选后端。"""

from pathlib import Path
import sys
import tomllib

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(ROOT / "scripts"))
from source.argparse_utils import ChineseArgumentParser
from source.feature_tools import discover_manifests

# 一级组件的直接依赖方向。反向引用具体实现会在下面单独拒绝。
# 不同组件可以分别依赖对方的窄契约，不能据此推断 Cargo 包循环。
ALLOWED = {
    "base": "", "utils": "", "debug": "base", "cred": "base task",
    "driver": "base fs mm platform runtime",
    "fs": "base cred driver mm network runtime task",
    "gui": "driver", "ipc": "base debug mm platform task",
    "klog": "base debug platform task",
    "mm": "base debug fs platform runtime task vfs",
    "network": "debug driver platform vfs",
    "platform": "base debug syscall",
    "runtime": "base driver platform",
    "syscall": "base cred ipc klog mm network platform task tty vfs",
    "task": "base debug mm platform syscall",
    "tty": "ipc",
    "vfs": "base debug driver fs ipc platform runtime task tty",
}

# scheduler-api 现有 TaskRegistry 直接持有 impl-core 的 TCB。只允许这一条历史依赖。
SCHEDULER = Path("wateros-task/task-scheduler/scheduler-api/api-v0")
CORE = Path("wateros-task/task-impl/impl-core")
API_SUPPORT = {"wateros-base", "wateros-base/base-config", "wateros-runtime/runtime-logging"}


def violation(source: Path, target: Path) -> str | None:
    owner, dependency = (p.parts[0].removeprefix("wateros-") for p in (source, target))
    if owner not in ALLOWED or dependency not in ALLOWED:
        return "新组件需明确依赖方向"
    if source.name == "api-v0" and target.name != "api-v0":
        if target.as_posix() not in API_SUPPORT and not (
            source == SCHEDULER and target in (CORE, Path("wateros-platform/platform-arch"))
        ):
            return "api-v0 应依赖契约，不能直接绑定业务实现"
    if owner != dependency:
        if any(part.startswith("impl-") for part in target.parts):
            return "跨组件应使用聚合入口或 API"
        if dependency == "syscall" and target.name != "api-v0":
            return "下层只能依赖 syscall 契约"
        if dependency not in ALLOWED[owner].split():
            return "未声明的跨组件方向"
    return None


def check(root: Path) -> tuple[int, list[str]]:
    root = root.resolve()
    components = root / "components"
    errors = []
    manifests = discover_manifests(components)
    for path in manifests:
        doc = tomllib.loads(path.read_text(encoding="utf-8"))
        source = path.parent.relative_to(components)
        tables = (doc, *doc.get("target", {}).values(), doc.get("workspace", {}))
        for table in tables:
            for key in ("dependencies", "build-dependencies", "dev-dependencies"):
                for alias, spec in table.get(key, {}).items():
                    if not isinstance(spec, dict) or "path" not in spec:
                        continue
                    dep = (path.parent / spec["path"]).resolve()
                    if dep.is_relative_to(root / "vendor"):
                        continue
                    if not dep.is_relative_to(components) or dep == components:
                        reason = "组件不能依赖顶层内核或未登记的外部目录"
                    elif not (dep / "Cargo.toml").is_file():
                        reason = "本地依赖缺少 Cargo.toml"
                    else:
                        reason = violation(source, dep.relative_to(components))
                    if reason:
                        errors.append(f"{source}/Cargo.toml [{key}] {alias} -> {spec['path']}  {reason}")
    if not manifests:
        errors.append("没有找到组件清单")
    return len(manifests), errors


if __name__ == "__main__":
    ChineseArgumentParser(description=__doc__).parse_args()
    count, failures = check(ROOT)
    if failures:
        sys.exit("\n".join(failures))
    print(f"[dependencies] {count} 份组件清单的本地依赖方向通过检查")
