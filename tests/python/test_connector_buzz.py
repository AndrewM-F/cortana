from __future__ import annotations

import errno
import os
import sqlite3
from pathlib import Path
from typing import Any

import pytest

from cortana.connectors import buzz


def test_buzz_reads_personas_and_logs_read_only(tmp_path: Path) -> None:
    agents = tmp_path / "agents"
    logs = agents / "logs"
    logs.mkdir(parents=True)
    database = agents / "retention.db"
    with sqlite3.connect(database) as connection:
        connection.execute(
            "CREATE TABLE persona_events("
            "kind INTEGER,pubkey TEXT,d_tag TEXT,content TEXT,created_at INTEGER,"
            "raw_event TEXT,pending_sync INTEGER)"
        )
        connection.execute(
            "INSERT INTO persona_events VALUES(?,?,?,?,?,?,?)",
            (30078, "pub", "profile", "Agent profile", 1_700_000_000, '{"id":"event"}', 0),
        )
        connection.execute(
            "INSERT INTO persona_events VALUES(?,?,?,?,?,?,?)",
            (30078, "pub", "bad-json", "Keep this event", 1_700_000_001, "not-json", 0),
        )
        connection.execute(
            "INSERT INTO persona_events VALUES(?,?,?,?,?,?,?)",
            (30078, "pub", "empty-content", "", 1_700_000_003, "{}", 0),
        )
    (logs / "agent.log").write_text("started agent", encoding="utf-8")

    documents = list(buzz.fetch(tmp_path))

    assert [document.source_id for document in documents] == [
        "persona:30078:pub:profile",
        "persona:30078:pub:bad-json",
        "log:agent.log",
    ]
    assert documents[0].uri == "buzz://persona/pub/profile"
    assert documents[0].metadata["raw_event"]["id"] == "event"
    assert documents[1].metadata["raw_event"] is None


