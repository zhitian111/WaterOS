#!/usr/bin/env python3
"""Parse Cargo manifests and WaterOS configuration trees without activating optional defaults."""
from __future__ import annotations

import json
import os
import re
import sys
import tomllib
from collections import defaultdict
from collections.abc import Iterable, Iterator
from dataclasses import dataclass
from pathlib import Path


@dataclass(frozen=True)
class Dep:
    dep_name: str
    package: str
    path: str | None
    defaults: bool = True
    features: tuple[str, ...] = ()
    optional: bool = False


@dataclass
class Crate:
    package: str
    manifest_path: str
    deps: list[Dep]
    features: dict[str, list[str]]


def load_crate(manifest_path: Path) -> Crate | None:
    """Read the manifest itself. A virtual workspace has no package."""
    try:
        source = tomllib.loads(manifest_path.read_text(encoding="utf-8"))
    except (OSError, tomllib.TOMLDecodeError) as error:
        raise SystemExit(f"{manifest_path}: {error}") from error
    name = source.get("package", {}).get("name")
    if not name:
        return None
    deps = []
    for alias, spec in source.get("dependencies", {}).items():
        if isinstance(spec, dict):
            deps.append(Dep(alias, spec.get("package", alias), spec.get("path"),
                            spec.get("default-features", True), tuple(spec.get("features", ())),
                            spec.get("optional", False)))
        else:
            deps.append(Dep(alias, alias, None))
    return Crate(name, str(manifest_path), deps, source.get("features", {}))


def discover_manifests(root: Path) -> list[Path]:
    manifests = []
    for directory, subdirs, files in os.walk(root):
        subdirs[:] = [d for d in subdirs if d not in {"target", ".cargo-default-features-backup"}]
        if "Cargo.toml" in files:
            manifests.append(Path(directory) / "Cargo.toml")
    return sorted(manifests)


def build_index(manifests: Iterable[Path]) -> tuple[dict[str, Crate], dict[str, Path]]:
    crates = {}
    paths = {}
    for path in manifests:
        crate = load_crate(path)
        if crate is None:
            continue
        if crate.package in crates:
            raise SystemExit(f"重复的本地 package {crate.package}: {paths[crate.package]} / {path}")
        crates[crate.package] = crate
        paths[crate.package] = path
    return crates, paths


_API_IMPL_RE = re.compile(r"(?:^|[-_])(api|impl)(?:$|[-_])", re.IGNORECASE)


def is_api_or_impl_package(package: str) -> bool:
    return _API_IMPL_RE.search(package) is not None


def default_enabled(crate: Crate) -> set[str]:
    return set(crate.features.get("default", ()))


def selectable_api_impl_features(crate: Crate) -> list[str]:
    return sorted(name for name in crate.features if _API_IMPL_RE.search(name))


def local_dep_packages(crate: Crate, crates: dict[str, Crate]) -> list[str]:
    return sorted({dep.package for dep in crate.deps if dep.path and dep.package in crates})


def feature_tree_lines(root: Path, crates: dict[str, Crate]) -> Iterator[str]:
    """Render declared edges and defaults once per package, in stable order."""
    for name, crate in sorted(crates.items()):
        yield f"{name}  ({os.path.relpath(crate.manifest_path, root)})"
        defaults = default_enabled(crate)
        for dep in sorted(crate.deps, key=lambda item: item.dep_name):
            if dep.path and dep.package in crates:
                features = (["default"] if dep.defaults else []) + list(dep.features)
                marker = f" [{', '.join(features)}]" if features else ""
                suffix = "?" if dep.optional else ""
                yield f"  > {dep.dep_name}{suffix} = {dep.package}{marker}"
        if not crate.features:
            yield "  (no [features])"
        for key in sorted(crate.features, key=lambda k: (k != "default", k)):
            marker = " [default]" if key == "default" or key in defaults else ""
            yield f"  - {key}{marker}"
            for edge in crate.features[key]:
                yield f"    - {edge}"
        yield ""


