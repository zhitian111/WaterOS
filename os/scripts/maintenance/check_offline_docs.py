#!/usr/bin/env python3
"""Validate the offline-development documentation without external packages.

The checker deliberately verifies objective structure only: required manuals,
crate-local README coverage, fences, local links, AI source references and smoke case names.
The optional content audit applies conservative offline-maintenance heuristics;
it still does not claim that prose is semantically correct, so reviewers must
compare descriptions with source code.
"""

from __future__ import annotations

import argparse
import os
import re
import sys
from collections.abc import Iterator
from dataclasses import dataclass
from pathlib import Path


OS_ROOT = Path(__file__).resolve().parents[2]
REPOSITORY_ROOT = OS_ROOT.parent
COMPONENTS = OS_ROOT / "components"
OFFLINE_DOCS = REPOSITORY_ROOT / "docs" / "offline-development"

GUIDES = REPOSITORY_ROOT / "docs"
AGENT_INDEX = GUIDES / "agents/README.md"
SMOKE_INDEX = GUIDES / "workflows/kernel-design.md"
SMOKE_CASES = OS_ROOT / "scripts/testing/kernel_design"
MAINTENANCE_DOCS = (
    OS_ROOT / "AGENTS.md", AGENT_INDEX, SMOKE_INDEX, GUIDES / "decisions/README.md",
    GUIDES / "tasks/kernel-design/maintenance.md", GUIDES / "workflows/host-tests.md",
)

README_NAMES = ("README.md", "readme.md", "Readme.md")
REQUIRED_OFFLINE_DOCS = (
    "README.md",
    "adding-a-syscall.md",
    "architecture-and-call-chains.md",
    "boot-and-bringup.md",
    "component-change-checklists.md",
    "console-tty-klog-debug-gui.md",
    "data-structure-lifetimes.md",
    "debugging-and-regression.md",
    "device-storage-network-runtime.md",
    "feature-cookbook.md",
    "rust-patterns.md",
    "source-navigation-index.md",
    "testing-playbook.md",
)
REQUIRED_COMPONENTS = (
    "wateros-base",
    "wateros-cred",
    "wateros-debug",
    "wateros-driver",
    "wateros-fs",
    "wateros-gui",
    "wateros-ipc",
    "wateros-klog",
    "wateros-mm",
    "wateros-network",
    "wateros-platform",
    "wateros-runtime",
    "wateros-syscall",
    "wateros-task",
    "wateros-tty",
    "wateros-utils",
    "wateros-vfs",
)

# Markdown inline links. Images use the same target syntax and are checked too.
LINK_RE = re.compile(r"!?\[[^\]]*\]\(([^)]+)\)")
FENCE_RE = re.compile(r"^\s*(```|~~~)")

# A crate manual intended for offline repair should cover all of these ideas.
# Each tuple contains Chinese/English spellings accepted for one concept.  This
# is intentionally a conservative heuristic, not a prose style requirement.
CONTENT_CONCEPTS = (
    ("调用", "流程", "入口", "->", "→", "flow"),
    ("锁", "并发", "所有权", "生命周期", "lock", "lifetime", "smp"),
    ("错误", "失败", "限制", "风险", "error", "failure"),
    ("回归", "测试", "验证", "self_test", "cargo check", "make check"),
)
MIN_CRATE_README_NONSPACE_CHARS = 240


@dataclass(frozen=True)
class Issue:
    path: Path
    message: str


def display(path: Path) -> str:
    try:
        return str(path.relative_to(OS_ROOT))
    except ValueError:
        return str(path)


def local_readme(directory: Path) -> Path | None:
    return next((directory / name for name in README_NAMES if (directory / name).is_file()), None)


def component_files(names: tuple[str, ...]) -> Iterator[Path]:
    """Inspect source crates only. Cargo may unpack a second crate tree in target/package."""
    for directory, subdirs, files in os.walk(COMPONENTS):
        if "target" in subdirs:
            subdirs.remove("target")
        for filename in files:
            if filename in names:
                yield Path(directory) / filename


def markdown_files() -> list[Path]:
    paths = set(component_files(README_NAMES))
    paths.update(MAINTENANCE_DOCS)
    for section in ("prompts", "tasks"):
        paths.update((AGENT_INDEX.parent / section).glob("*.md"))
    if OFFLINE_DOCS.is_dir():
        paths.update(OFFLINE_DOCS.rglob("*.md"))
    return sorted(paths)


def link_target(raw: str) -> str:
    """Return the path part of a Markdown target, omitting an optional title."""
    value = raw.strip()
    if value.startswith("<") and ">" in value:
        return value[1 : value.index(">")]
    # Repository documentation does not use whitespace inside unescaped paths;
    # the remainder, if present, is a Markdown title.
    return value.split(maxsplit=1)[0] if value else ""


