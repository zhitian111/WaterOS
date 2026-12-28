"""Shared configuration and filesystem operations for the package builder."""

import shutil
import tomllib
from pathlib import Path


class UserlandError(RuntimeError):
    """A deterministic configuration, build or image composition error."""


def load_toml(path: Path) -> dict:
    try:
        with path.open("rb") as source:
            return tomllib.load(source)
    except (OSError, tomllib.TOMLDecodeError) as error:
        raise UserlandError(f"cannot read {path}: {error}") from error


def remove(path: Path) -> None:
    if path.is_symlink() or path.is_file():
        path.unlink()
    elif path.exists():
        shutil.rmtree(path)
