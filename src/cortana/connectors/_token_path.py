"""Shared validation for provider token files."""

from __future__ import annotations

import os
import stat
from pathlib import Path

from ._secure_fs import symlink_component

MAX_TOKEN_FILE_BYTES = 64 * 1024


def validate_token_file_path(path: Path, provider: str, max_bytes: int) -> Path:
    """Validate a provider token path while retaining provider-specific errors."""
    return validate_private_file_path(path, f"{provider} token", max_bytes)


def validate_private_file_path(path: Path, label: str, max_bytes: int) -> Path:
    """Require an absolute, owner-only, bounded regular file with no symlinks on its path."""
    path = path.expanduser()
    if not path.is_absolute():
        raise RuntimeError(f"{label} path must be absolute")
    try:
        linked = symlink_component(path)
    except OSError as error:
        raise RuntimeError(f"{label} path could not be inspected: {path}") from error
    if linked is not None:
        raise RuntimeError(f"{label} path component must not be a symlink: {linked}")
    try:
        metadata = path.lstat()
    except FileNotFoundError as error:
        raise RuntimeError(f"{label} file does not exist: {path}") from error
    if not stat.S_ISREG(metadata.st_mode):
        raise RuntimeError(f"{label} path is not a regular file: {path}")
    if os.name == "posix" and stat.S_IMODE(metadata.st_mode) & 0o077:
        raise RuntimeError(f"{label} file must be owner-only (mode 600): {path}")
    if metadata.st_size > max_bytes:
        raise RuntimeError(f"{label} file exceeds {max_bytes} bytes: {path}")
    return path
