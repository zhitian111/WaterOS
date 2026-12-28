"""Resolve package metadata without touching source trees or host toolchains.

A package's runtime dependencies are installed alongside it. Build dependencies
supply exports to its build script and need no runtime installation. Optional
dependencies describe integrations and never expand or veto the selection.
"""

from __future__ import annotations

import dataclasses
import re
from collections.abc import Callable, Iterable
from pathlib import Path

from . import UserlandError, load_toml


@dataclasses.dataclass(frozen=True)
class Package:
    name: str
    version: str
    directory: Path
    source: Path | None
    architectures: tuple[str, ...]
    dependencies: tuple[str, ...]
    build_script: Path
    install_prefix: str
    allow_overwrite: tuple[str, ...]
    inputs: tuple[Path, ...]
    preserve_existing: tuple[str, ...] = ()
    build_dependencies: tuple[str, ...] = ()
    optional_dependencies: tuple[str, ...] = ()


@dataclasses.dataclass(frozen=True)
class PackagePlan:
    build_order: tuple[Package, ...]
    install_order: tuple[Package, ...]


def _names(values: Iterable[str]) -> tuple[str, ...]:
    """Names are identifiers, never paths to normalize or traverse."""
    result = tuple(values)
    for name in result:
        if (not isinstance(name, str) or ".." in name
                or not re.fullmatch(r"[a-zA-Z0-9][a-zA-Z0-9_.+-]*", name)):
            raise UserlandError(f"invalid package name: {name!r}")
    return result


def _name_array(raw: dict, key: str) -> tuple[str, ...]:
    values = raw.get(key, [])
    if not isinstance(values, list):
        raise UserlandError(f"{key} must be an array of package names")
    return _names(values)


def _safe_relative(path: str, *, field: str) -> Path:
    candidate = Path(path)
    if candidate.is_absolute() or ".." in candidate.parts:
        raise UserlandError(f"{field} must stay inside user/: {path!r}")
    return candidate


def load_package(name: str, *, package_root: Path, user_root: Path,
                 validate_sources: bool) -> Package:
    _names((name,))
    directory = package_root / name
    raw = load_toml(directory / "package.toml").get("package", {})
    if raw.get("name") != name:
        raise UserlandError(f"package directory {name!r} has mismatched package.name")
    source_text = raw.get("source", "")
    source = user_root / _safe_relative(source_text, field="package.source") if source_text else None
    build_script = directory / _safe_relative(raw.get("build", "build.py"), field="package.build")
    inputs = tuple(user_root / _safe_relative(item, field="package.inputs")
                   for item in raw.get("inputs", ()))
    package = Package(name=name, version=str(raw.get("version", "0")), directory=directory,
                      source=source,
                      architectures=tuple(raw.get("architectures", ())),
                      dependencies=_name_array(raw, "dependencies"),
                      build_dependencies=_name_array(raw, "build_dependencies"),
                      optional_dependencies=_name_array(raw, "optional_dependencies"),
                      build_script=build_script,
                      install_prefix=str(raw.get("install_prefix", "/")),
                      allow_overwrite=tuple(raw.get("allow_overwrite", ())),
                      inputs=inputs,
                      preserve_existing=tuple(raw.get("preserve_existing", ())))
    if not validate_sources:
        return package
    if not package.build_script.is_file():
        raise UserlandError(f"package {name} build script is missing: {package.build_script}")
    if package.source is not None and not package.source.is_dir():
        raise UserlandError(f"package {name} source is missing: {package.source}")
    return package


def available_package_names(architecture: str, *, package_root: Path) -> tuple[str, ...]:
    """返回当前架构默认启用的顶层 package，供 `all` 选择使用。"""
    result: list[str] = []
    for metadata in sorted(package_root.glob("*/package.toml")):
        name = metadata.parent.name
        # 这里只读取选择所需的最小元数据。这样用户仍可通过 --exclude-packages
        # 排除源码尚未准备好的可选 package，而不会在排除生效前就验证其源码。
        raw = load_toml(metadata).get("package", {})
        if raw.get("name") != name:
            raise UserlandError(f"package directory {name!r} has mismatched package.name")
        # 大体积、专有许可或需要显式确认的 package 可以保持可解析，
        # 但不应被默认的 `all` 静默拉入镜像。
        if (raw.get("default", True)
                and architecture in raw.get("architectures", ())):
            result.append(name)
    if not result:
        raise UserlandError(f"no packages support architecture {architecture}")
    return _names(result)


def parse_package_names(value: str, architecture: str, *, package_root: Path,
                        preset_root: Path) -> tuple[str, ...]:
    """Expand a single preset or all. Comma lists and preset items are package names."""
    normalized = _names(value.replace(",", " ").split())
    if len(normalized) == 1 and normalized[0] != "all":
        name = normalized[0]
        preset = preset_root / f"{name}.toml"
        if not (package_root / name / "package.toml").is_file() and preset.is_file():
            user = load_toml(preset).get("user", {})
            if not isinstance(user, dict):
                raise UserlandError(f"{preset}: user must be a table")
            if "packages" in user:
                normalized = _name_array(user, "packages")
    if not normalized:
        raise UserlandError("package selection must not be empty")
    if "all" in normalized:
        if len(normalized) != 1:
            raise UserlandError("'all' cannot be combined with explicit package names")
        return available_package_names(architecture, package_root=package_root)
    return tuple(dict.fromkeys(normalized))


def parse_excluded_package_names(value: str) -> tuple[str, ...]:
    """解析逗号或空白分隔的排除列表；空值表示不排除。"""
    return tuple(dict.fromkeys(_names(value.replace(",", " ").split())))


def resolve(package_names: Iterable[str], architecture: str, *,
            load: Callable[[str], Package], excluded: tuple[str, ...] = (),
            build_only: bool = False) -> tuple[PackagePlan, dict[str, tuple[str, ...]]]:
    """Walk required edges once per role, retaining the caller's order.

    A dependency first seen as a build tool may later be requested as a
    runtime package. Visit its runtime edges only on that second path. This
    also lets a standalone initramfs build BusyBox without base-layout.
    """
    metadata: dict[str, Package] = {}
    _names(excluded)
    visiting: list[str] = []
    blockers: dict[tuple[str, bool], frozenset[str]] = {}
    builds: dict[str, Package] = {}
    installs: dict[str, Package] = {}

    def visit(name: str, install: bool) -> frozenset[str]:
        if name in excluded:
            return frozenset((name,))
        key = (name, install)
        if key in blockers:
            return blockers[key]
        if name in visiting:
            cycle = " -> ".join([*visiting, name])
            raise UserlandError(f"package dependency cycle: {cycle}")
        if name not in metadata:
            metadata[name] = load(name)
        package = metadata[name]
        if architecture not in package.architectures:
            raise UserlandError(f"package {name} does not support {architecture}")
        visiting.append(name)
        reasons: set[str] = set()
        if install:
            for dependency in package.dependencies:
                reasons.update(visit(dependency, True))
        for dependency in package.build_dependencies:
            reasons.update(visit(dependency, False))
        visiting.pop()
        if not reasons:
            builds[name] = package
            if install:
                installs[name] = package
        blockers[key] = frozenset(reasons)
        return blockers[key]

    skipped = {}
    for name in _names(package_names):
        reasons = visit(name, not build_only)
        if reasons:
            skipped[name] = tuple(sorted(reasons))
    return PackagePlan(tuple(builds.values()), tuple(installs.values())), skipped
