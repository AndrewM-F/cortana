from __future__ import annotations

import contextlib
import datetime as dt
import json
import os
import sqlite3
import tempfile
from collections.abc import Iterable
from pathlib import Path, PurePath
from urllib.parse import quote

from . import _secure_fs as secure_fs
from .model import Document

MAX_LOG_BYTES = 16 * 1024 * 1024
MAX_DATABASE_BYTES = 1024 * 1024 * 1024
_DATABASE_NAME = "retention.db"
_DATABASE_ATTEMPTS = 3
_COPY_CHUNK = 1024 * 1024


def fetch(
    root: Path, project: str = "buzz", max_documents: int | None = None
) -> Iterable[Document]:
    emitted = 0
    complete = max_documents is None
    with contextlib.ExitStack() as stack:
        try:
            root_dir = stack.enter_context(secure_fs.Directory.open_root(root))
        except secure_fs.SymlinkRejected as error:
            raise RuntimeError(f"Buzz root must not be a symlink: {root}") from error
        except (FileNotFoundError, NotADirectoryError, secure_fs.NotDirectory) as error:
            raise RuntimeError(
                f"Buzz agents directory is missing or not a directory: {root / 'agents'}"
            ) from error
        agents_path = root / "agents"
        try:
            agents = stack.enter_context(root_dir.open_directory("agents"))
        except secure_fs.SymlinkRejected as error:
            raise RuntimeError(
                f"Buzz agents directory must not be a symlink: {agents_path}"
            ) from error
        except (FileNotFoundError, NotADirectoryError, secure_fs.NotDirectory) as error:
            raise RuntimeError(
                f"Buzz agents directory is missing or not a directory: {agents_path}"
            ) from error

        logs_path = agents_path / "logs"
        try:
            logs: secure_fs.Directory | None = stack.enter_context(agents.open_directory("logs"))
        except secure_fs.SymlinkRejected as error:
            raise RuntimeError(f"Buzz logs directory must not be a symlink: {logs_path}") from error
        except (FileNotFoundError, NotADirectoryError, secure_fs.NotDirectory):
            logs = None
        database = _snapshot_database(stack, agents, agents_path / _DATABASE_NAME)
        if complete and database is None:
            raise RuntimeError(
                "Buzz retention database is unavailable; a complete snapshot requires it"
            )
        if complete and logs is None:
            raise RuntimeError(
                "Buzz logs directory is unavailable; a complete snapshot requires it"
            )
        if database is not None:
            for row in database.execute(
                "SELECT kind,pubkey,d_tag,content,created_at,raw_event FROM persona_events"
            ):
                kind, pubkey, tag, content, created_at, raw_event = row
                source_id = ":".join(str(value or "").strip() for value in (kind, pubkey, tag))
                text = str(content or "").strip()
                if not text:
                    continue
                if not all(str(value or "").strip() for value in (kind, pubkey, tag)):
                    raise RuntimeError("Buzz persona has a missing identity")
                try:
                    updated_at = dt.datetime.fromtimestamp(float(created_at), dt.UTC)
                except (OverflowError, TypeError, ValueError, OSError) as error:
                    raise RuntimeError("Buzz persona has an invalid timestamp") from error
                try:
                    event = json.loads(raw_event) if raw_event else None
                except (TypeError, json.JSONDecodeError):
                    event = None
                yield Document(
                    source="buzz",
                    source_id=f"persona:{source_id}",
                    title=f"Buzz persona {tag}",
                    content=text,
                    uri=f"buzz://persona/{quote(str(pubkey), safe='')}/{quote(str(tag), safe='')}",
                    updated_at=updated_at,
                    project=project,
                    metadata={"kind": kind, "pubkey": pubkey, "raw_event": event},
                )
                emitted += 1
                if max_documents is not None and emitted >= max_documents:
                    return
        if logs is None:
            return
        for name in sorted(name for name in logs.names() if PurePath(name).match("*.log")):
            path = logs_path / name
            try:
                descriptor = logs.open_file(name)
            except secure_fs.SymlinkRejected as error:
                raise RuntimeError(f"Buzz log must not be a symlink: {path}") from error
            except secure_fs.Replaced as error:
                raise RuntimeError(f"Buzz log changed while it was being opened: {path}") from error
            except (FileNotFoundError, secure_fs.NotRegular) as error:
                if complete:
                    raise RuntimeError(
                        f"Buzz log is unavailable or not a regular file: {path}"
                    ) from error
                continue
            raw, modified = _read_log(descriptor, path)
            size = len(raw)
            content = raw.decode("utf-8", errors="replace")
            # This frame stays alive while the Document is encoded and written;
            # holding the bytes too kept a second log-sized copy at that peak.
            del raw
            # A membership test is a fast scan; a two-character replace that
            # finds nothing still walks every newline of a large log.
            if "\r" in content:
                content = content.replace("\r\n", "\n").replace("\r", "\n")
            # The JSONL emitter omits blank content. A bounded scan must not use
            # up its document budget on a log that the emitter will discard.
            if max_documents is not None and (not content or content.isspace()):
                continue
            yield Document(
                source="buzz",
                source_id=f"log:{name}",
                title=f"Buzz agent log {path.stem[:12]}",
                content=content,
                uri=path.as_uri(),
                updated_at=dt.datetime.fromtimestamp(modified, dt.UTC),
                project=project,
                metadata={"kind": "agent-log", "bytes": size},
            )
            emitted += 1
            if max_documents is not None and emitted >= max_documents:
                return


