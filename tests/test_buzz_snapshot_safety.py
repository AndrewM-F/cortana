from __future__ import annotations

import sqlite3
from pathlib import Path

import pytest

from cortana.connectors import buzz


def empty_persona_database(path: Path) -> None:
    with sqlite3.connect(path) as connection:
        connection.execute(
            "CREATE TABLE persona_events (kind, pubkey, d_tag, content, created_at, raw_event)"
        )


@pytest.mark.parametrize("missing", ["database", "logs"])
def test_full_snapshot_rejects_unavailable_component(tmp_path: Path, missing: str) -> None:
    agents = tmp_path / "agents"
    agents.mkdir()
    if missing != "database":
        empty_persona_database(agents / "retention.db")
    if missing != "logs":
        (agents / "logs").mkdir()
    with pytest.raises(RuntimeError, match="Buzz.*(database|logs)"):
        list(buzz.fetch(tmp_path))
    assert list(buzz.fetch(tmp_path, max_documents=1)) == []


def test_complete_empty_buzz_snapshot_is_valid(tmp_path: Path) -> None:
    agents = tmp_path / "agents"
    (agents / "logs").mkdir(parents=True)
    empty_persona_database(agents / "retention.db")
    assert list(buzz.fetch(tmp_path)) == []


def test_unreadable_logs_do_not_look_empty(tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    agents = tmp_path / "agents"
    logs = agents / "logs"
    logs.mkdir(parents=True)
    empty_persona_database(agents / "retention.db")
    original_iterdir = Path.iterdir

    def fail_logs(path: Path):
        if path == logs:
            raise PermissionError("unavailable")
        return original_iterdir(path)

    monkeypatch.setattr(Path, "iterdir", fail_logs)
    with pytest.raises(PermissionError, match="unavailable"):
        list(buzz.fetch(tmp_path))


def test_missing_agents_directory_fails_snapshot(tmp_path: Path) -> None:
    with pytest.raises(RuntimeError, match="Buzz agents"):
        list(buzz.fetch(tmp_path))


@pytest.mark.parametrize("pubkey,created_at", [("", 1700000000), ("pub", "invalid")])
def test_invalid_persona_fails_snapshot(tmp_path: Path, pubkey: str, created_at: object) -> None:
    agents = tmp_path / "agents"
    agents.mkdir()
    (agents / "logs").mkdir()
    with sqlite3.connect(agents / "retention.db") as connection:
        connection.execute(
            "CREATE TABLE persona_events (kind, pubkey, d_tag, content, created_at, raw_event)"
        )
        connection.execute(
            "INSERT INTO persona_events VALUES (?, ?, ?, ?, ?, ?)",
            (30078, pubkey, "profile", "existing content", created_at, "{}"),
        )
    with pytest.raises(RuntimeError, match="Buzz persona"):
        list(buzz.fetch(tmp_path))


def test_buzz_database_path_with_uri_characters(tmp_path: Path) -> None:
    agents = tmp_path / "Buzz #1?" / "agents"
    agents.mkdir(parents=True)
    (agents / "logs").mkdir()
    with sqlite3.connect(agents / "retention.db") as connection:
        connection.execute(
            "CREATE TABLE persona_events (kind, pubkey, d_tag, content, created_at, raw_event)"
        )
        connection.execute(
            "INSERT INTO persona_events VALUES (?, ?, ?, ?, ?, ?)",
            (30078, "pub", "profile", "content", 1700000000, "{}"),
        )
    documents = list(buzz.fetch(agents.parent))
    assert [document.source_id for document in documents] == ["persona:30078:pub:profile"]
    assert not (tmp_path / "Buzz ").exists()