def config_items(config_path: Path) -> Iterator[tuple[tuple[str, ...], str | None]]:
    """Yield package headers and assignments, including empty packages and repeated paths."""
    stack: list[tuple[int, str]] = []
    for number, raw in enumerate(config_path.read_text(encoding="utf-8").splitlines(), 1):
        text = raw.partition("#")[0].rstrip()
        if not text:
            continue
        value = text.lstrip()
        indent = len(text) - len(value)
        while stack and stack[-1][0] >= indent:
            stack.pop()
        if value.endswith(":") and value[:-1] and not any(c.isspace() for c in value):
            stack.append((indent, value[:-1]))
            yield tuple(name for _, name in stack), None
        elif stack and not any(c.isspace() for c in value):
            yield tuple(name for _, name in stack), value
        else:
            raise SystemExit(f"{config_path}:{number}: 无效配置行 {text!r}")


def parse_config_tree_enabled(config_path: Path) -> dict[str, set[str]]:
    enabled: dict[str, set[str]] = {}
    for path, value in config_items(config_path):
        features = enabled.setdefault(path[-1], set())
        if value is not None:
            features.add(value)
    return enabled


def selected_packages(config_path: Path, crates: dict[str, Crate]) -> dict[str, set[str]]:
    """Reject stale choices before writing defaults or calling Cargo."""
    enabled = parse_config_tree_enabled(config_path)
    for pkg, features in enabled.items():
        if not features:
            continue
        if pkg not in crates:
            raise SystemExit(f"{config_path}: 未知 package {pkg}")
        unknown = features - crates[pkg].features.keys()
        if unknown or "default" in features:
            raise SystemExit(f"{config_path}: {pkg} 未知或递归的 feature {sorted(unknown or {'default'})}")
    return enabled


def root_features(
    root: str, enabled: dict[str, set[str]], crates: dict[str, Crate]
) -> set[str]:
    """Use explicit choices only. A child cannot select every board that re-exports it."""
    if root not in crates:
        raise SystemExit(f"未找到根 package {root}")
    direct = {dep.package: dep.dep_name for dep in crates[root].deps}
    parents: dict[tuple[str, str], set[tuple[str, str]]] = defaultdict(set)
    for pkg, crate in crates.items():
        aliases = {dep.dep_name: dep.package for dep in crate.deps}
        for name, edges in crate.features.items():
            if name == "default":
                continue
            for edge in edges:
                alias, sep, feature = edge.partition("/")
                # A weak dependency feature (dep?/feature) cannot turn its dependency on.
                if sep and alias in aliases:
                    parents[(aliases[alias], feature)].add((pkg, name))

    def candidates(package: str, feature: str) -> set[str]:
        pending = [(package, feature)]
        seen = set()
        result = set()
        while pending:
            pkg, name = pending.pop()
            if (pkg, name) in seen:
                continue
            seen.add((pkg, name))
            if pkg == root:
                result.add(name)
            elif pkg in direct:
                result.add(f"{direct[pkg]}/{name}")
            else:
                pending.extend(parents.get((pkg, name), ()))
        return result

    flags = set()
    for pkg, names in enabled.items():
        for name in sorted(names):
            choices = candidates(pkg, name)
            if len(choices) != 1:
                raise SystemExit(f"{pkg}/{name} 没有唯一的上游入口 {sorted(choices)}，请显式选择上层 feature")
            flags.update(choices)
    return flags


def configured_features(root: Path, config: Path, package: str = "") -> list[str]:
    crates, _ = build_index(discover_manifests(root))
    if not package:
        crate = load_crate(root / "Cargo.toml")
        if not crate:
            raise SystemExit(f"{root}/Cargo.toml 缺少 package")
        package = crate.package
    return sorted(root_features(package, selected_packages(config, crates), crates))


def print_json_summary(root: Path) -> dict:
    manifests = discover_manifests(root)
    crates, _ = build_index(manifests)
    return {"root": str(root), "manifests": [str(m) for m in manifests], "packages": sorted(crates)}


if __name__ == "__main__" and sys.argv[1:2] == ["--summary"]:
    print(json.dumps(print_json_summary(Path(sys.argv[2]) if len(sys.argv) > 2 else Path(".")),
                     ensure_ascii=False, indent=2))