def _read_log(descriptor: int, path: Path) -> tuple[bytes, float]:
    """Read a verified log through its descriptor, bounded by ``MAX_LOG_BYTES``."""
    with os.fdopen(descriptor, "rb") as stream:
        metadata = os.fstat(stream.fileno())
        if metadata.st_size > MAX_LOG_BYTES:
            raise RuntimeError(f"Buzz log exceeds the {MAX_LOG_BYTES} byte safety limit: {path}")
        raw = stream.read(MAX_LOG_BYTES + 1)
    if len(raw) > MAX_LOG_BYTES:
        raise RuntimeError(f"Buzz log exceeds the {MAX_LOG_BYTES} byte safety limit: {path}")
    return raw, metadata.st_mtime


def _unsafe_database(path: Path) -> RuntimeError:
    return RuntimeError(f"Buzz retention database must be a regular non-symlink file: {path}")


_WAL_HEADER_BYTES = 32
_JOURNAL_MAGIC = bytes.fromhex("d9d505f920a163d7")


def _identity(descriptor: int) -> tuple[int, int, int, int, bytes]:
    """Identify a file by inode, size, mtime, and (WAL only) its header salts."""
    metadata = os.fstat(descriptor)
    header = b""
    if hasattr(os, "pread"):
        header = os.pread(descriptor, _WAL_HEADER_BYTES, 0)
    return (metadata.st_dev, metadata.st_ino, metadata.st_size, metadata.st_mtime_ns, header)


def _hot_journal(agents: secure_fs.Directory, path: Path) -> bool:
    """Report an unfinished rollback-journal write, which a copy cannot capture."""
    descriptor = _open_database_file(agents, f"{_DATABASE_NAME}-journal", path)
    if descriptor is None:
        return False
    try:
        return os.read(descriptor, len(_JOURNAL_MAGIC)) == _JOURNAL_MAGIC
    finally:
        os.close(descriptor)


def _open_database_file(agents: secure_fs.Directory, name: str, path: Path) -> int | None:
    """Open a database file through the verified directory; ``None`` when absent."""
    try:
        return agents.open_file(name)
    except FileNotFoundError:
        return None
    except (secure_fs.SymlinkRejected, secure_fs.NotRegular, secure_fs.Replaced) as error:
        raise _unsafe_database(path.with_name(name)) from error


def _copy(source: int, destination: Path, limit: int) -> None:
    copied = 0
    flags = os.O_WRONLY | os.O_CREAT | os.O_EXCL | getattr(os, "O_BINARY", 0)
    with os.fdopen(os.open(destination, flags, 0o600), "wb") as output:
        while chunk := os.read(source, _COPY_CHUNK):
            copied += len(chunk)
            if copied > limit:
                raise RuntimeError(
                    f"Buzz retention database exceeds the {limit} byte safety limit: "
                    f"{destination.name}"
                )
            output.write(chunk)


def _snapshot_database(
    stack: contextlib.ExitStack, agents: secure_fs.Directory, path: Path
) -> sqlite3.Connection | None:
    """Open a private copy of the retention database, or ``None`` if it is absent.

    SQLite cannot open a descriptor, so the untrusted pathname is never handed
    to it. The database and its WAL are copied through verified descriptors
    into a private directory and the copy is queried instead. A copy is
    accepted only if neither file changed while it was read, which also keeps
    the main file and WAL from being captured at different times. A concurrent
    writer is retried and then rejected, never read torn.
    """
    directory = Path(stack.enter_context(tempfile.TemporaryDirectory(prefix="cortana-buzz-")))
    target = directory / _DATABASE_NAME
    wal_name = f"{_DATABASE_NAME}-wal"
    for attempt in range(_DATABASE_ATTEMPTS):
        with contextlib.ExitStack() as held:

            def hold(descriptor: int | None, held: contextlib.ExitStack = held) -> int | None:
                if descriptor is not None:
                    held.callback(os.close, descriptor)
                return descriptor

            main = hold(_open_database_file(agents, _DATABASE_NAME, path))
            if main is None:
                if attempt == 0:
                    return None
                break
            wal = hold(_open_database_file(agents, wal_name, path))
            before = (_identity(main), _identity(wal) if wal is not None else None)
            journal_before = _hot_journal(agents, path)
            for stale in (target, directory / wal_name):
                with contextlib.suppress(FileNotFoundError):
                    stale.unlink()
            _copy(main, target, MAX_DATABASE_BYTES)
            if wal is not None:
                _copy(wal, directory / wal_name, MAX_DATABASE_BYTES)
            # Re-resolve both names: a rename over either since they were
            # opened (a restore, or VACUUM-and-swap) makes the held descriptors
            # a mismatched main/WAL pair, which re-opening by name exposes.
            main_after = hold(_open_database_file(agents, _DATABASE_NAME, path))
            wal_after = hold(_open_database_file(agents, wal_name, path))
            after = (
                _identity(main_after) if main_after is not None else None,
                _identity(wal_after) if wal_after is not None else None,
            )
            journal_after = _hot_journal(agents, path)
        if before == after and not journal_before and not journal_after:
            return stack.enter_context(contextlib.closing(sqlite3.connect(target)))
    raise RuntimeError(f"Buzz retention database changed while it was being read: {path}")
