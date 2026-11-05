"""Helpers for connector cache directories that contain private data."""

from __future__ import annotations

import stat
from pathlib import Path


def prepare_private_cache_directory(path: Path, provider: str) -> None:
    """Create a private directory, rejecting observed symlink components.

    Path-based checks do not prevent concurrent filesystem mutation races.
    """
    label = f"{provider} cache directory"
    reject_symlink_components(path, label)
    path.mkdir(mode=0o700, parents=True, exist_ok=True)
    current = path
    while True:
        try:
            metadata = current.lstat()
        except FileNotFoundError as error:
            raise RuntimeError(f"{label} does not exist: {current}") from error
        if stat.S_ISLNK(metadata.st_mode):
            raise RuntimeError(f"{label} must not contain a symlink: {current}")
        if not stat.S_ISDIR(metadata.st_mode):
            raise RuntimeError(f"{provider} cache path is not a directory: {current}")
        if current == current.parent:
            break
        current = current.parent
    path.chmod(0o700)


def reject_symlink_components(path: Path, label: str) -> None:
    """Reject existing symlinks along a path while allowing missing components."""
    current = path
    while True:
        try:
            metadata = current.lstat()
        except FileNotFoundError:
            if current == current.parent:
                return
            current = current.parent
            continue
        if stat.S_ISLNK(metadata.st_mode):
            raise RuntimeError(f"{label} must not contain a symlink: {current}")
        if current == current.parent:
            return
        current = current.parent