def check_crate_content(path: Path, issues: list[Issue]) -> None:
    try:
        text = path.read_text(encoding="utf-8")
    except (OSError, UnicodeError):
        # check_markdown reports the detailed read failure later.
        return
    folded = text.casefold()
    nonspace = len(re.sub(r"\s+", "", text))
    if nonspace < MIN_CRATE_README_NONSPACE_CHARS:
        issues.append(
            Issue(
                path,
                "content audit: crate README is too short for offline maintenance "
                f"({nonspace} < {MIN_CRATE_README_NONSPACE_CHARS} non-space characters)",
            )
        )
    if not re.search(r"^#\s+\S", text, flags=re.MULTILINE):
        issues.append(Issue(path, "content audit: missing level-1 title"))
    for alternatives in CONTENT_CONCEPTS:
        if not any(keyword.casefold() in folded for keyword in alternatives):
            issues.append(
                Issue(
                    path,
                    "content audit: missing concept group " + "/".join(alternatives),
                )
            )


def check_required_layout(issues: list[Issue], content_audit: bool) -> tuple[int, int]:
    for name in REQUIRED_OFFLINE_DOCS:
        path = OFFLINE_DOCS / name
        if not path.is_file():
            issues.append(Issue(path, "required offline manual is missing"))

    for name in REQUIRED_COMPONENTS:
        directory = COMPONENTS / name
        if not directory.is_dir():
            issues.append(Issue(directory, "required component directory is missing"))
        elif local_readme(directory) is None:
            issues.append(Issue(directory, "required component overview README is missing"))

    crates = sorted(component_files(("Cargo.toml",)))
    documented = 0
    for manifest in crates:
        readme = local_readme(manifest.parent)
        if readme is None:
            issues.append(Issue(manifest.parent, "component crate has no local README"))
        else:
            documented += 1
            if content_audit:
                check_crate_content(readme, issues)
    return len(crates), documented


# These two indexes use links labelled with an exact identifier. Keep ordinary
# prose and historical documents outside this deliberately narrow convention.
ENTRY_RE = re.compile(r"\[`([A-Za-z_]\w*)`\]\(([^)]+)\)")


def check_index(path: Path, text: str, issues: list[Issue]) -> None:
    entries = [(name, (path.parent / target).resolve())
               for name, target in ENTRY_RE.findall(text)]
    if path == SMOKE_INDEX:
        cases = {source.stem: source.resolve() for source in SMOKE_CASES.glob("*.c")}
        actual = [(name, target) for name, target in entries if target.suffix == ".c"]
        if not cases or sorted(actual) != sorted(cases.items()):
            issues.append(Issue(path, f"expected one link per smoke case: {sorted(cases)}"))
    if path == AGENT_INDEX:
        symbols = [(name, target) for name, target in entries if target.suffix == ".rs"]
        if not symbols:
            issues.append(Issue(path, "missing Rust entry points"))
        for name, target in symbols:
            if not target.is_file() or not target.is_relative_to(OS_ROOT):
                issues.append(Issue(path, f"invalid Rust path for {name}: {target}"))
                continue
            decl = rf"(?m)^\s*(?:pub(?:\([^)]*\))?\s+)?(?:unsafe\s+)?(?:fn|struct|enum|trait|type)\s+{name}\b"
            if not re.search(decl, target.read_text(encoding="utf-8")):
                issues.append(Issue(path, f"missing declaration {name} in {display(target)}"))


def check_markdown(path: Path, issues: list[Issue]) -> None:
    try:
        text = path.read_text(encoding="utf-8")
    except (OSError, UnicodeError) as error:
        issues.append(Issue(path, f"cannot read UTF-8 Markdown: {error}"))
        return

    if path in (AGENT_INDEX, SMOKE_INDEX):
        check_index(path, text, issues)
    fences = {"```": 0, "~~~": 0}
    for line in text.splitlines():
        match = FENCE_RE.match(line)
        if match:
            fences[match.group(1)] += 1
    for marker, count in fences.items():
        if count % 2:
            issues.append(Issue(path, f"unbalanced {marker} fenced blocks ({count} markers)"))

    for match in LINK_RE.finditer(text):
        target = link_target(match.group(1))
        if not target or target.startswith("#"):
            continue
        lower = target.lower()
        if "://" in target or lower.startswith(("mailto:", "data:", "app:")):
            continue
        target = target.split("#", 1)[0]
        if not target:
            continue
        resolved = (path.parent / target).resolve()
        if not resolved.exists():
            issues.append(Issue(path, f"broken local link: {target}"))


def parse_args() -> argparse.Namespace:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--quiet",
        action="store_true",
        help="print only failures (the exit status still reports success/failure)",
    )
    parser.add_argument(
        "--content-audit",
        action="store_true",
        help=(
            "also require every crate README to cover flow, concurrency/lifetime, "
            "failure boundaries, and regression testing"
        ),
    )
    return parser.parse_args()


def main() -> int:
    args = parse_args()
    issues: list[Issue] = []
    crate_count, documented_count = check_required_layout(issues, args.content_audit)
    markdown = markdown_files()
    for path in markdown:
        check_markdown(path, issues)

    if issues:
        for issue in issues:
            print(f"DOC-ERROR {display(issue.path)}: {issue.message}", file=sys.stderr)
        print(
            f"offline docs FAILED: issues={len(issues)} crates={documented_count}/{crate_count} "
            f"markdown={len(markdown)}",
            file=sys.stderr,
        )
        return 1

    if not args.quiet:
        print(
            f"offline docs OK: crates={documented_count}/{crate_count} "
            f"markdown={len(markdown)} links/fences/indexes=valid"
            + (" content-audit=valid" if args.content_audit else "")
        )
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
