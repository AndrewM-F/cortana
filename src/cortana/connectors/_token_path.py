"""Shared validation for provider token files."""

from __future__ import annotations

import os
import stat
import sys
from pathlib import Path

MAX_TOKEN_FILE_BYTES = 64 * 1024


def validate_token_file_path(path: Path, provider: str, max_bytes: int) -> Path:
    """Validate a provider token path while retaining provider-specific errors."""
    path = path.expanduser()
    if not path.is_absolute():
        raise RuntimeError(f"{provider} token path must be absolute")
    _reject_symlink_components(path, provider)
    try:
        metadata = path.lstat()
    except FileNotFoundError as error:
        raise RuntimeError(f"{provider} token file does not exist: {path}") from error
    if stat.S_ISLNK(metadata.st_mode):
        raise RuntimeError(f"{provider} token path must not be a symlink: {path}")
    if not stat.S_ISREG(metadata.st_mode):
        raise RuntimeError(f"{provider} token path is not a regular file: {path}")
    if os.name == "posix" and stat.S_IMODE(metadata.st_mode) & 0o077:
        raise RuntimeError(f"{provider} token file must be owner-only (mode 600): {path}")
    if metadata.st_size > max_bytes:
        raise RuntimeError(f"{provider} token file exceeds {max_bytes} bytes: {path}")
    return path


def _reject_symlink_components(path: Path, provider: str) -> None:
    current = path
    while True:
        try:
            metadata = current.lstat()
        except FileNotFoundError:
            metadata = None
        except OSError as error:
            raise RuntimeError(
                f"{provider} token path could not be inspected: {current}"
            ) from error
        if (
            metadata is not None
            and stat.S_ISLNK(metadata.st_mode)
            and not _is_system_alias(current)
        ):
            raise RuntimeError(f"{provider} token path component must not be a symlink: {current}")
        parent = current.parent
        if parent == current:
            break
        current = parent


def _is_system_alias(path: Path) -> bool:
    return sys.platform == "darwin" and path in {Path("/tmp"), Path("/var"), Path("/etc")}
