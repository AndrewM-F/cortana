"""Race-resistant reads from a directory tree that another process may modify.

Path checks followed by a path-based open leave a gap in which an entry can be
replaced with a symlink, a FIFO, or a different file. This module closes that
gap where the platform allows it:

* On POSIX systems that support ``dir_fd`` and ``O_NOFOLLOW`` every directory
  is opened without following a final symlink, and every child is opened
  relative to that directory's descriptor. Replacing a directory or a file
  after it was opened cannot redirect later reads, because they use the
  already-open descriptors. Files are opened non-blocking and without a
  controlling terminal, then verified as regular files with ``fstat`` on the
  descriptor that will be read, so a FIFO or device can never block or be read.
* Elsewhere (Windows) a descriptor-relative open does not exist. Children are
  opened by path and the opened handle is compared with a pre-open ``lstat``
  and re-checked as a regular, non-reparse file. Replacing a file between the
  check and the open is detected and rejected; replacing a parent directory is
  not fenced on those platforms.

Errors are raised as the narrow exceptions below so callers choose their own
user-facing messages.
"""

from __future__ import annotations

import errno
import os
import stat
import sys
from pathlib import Path

DESCRIPTOR_RELATIVE = (
    os.name == "posix"
    and os.open in os.supports_dir_fd
    and os.lstat in os.supports_dir_fd
    and os.listdir in os.supports_fd
    and hasattr(os, "O_NOFOLLOW")
    and hasattr(os, "O_DIRECTORY")
)

_FILE_ATTRIBUTE_REPARSE_POINT = 0x400
_SYMLINK_ERRNOS = {errno.ELOOP, getattr(errno, "EMLINK", errno.ELOOP)}


class SymlinkRejected(OSError):
    """The entry is, or was replaced by, a symbolic link or reparse point."""


class NotRegular(OSError):
    """The entry exists but is not a regular file."""


class NotDirectory(OSError):
    """The entry exists but is not a directory."""


class Replaced(OSError):
    """The entry changed identity while it was being opened."""


def _is_link_like(metadata: os.stat_result) -> bool:
    if stat.S_ISLNK(metadata.st_mode):
        return True
    attributes = getattr(metadata, "st_file_attributes", 0)
    return bool(attributes & _FILE_ATTRIBUTE_REPARSE_POINT)


def _base_flags() -> int:
    flags = os.O_RDONLY | getattr(os, "O_CLOEXEC", 0) | getattr(os, "O_BINARY", 0)
    return flags | getattr(os, "O_NOCTTY", 0)


class Directory:
    """An opened directory whose children are resolved relative to it."""

    def __init__(self, path: Path, descriptor: int | None) -> None:
        self.path = path
        self._descriptor = descriptor
        self._path_mode = descriptor is None

    @classmethod
    def open_root(cls, path: Path) -> Directory:
        """Open ``path`` without following a final symlink."""
        if DESCRIPTOR_RELATIVE:
            return cls(path, _open_directory(os.fspath(path), None))
        metadata = os.lstat(path)
        if _is_link_like(metadata):
            raise SymlinkRejected(errno.ELOOP, "symbolic link", os.fspath(path))
        if not stat.S_ISDIR(metadata.st_mode):
            raise NotDirectory(errno.ENOTDIR, "not a directory", os.fspath(path))
        return cls(path, None)

    def open_directory(self, name: str) -> Directory:
        if not self._path_mode:
            return Directory(self.path / name, _open_directory(name, self._require_descriptor()))
        child = self.path / name
        metadata = os.lstat(child)
        if _is_link_like(metadata):
            raise SymlinkRejected(errno.ELOOP, "symbolic link", os.fspath(child))
        if not stat.S_ISDIR(metadata.st_mode):
            raise NotDirectory(errno.ENOTDIR, "not a directory", os.fspath(child))
        return Directory(child, None)

    def open_file(self, name: str) -> int:
        """Return a read-only descriptor for a verified regular file."""
        child = self.path / name
        flags = _base_flags() | getattr(os, "O_NOFOLLOW", 0) | getattr(os, "O_NONBLOCK", 0)
        expected = None
        if self._path_mode:
            expected = os.lstat(child)
            if _is_link_like(expected):
                raise SymlinkRejected(errno.ELOOP, "symbolic link", os.fspath(child))
            if not stat.S_ISREG(expected.st_mode):
                raise NotRegular(errno.EINVAL, "not a regular file", os.fspath(child))
        try:
            if self._path_mode:
                descriptor = os.open(child, flags)
            else:
                descriptor = os.open(name, flags, dir_fd=self._require_descriptor())
        except OSError as error:
            if error.errno in _SYMLINK_ERRNOS:
                raise SymlinkRejected(error.errno, "symbolic link", os.fspath(child)) from error
            raise
        try:
            metadata = os.fstat(descriptor)
            if not stat.S_ISREG(metadata.st_mode):
                raise NotRegular(errno.EINVAL, "not a regular file", os.fspath(child))
            if expected is not None and not os.path.samestat(expected, metadata):
                raise Replaced(errno.ESTALE, "entry was replaced while opening", os.fspath(child))
        except BaseException:
            os.close(descriptor)
            raise
        return descriptor

    def names(self) -> list[str]:
        return os.listdir(self.path if self._path_mode else self._require_descriptor())

    def _require_descriptor(self) -> int:
        if self._descriptor is None:
            raise ValueError("directory is closed")
        return self._descriptor

    def close(self) -> None:
        if self._descriptor is not None:
            descriptor, self._descriptor = self._descriptor, None
            os.close(descriptor)

    def __enter__(self) -> Directory:
        return self

    def __exit__(self, *_exc: object) -> None:
        self.close()


def _open_directory(name: str, dir_fd: int | None) -> int:
    flags = _base_flags() | os.O_DIRECTORY | os.O_NOFOLLOW
    try:
        if dir_fd is None:
            return os.open(name, flags)
        return os.open(name, flags, dir_fd=dir_fd)
    except OSError as error:
        if error.errno in _SYMLINK_ERRNOS:
            raise SymlinkRejected(error.errno, "symbolic link", name) from error
        if error.errno == errno.ENOTDIR and _is_symlink(name, dir_fd):
            # Some platforms report ENOTDIR instead of ELOOP when O_DIRECTORY
            # and O_NOFOLLOW meet a symlink. Inspecting the entry after the
            # failed open only chooses the message; it never grants access.
            raise SymlinkRejected(errno.ELOOP, "symbolic link", name) from error
        raise


def _is_symlink(name: str, dir_fd: int | None) -> bool:
    try:
        if dir_fd is None:
            return stat.S_ISLNK(os.lstat(name).st_mode)
        return stat.S_ISLNK(os.lstat(name, dir_fd=dir_fd).st_mode)
    except OSError:
        return False


def symlink_component(path: Path) -> Path | None:
    """Return the deepest existing symlink along ``path``, or None.

    Missing components are allowed. The macOS system aliases ``/tmp``, ``/var``
    and ``/etc`` are root-owned links and do not count. This is a path check,
    not a fence against concurrent replacement; ``OSError`` other than a missing
    component propagates to the caller.
    """
    current = path
    while True:
        try:
            metadata: os.stat_result | None = current.lstat()
        except FileNotFoundError:
            metadata = None
        if (
            metadata is not None
            and stat.S_ISLNK(metadata.st_mode)
            and not _is_system_alias(current)
        ):
            return current
        parent = current.parent
        if parent == current:
            return None
        current = parent


def _is_system_alias(path: Path) -> bool:
    return sys.platform == "darwin" and path in {Path("/tmp"), Path("/var"), Path("/etc")}
