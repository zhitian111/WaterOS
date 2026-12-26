"""Constrain optional default-feature edits to the selected, local Cargo manifests."""
from __future__ import annotations

import json
import re
import shutil
import tomllib
from pathlib import Path

from .feature_tools import build_index, discover_manifests, selected_packages, selectable_api_impl_features

BACKUP_SUFFIX = ".wosbak"


def _with_defaults(source: str, choices: set[str]) -> str:
    """Replace the default array without reformatting other keys or dropping comments."""
    lines = source.splitlines(keepends=True)
    header = next((i for i, line in enumerate(lines) if line.partition("#")[0].strip() == "[features]"), None)
    if header is None:
        raise ValueError("找不到 [features] 段")
    expected = tomllib.loads(source)
    values = json.dumps(sorted(choices))
    for start in range(header + 1, len(lines)):
        clean = lines[start].partition("#")[0]
        if clean.lstrip().startswith("["):
            break
        match = re.match(r"^(\s*default\s*=\s*)\[", clean)
        if match:
            end = start
            while "]" not in lines[end].partition("#")[0]:
                end += 1
            suffix = lines[end].split("]", 1)[1]
            lines[start:end + 1] = [match[1] + values + suffix]
            break
    if "default" not in expected["features"]:
        lines.insert(header + 1, "    default = " + values + "\n")
    result = "".join(lines)
    expected["features"]["default"] = sorted(choices)
    if tomllib.loads(result) != expected:
        raise ValueError("无法安全替换 [features].default")
    return result


def _editable(root: Path, path: Path) -> bool:
    return not path.is_symlink() and (path == root / "Cargo.toml" or path.is_relative_to(root / "components"))


def apply(root: Path, config: Path) -> int:
    """Validate every selection and compute all edits before backing up any manifest."""
    crates, paths = build_index(discover_manifests(root))
    selected = selected_packages(config, crates)
    edits = {}
    for name, choices in selected.items():
        if not choices:
            continue
        path = paths[name]
        if not _editable(root, path):
            raise SystemExit(f"不修改第三方或链接的清单 {path}")
        crate = crates[name]
        old = set(crate.features.get("default", ()))
        if path != root / "Cargo.toml":
            # The component selection only lists API and implementation switches.
            # Preserve all other default entries, including dependency edges.
            choices = choices | (old - set(selectable_api_impl_features(crate)))
        if choices == old:
            continue
        try:
            edits[path] = _with_defaults(path.read_text(encoding="utf-8"), choices)
        except ValueError as error:
            raise SystemExit(f"{path}: {error}") from error

    for path in edits:
        backup = path.with_name(path.name + BACKUP_SUFFIX)
        if not backup.exists():
            shutil.copy2(path, backup)
    for path, content in edits.items():
        path.write_text(content, encoding="utf-8")
    return len(edits)


def revert(root: Path) -> int:
    """Consume saved originals. Recovery does not depend on a valid config.conf."""
    count = 0
    for path in discover_manifests(root):
        backup = path.with_name(path.name + BACKUP_SUFFIX)
        if _editable(root, path) and backup.is_file() and not backup.is_symlink():
            backup.replace(path)
            count += 1
    return count
