"""Helpers for connector cache directories that contain private data."""

from __future__ import annotations

import os
import sqlite3
import stat
import tempfile
from contextlib import nullcontext
from pathlib import Path

from ._secure_fs import symlink_component


def prepare_private_cache_directory(path: Path, provider: str) -> None:
    """Create a private directory, rejecting observed symlink components.

    Path-based checks do not prevent concurrent filesystem mutation races.
    """
    label = f"{provider} cache directory"
    reject_symlink_components(path, label)
    path.mkdir(mode=0o700, parents=True, exist_ok=True)
    # Re-check after creation: a component may have been swapped meanwhile.
    reject_symlink_components(path, label)
    if not stat.S_ISDIR(path.lstat().st_mode):
        raise RuntimeError(f"{provider} cache path is not a directory: {path}")
    restrict_private_path(path, directory=True)


def restrict_private_path(path: Path, *, directory: bool = False) -> None:
    if os.name == "nt":
        from ._windows_permissions import restrict_to_current_user

        restrict_to_current_user(path, directory=directory)
    else:
        path.chmod(0o700 if directory else 0o600)


def write_private_text(path: Path, body: str, *, prefix: str) -> None:
    """Publish a private text file atomically on the same volume."""
    parent = path.parent
    staging = (
        tempfile.TemporaryDirectory(dir=parent) if os.name == "nt" else nullcontext(str(parent))
    )
    temporary: Path | None = None
    try:
        with staging as staging_path:
            if os.name == "nt":
                restrict_private_path(Path(staging_path), directory=True)
            with tempfile.NamedTemporaryFile(
                mode="w", encoding="utf-8", dir=staging_path, prefix=prefix, delete=False
            ) as output:
                temporary = Path(output.name)
                if os.name == "nt":
                    restrict_private_path(temporary)
                else:
                    os.fchmod(output.fileno(), 0o600)
                output.write(body)
                output.flush()
                os.fsync(output.fileno())
            os.replace(temporary, path)
    finally:
        if temporary is not None:
            temporary.unlink(missing_ok=True)


def reject_symlink_components(path: Path, label: str) -> None:
    """Reject existing symlinks along a path while allowing missing components."""
    linked = symlink_component(path)
    if linked is not None:
        raise RuntimeError(f"{label} must not contain a symlink: {linked}")


def open_private_database(
    path: Path, provider: str, *, durable: bool = False
) -> sqlite3.Connection:
    """Open an owner-only SQLite cache inside a private, symlink-free directory.

    ``durable`` keeps a disk rollback journal with full syncs for caches that
    hold a transaction across network I/O; others use an in-memory journal.
    """
    prepare_private_cache_directory(path.parent, provider)
    if path.is_symlink():
        raise RuntimeError(f"{provider} cache path must not be a symlink: {path}")
    flags = os.O_CREAT | os.O_RDWR | getattr(os, "O_CLOEXEC", 0) | getattr(os, "O_NOFOLLOW", 0)
    descriptor = os.open(path, flags, 0o600)
    try:
        if os.name == "nt":
            restrict_private_path(path)
        else:
            os.fchmod(descriptor, 0o600)
    finally:
        os.close(descriptor)
    connection = sqlite3.connect(path)
    if durable:
        connection.execute("PRAGMA journal_mode=DELETE")
        connection.execute("PRAGMA synchronous=FULL")
    else:
        connection.execute("PRAGMA journal_mode=MEMORY")
        connection.execute("PRAGMA synchronous=NORMAL")
    return connection
