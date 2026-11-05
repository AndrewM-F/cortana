from __future__ import annotations

import datetime as dt
import json
import sqlite3
import stat
from collections.abc import Iterable
from pathlib import Path
from urllib.parse import quote

from .model import Document

MAX_LOG_BYTES = 16 * 1024 * 1024


def fetch(
    root: Path, project: str = "buzz", max_documents: int | None = None
) -> Iterable[Document]:
    emitted = 0
    if root.is_symlink():
        raise RuntimeError(f"Buzz root must not be a symlink: {root}")
    agents = root / "agents"
    if agents.is_symlink():
        raise RuntimeError(f"Buzz agents directory must not be a symlink: {agents}")
    if not agents.is_dir():
        raise RuntimeError(f"Buzz agents directory is missing or not a directory: {agents}")

    database = agents / "retention.db"
    database_available = _is_regular_non_symlink(database)
    logs = agents / "logs"
    if logs.is_symlink():
        raise RuntimeError(f"Buzz logs directory must not be a symlink: {logs}")
    if not database_available and database.exists():
        raise RuntimeError(
            f"Buzz retention database must be a regular non-symlink file: {database}"
        )
    if max_documents is None and not database_available:
        raise RuntimeError(
            "Buzz retention database is unavailable; a complete snapshot requires it"
        )
    if max_documents is None and not logs.is_dir():
        raise RuntimeError("Buzz logs directory is unavailable; a complete snapshot requires it")
    if database_available:
        uri = f"{database.absolute().as_uri()}?mode=ro"
        with sqlite3.connect(uri, uri=True) as connection:
            for kind, pubkey, tag, content, created_at, raw_event in connection.execute(
                "SELECT kind,pubkey,d_tag,content,created_at,raw_event FROM persona_events"
            ):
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
    if not logs.is_dir():
        if max_documents is None:
            raise RuntimeError("Buzz logs directory became unavailable during the snapshot")
        return
    for path in sorted(path for path in logs.iterdir() if path.match("*.log")):
        if path.is_symlink():
            raise RuntimeError(f"Buzz log must not be a symlink: {path}")
        if not path.is_file():
            if max_documents is None and not path.exists():
                raise RuntimeError("Buzz log became unavailable during the snapshot")
            continue
        file_stat = path.stat()
        if file_stat.st_size > MAX_LOG_BYTES:
            raise RuntimeError(f"Buzz log exceeds the {MAX_LOG_BYTES} byte safety limit: {path}")
        with path.open("rb") as stream:
            raw = stream.read(MAX_LOG_BYTES + 1)
        if len(raw) > MAX_LOG_BYTES:
            raise RuntimeError(f"Buzz log exceeds the {MAX_LOG_BYTES} byte safety limit: {path}")
        content = raw.decode("utf-8", errors="replace").replace("\r\n", "\n").replace("\r", "\n")
        yield Document(
            source="buzz",
            source_id=f"log:{path.name}",
            title=f"Buzz agent log {path.stem[:12]}",
            content=content,
            uri=path.as_uri(),
            updated_at=dt.datetime.fromtimestamp(file_stat.st_mtime, dt.UTC),
            project=project,
            metadata={"kind": "agent-log", "bytes": len(raw)},
        )
        emitted += 1
        if max_documents is not None and emitted >= max_documents:
            return


def _is_regular_non_symlink(path: Path) -> bool:
    try:
        metadata = path.lstat()
    except FileNotFoundError:
        return False
    if stat.S_ISLNK(metadata.st_mode):
        raise RuntimeError(f"Buzz retention database must be a regular non-symlink file: {path}")
    return stat.S_ISREG(metadata.st_mode)
