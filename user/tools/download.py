"""Fetch pinned inputs and prepare isolated, patched source trees for package recipes."""

import hashlib
import http.client
import os
import re
import shutil
import tarfile
import tempfile
import urllib.request
from collections.abc import Callable, Mapping
from dataclasses import dataclass
from pathlib import Path, PurePosixPath

from .packaging_core.cache import apply_patches


def sha256(path: Path) -> str:
    with path.open("rb") as source:
        return hashlib.file_digest(source, "sha256").hexdigest()


def fetch(url: str, path: Path, expected: str, *,
          checksum: Callable[[Path], str] = sha256,
          before_download: Callable[[], None] | None = None) -> Path:
    """Validate each cache hit. Run any license gate only before a real download."""
    cached = checksum(path) if path.is_file() else None
    if cached == expected:
        return path

    if os.environ.get("WOS_OFFLINE") == "1":
        reason = "missing" if cached is None else f"checksum mismatch (got {cached})"
        raise RuntimeError(
            f"WOS_OFFLINE=1: {reason} for {path}. Expected {expected} from {url}"
        )
    if before_download is not None:
        before_download()

    path.parent.mkdir(parents=True, exist_ok=True)
    print(f"[download] {url}", flush=True)
    # RV and LA builds can fetch the same input concurrently. Keep partial files
    # private and on the destination filesystem until the complete digest matches.
    with tempfile.TemporaryDirectory(dir=path.parent, prefix=".download-") as directory:
        temporary = Path(directory) / path.name
        request = urllib.request.Request(url, headers={"User-Agent": "WaterOS-userland/1"})
        try:
            with urllib.request.urlopen(request, timeout=60) as response, temporary.open("wb") as output:
                shutil.copyfileobj(response, output, 1024 * 1024)
        except (OSError, http.client.HTTPException) as error:
            raise RuntimeError(f"cannot download {url}: {error}") from error
        actual = checksum(temporary)
        if actual != expected:
            raise RuntimeError(f"checksum mismatch for {url}: expected {expected}, got {actual}")
        temporary.replace(path)
    return path


@dataclass(frozen=True)
class Source:
    """A SHA-256 pinned package input. Keep cache names stable across recipe updates."""

    name: str
    url: str
    sha256: str

    def __post_init__(self) -> None:
        if not self.name or Path(self.name).name != self.name or self.name == "..":
            raise ValueError(f"cache filename must be a single component: {self.name!r}")
        if not re.fullmatch(r"[0-9a-f]{64}", self.sha256):
            raise ValueError(f"invalid SHA-256 for {self.name}")

    def fetch(self, downloads: Path) -> Path:
        return fetch(self.url, downloads / self.name, self.sha256)


def unpack(archive: Path, destination: Path) -> Path:
    """Unpack a single-root source tarball into a fresh private directory."""
    destination.mkdir(parents=True)
    with tarfile.open(archive) as bundle:
        roots = set()
        for member in bundle.getmembers():
            path = PurePosixPath(member.name)
            if path.is_absolute() or ".." in path.parts or member.isdev() or member.isfifo():
                raise RuntimeError(f"unsafe archive member: {member.name!r}")
            if path.parts:
                roots.add(path.parts[0])
        if len(roots) != 1:
            raise RuntimeError(f"{archive.name} must have one top-level directory")
        # Also check link targets and permissions when writing each member.
        bundle.extractall(destination, filter="data")
    root = destination / roots.pop()
    if root.is_symlink() or not root.is_dir():
        raise RuntimeError(f"{archive.name} has no real source directory")
    return root


def prepare_sources(context: dict, downloads: Path,
                    sources: Mapping[str, Source]) -> dict[str, Path]:
    """Verify all archives first, then apply patches/<source>/*.patch in each tree."""
    pins = {}
    for key, source in sources.items():
        if not re.fullmatch(r"[A-Za-z0-9][A-Za-z0-9._+-]*", key):
            raise ValueError(f"invalid source directory: {key!r}")
        if pins.setdefault(source.name, source.sha256) != source.sha256:
            raise ValueError(f"conflicting checksums for cache file: {source.name}")
    archives = {key: source.fetch(downloads) for key, source in sources.items()}
    work = Path(context["work_dir"]) / "sources"
    patches = Path(context["package_dir"]) / "patches"
    trees = {}
    for key, archive in archives.items():
        tree = unpack(archive, work / key)
        apply_patches(tree, patches / key)
        trees[key] = tree
    return trees