def test_buzz_rejects_log_growth_after_metadata_check(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    logs = tmp_path / "agents" / "logs"
    logs.mkdir(parents=True)
    path = logs / "agent.log"
    path.write_bytes(b"small")
    monkeypatch.setattr(buzz, "MAX_LOG_BYTES", 32)
    inode = path.stat().st_ino
    original_fstat = os.fstat
    original_fdopen = os.fdopen
    calls = 0
    read_sizes: list[int] = []

    class TrackingReader:
        def __init__(self, stream: Any) -> None:
            self.stream = stream

        def __enter__(self) -> TrackingReader:
            return self

        def __exit__(self, *_args: object) -> None:
            self.stream.close()

        def fileno(self) -> int:
            return self.stream.fileno()

        def read(self, size: int) -> bytes:
            read_sizes.append(size)
            return self.stream.read(size)

    def tracking_fdopen(descriptor: int, *args: Any, **kwargs: Any) -> Any:
        stream = original_fdopen(descriptor, *args, **kwargs)
        return TrackingReader(stream) if original_fstat(descriptor).st_ino == inode else stream

    def growing_fstat(descriptor: int) -> os.stat_result:
        nonlocal calls
        result = original_fstat(descriptor)
        if result.st_ino == inode:
            calls += 1
            # Call 1 verifies the entry when it is opened; call 2 is the size
            # check. Growth after that must still be bounded by the read.
            if calls == 2:
                with path.open("ab") as stream:
                    stream.write(b"x" * 40)
        return result

    monkeypatch.setattr(os, "fstat", growing_fstat)
    monkeypatch.setattr(os, "fdopen", tracking_fdopen)
    with pytest.raises(RuntimeError, match="Buzz log exceeds"):
        list(buzz.fetch(tmp_path, max_documents=1))
    assert read_sizes == [33]


@pytest.mark.parametrize("raw", [b"abc\xff", "ok🧠".encode()])
def test_buzz_reads_exact_limit_and_reports_observed_bytes(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, raw: bytes
) -> None:
    logs = tmp_path / "agents" / "logs"
    logs.mkdir(parents=True)
    (logs / "agent.log").write_bytes(raw)
    monkeypatch.setattr(buzz, "MAX_LOG_BYTES", len(raw))
    document = list(buzz.fetch(tmp_path, max_documents=1))[0]
    assert document.content == raw.decode("utf-8", errors="replace")
    assert document.metadata["bytes"] == len(raw)


def test_buzz_refuses_to_truncate_a_multibyte_log(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    logs = tmp_path / "agents" / "logs"
    logs.mkdir(parents=True)
    (logs / "agent.log").write_text("ok🧠", encoding="utf-8")
    monkeypatch.setattr(buzz, "MAX_LOG_BYTES", 5)
    with pytest.raises(RuntimeError, match="Buzz log exceeds"):
        list(buzz.fetch(tmp_path, max_documents=1))


def test_buzz_normalizes_newlines_and_preserves_raw_byte_count(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    logs = tmp_path / "agents" / "logs"
    logs.mkdir(parents=True)
    raw = b"first\r\nsecond\rthird\ninvalid\xff"
    (logs / "agent.log").write_bytes(raw)
    monkeypatch.setattr(buzz, "MAX_LOG_BYTES", len(raw))
    document = list(buzz.fetch(tmp_path, max_documents=1))[0]
    assert document.content == "first\nsecond\nthird\ninvalid\ufffd"
    assert document.metadata["bytes"] == len(raw)


def test_buzz_log_stat_failure_fails_snapshot(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    logs = tmp_path / "agents" / "logs"
    logs.mkdir(parents=True)
    path = logs / "agent.log"
    path.write_text("content", encoding="utf-8")
    inode = path.stat().st_ino
    original_fstat = os.fstat
    calls = 0

    def failed_fstat(descriptor: int) -> os.stat_result:
        nonlocal calls
        result = original_fstat(descriptor)
        if result.st_ino == inode:
            calls += 1
            if calls == 2:
                raise OSError("synthetic stat failure")
        return result

    monkeypatch.setattr(os, "fstat", failed_fstat)
    with pytest.raises(OSError, match="synthetic stat failure"):
        list(buzz.fetch(tmp_path, max_documents=1))


def test_buzz_honors_document_cap(tmp_path: Path) -> None:
    logs = tmp_path / "agents" / "logs"
    logs.mkdir(parents=True)
    (logs / "first.log").write_text("first", encoding="utf-8")
    (logs / "second.log").write_text("second", encoding="utf-8")

    documents = list(buzz.fetch(tmp_path, max_documents=1))

    assert [document.source_id for document in documents] == ["log:first.log"]


def test_buzz_rejects_symlinked_retention_files_and_logs(tmp_path: Path) -> None:
    agents = tmp_path / "agents"
    logs = agents / "logs"
    logs.mkdir(parents=True)
    external_database = tmp_path / "external-retention.db"
    external_database.touch()
    try:
        (agents / "retention.db").symlink_to(external_database)
    except (NotImplementedError, OSError):
        return

    with pytest.raises(RuntimeError, match="retention database must be a regular"):
        list(buzz.fetch(tmp_path))

    (agents / "retention.db").unlink()
    try:
        (agents / "retention.db").symlink_to(tmp_path / "missing-retention.db")
    except (NotImplementedError, OSError):
        return
    with pytest.raises(RuntimeError, match="retention database must be a regular"):
        list(buzz.fetch(tmp_path))

    (agents / "retention.db").unlink()
    external_log = tmp_path / "external.log"
    external_log.write_text("private", encoding="utf-8")
    (logs / "linked.log").symlink_to(external_log)
    with pytest.raises(RuntimeError, match="log must not be a symlink"):
        list(buzz.fetch(tmp_path, max_documents=1))


def directory_symlink_or_skip(link: Path, target: Path) -> None:
    try:
        link.symlink_to(target, target_is_directory=True)
    except NotImplementedError:
        pytest.skip("directory symlinks are unavailable")
    except OSError as error:
        if error.errno in {errno.EPERM, errno.ENOSYS, getattr(errno, "ENOTSUP", None)} or getattr(
            error, "winerror", None
        ) in {50, 1314}:
            pytest.skip("directory symlinks are unsupported or not permitted")
        raise


def test_buzz_rejects_symlinked_source_directories(tmp_path: Path) -> None:
    external_root = tmp_path / "external-root"
    external_root.mkdir()
    linked_root = tmp_path / "linked-root"
    directory_symlink_or_skip(linked_root, external_root)
    with pytest.raises(RuntimeError, match="root must not be a symlink"):
        list(buzz.fetch(linked_root))

    agents = tmp_path / "agents"
    external_agents = tmp_path / "external-agents"
    external_agents.mkdir()
    directory_symlink_or_skip(agents, external_agents)
    with pytest.raises(RuntimeError, match="agents directory must not be a symlink"):
        list(buzz.fetch(tmp_path))

    agents.unlink()
    agents.mkdir()
    external_logs = tmp_path / "external-logs"
    external_logs.mkdir()
    directory_symlink_or_skip(agents / "logs", external_logs)
    with pytest.raises(RuntimeError, match="logs directory must not be a symlink"):
        list(buzz.fetch(tmp_path))


def test_buzz_rejects_oversized_logs(tmp_path: Path) -> None:
    logs = tmp_path / "agents" / "logs"
    logs.mkdir(parents=True)
    oversized = logs / "oversized.log"
    with oversized.open("wb") as stream:
        stream.truncate(buzz.MAX_LOG_BYTES + 1)

    with pytest.raises(RuntimeError, match="log exceeds"):
        list(buzz.fetch(tmp_path, max_documents=1))
