from __future__ import annotations

import base64
import datetime as dt
import io
import json
import os
import sqlite3
import subprocess
import sys
import threading
import time
import types
import zipfile
from pathlib import Path
from typing import Any, ClassVar

import httpx
import pytest

from cortana import __version__
from cortana.connectors import __main__ as connector_cli
from cortana.connectors import apple_notes, buzz, chat, google
from cortana.connectors.__main__ import main
from cortana.connectors.google import (
    GoogleSession,
    _gmail_document,
    _plain_text,
    _private_cache,
    _timestamp,
    fetch_calendar,
    fetch_drive,
    fetch_gmail,
)
from cortana.connectors.http import MAX_JSON_RESPONSE_BYTES, json_payload, retry_after_seconds
from cortana.connectors.model import Document, emit


def response(
    payload: Any, status: int = 200, request: httpx.Request | None = None
) -> httpx.Response:
    return httpx.Response(
        status, json=payload, request=request or httpx.Request("GET", "https://example.test")
    )


def write_token(path: Path, body: str) -> None:
    path.write_text(body, encoding="utf-8")
    if os.name == "posix":
        path.chmod(0o600)


def test_connector_json_payload_is_bounded_and_reports_invalid_bodies() -> None:
    request = httpx.Request("GET", "https://example.test")
    assert json_payload(httpx.Response(200, json={"ok": True}, request=request)) == {"ok": True}

    oversized = httpx.Response(
        200,
        content=b"{}" + b" " * MAX_JSON_RESPONSE_BYTES,
        request=request,
    )
    with pytest.raises(RuntimeError, match="exceeds"):
        json_payload(oversized)

    invalid = httpx.Response(200, content=b"not-json", request=request)
    with pytest.raises(RuntimeError, match="invalid JSON"):
        json_payload(invalid)


def test_document_jsonl_emit_uses_utc_and_skips_empty() -> None:
    output = io.StringIO()
    count = emit(
        [
            Document(
                source="test",
                source_id="1",
                title="Example",
                content="useful",
                updated_at=dt.datetime(2026, 1, 2, tzinfo=dt.timezone(dt.timedelta(hours=-4))),
                acl=("agent",),
            ),
            Document(source="test", source_id="2", title="Empty", content=" "),
        ],
        output,
    )

    assert count == 1
    payload = json.loads(output.getvalue())
    assert payload["updated_at"] == "2026-01-02T04:00:00+00:00"
    assert payload["acl"] == ["agent"]


def test_apple_notes_normalizes_jxa_rows(monkeypatch: pytest.MonkeyPatch) -> None:
    completed = subprocess.CompletedProcess(
        args=[],
        returncode=0,
        stdout=json.dumps(
            [
                {
                    "id": "x-coredata://note/1",
                    "name": "Plan",
                    "body": "Ship Cortana",
                    "modified": "2026-07-29T10:00:00.000Z",
                    "account": "iCloud",
                    "folder": "Notes",
                },
                {
                    "id": "x-coredata://note/2",
                    "name": "Blank",
                    "body": " ",
                    "modified": "2026-07-29T10:00:00.000Z",
                },
            ]
        ),
        stderr="",
    )
    monkeypatch.setattr(apple_notes, "_run_export", lambda *_args, **_kwargs: completed)

    documents = list(apple_notes.fetch(project="personal"))

    assert len(documents) == 1
    assert documents[0].source_id == "x-coredata://note/1"
    assert documents[0].uri == "notes://showNote?identifier=x-coredata%3A%2F%2Fnote%2F1"
    assert documents[0].metadata == {"account": "iCloud", "folder": "Notes"}


def test_apple_notes_honors_document_cap(monkeypatch: pytest.MonkeyPatch) -> None:
    rows = [
        {
            "id": f"x-coredata://note/{index}",
            "name": f"Note {index}",
            "body": f"Body {index}",
            "modified": "2026-07-29T10:00:00.000Z",
        }
        for index in range(3)
    ]
    completed = subprocess.CompletedProcess(
        args=[], returncode=0, stdout=json.dumps(rows), stderr=""
    )
    monkeypatch.setattr(apple_notes, "_run_export", lambda *_args, **_kwargs: completed)

    documents = list(apple_notes.fetch(project="personal", max_documents=1))

    assert [document.source_id for document in documents] == ["x-coredata://note/0"]


def test_apple_notes_bounds_script_when_max_documents_is_set(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    captured: dict[str, list[str]] = {}

    def run(args: list[str], **_kwargs: object) -> subprocess.CompletedProcess[str]:
        captured["args"] = args
        return subprocess.CompletedProcess(args=[], returncode=0, stdout="[]", stderr="")

    monkeypatch.setattr(apple_notes, "_run_export", run)

    list(apple_notes.fetch(project="personal", max_documents=2))

    assert captured["args"][0] == apple_notes.OSASCRIPT
    script = captured["args"][4]
    assert "const maxDocuments = 2;" in script
    assert "break outer;" in script


def test_apple_notes_passes_exact_folder_filters_to_jxa(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    captured: dict[str, list[str]] = {}

    def run(args: list[str], **_kwargs: object) -> subprocess.CompletedProcess[str]:
        captured["args"] = args
        return subprocess.CompletedProcess(args=[], returncode=0, stdout="[]", stderr="")

    monkeypatch.setattr(apple_notes, "_run_export", run)

    list(
        apple_notes.fetch(
            project="work",
            folders=["Nifty League"],
            exclude_folders=["The Pink Binder"],
        )
    )

    script = captured["args"][4]
    assert 'const includeFolders = ["Nifty League"];' in script
    assert 'const excludeFolders = ["The Pink Binder"];' in script
    assert "folderName = folder.name()" in script


def test_apple_notes_uses_unbounded_script_when_not_capped(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    captured: dict[str, list[str]] = {}

    def run(args: list[str], **_kwargs: object) -> subprocess.CompletedProcess[str]:
        captured["args"] = args
        return subprocess.CompletedProcess(args=[], returncode=0, stdout="[]", stderr="")

    monkeypatch.setattr(apple_notes, "_run_export", run)

    list(apple_notes.fetch(project="personal"))

    script = captured["args"][4]
    assert "const maxDocuments = undefined;" in script


def test_apple_notes_reports_actionable_timeout(monkeypatch: pytest.MonkeyPatch) -> None:
    def timeout(*_args: object, **_kwargs: object) -> subprocess.CompletedProcess[str]:
        raise subprocess.TimeoutExpired(["osascript"], 120)

    monkeypatch.setattr(apple_notes, "_run_export", timeout)

    with pytest.raises(RuntimeError, match="grant Automation access"):
        list(apple_notes.fetch())


def test_apple_notes_reports_actionable_permission_denial(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    def denied(*_args: object, **_kwargs: object) -> subprocess.CompletedProcess[str]:
        raise subprocess.CalledProcessError(
            1,
            ["osascript"],
            stderr="Not authorized to send Apple events to Notes.",
        )

    monkeypatch.setattr(apple_notes, "_run_export", denied)

    with pytest.raises(RuntimeError, match="Automation access to Apple Notes was denied"):
        list(apple_notes.fetch())


def test_apple_notes_rejects_malformed_or_oversized_exports(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    malformed = subprocess.CompletedProcess(args=[], returncode=0, stdout="{}", stderr="")
    monkeypatch.setattr(apple_notes, "_run_export", lambda *_args, **_kwargs: malformed)
    with pytest.raises(RuntimeError, match="invalid export shape"):
        list(apple_notes.fetch())

    oversized = subprocess.CompletedProcess(
        args=[], returncode=0, stdout="x" * (apple_notes.MAX_EXPORT_BYTES + 1), stderr=""
    )
    monkeypatch.setattr(apple_notes, "_run_export", lambda *_args, **_kwargs: oversized)
    with pytest.raises(RuntimeError, match="safety limit"):
        list(apple_notes.fetch())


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


def test_buzz_rejects_symlinked_source_directories(tmp_path: Path) -> None:
    external_root = tmp_path / "external-root"
    external_root.mkdir()
    linked_root = tmp_path / "linked-root"
    linked_root.symlink_to(external_root, target_is_directory=True)
    with pytest.raises(RuntimeError, match="root must not be a symlink"):
        list(buzz.fetch(linked_root))

    agents = tmp_path / "agents"
    external_agents = tmp_path / "external-agents"
    external_agents.mkdir()
    agents.symlink_to(external_agents, target_is_directory=True)
    with pytest.raises(RuntimeError, match="agents directory must not be a symlink"):
        list(buzz.fetch(tmp_path))

    agents.unlink()
    agents.mkdir()
    external_logs = tmp_path / "external-logs"
    external_logs.mkdir()
    (agents / "logs").symlink_to(external_logs, target_is_directory=True)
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


class FakeSlackClient:
    def __init__(self, *_args: object, **_kwargs: object) -> None:
        self.calls: list[str] = []

    def __enter__(self) -> FakeSlackClient:
        return self

    def __exit__(self, *_args: object) -> None:
        pass

    def get(self, path: str, **_kwargs: object) -> httpx.Response:
        self.calls.append(path)
        if path == "/conversations.history":
            return response(
                {
                    "ok": True,
                    "messages": [
                        {"ts": "10.0", "user": "U1", "text": "Launch?", "reply_count": 1},
                        {"ts": "not-a-timestamp", "user": "U9", "text": "Ignore me"},
                    ],
                    "response_metadata": {"next_cursor": ""},
                }
            )
        return response(
            {
                "ok": True,
                "messages": [
                    {"ts": "10.0", "user": "U1", "text": "Launch?"},
                    {"ts": "11.0", "user": "U2", "text": "Yes"},
                    {"ts": "invalid", "user": "U9", "text": "Ignore me"},
                ],
            }
        )


class FakeDiscordRpc:
    messages: ClassVar[list[dict[str, Any]]] = [
        {
            "id": "99",
            "content": "Status",
            "attachments": [{"url": "https://files.test/report.pdf"}],
            "timestamp": "2026-07-29T12:00:00Z",
            "author": {"id": "u1", "username": "Ada"},
        }
    ]

    def __init__(self) -> None:
        self.closed = False

    @classmethod
    def connect(cls, _client_id: str, _access_token: str) -> FakeDiscordRpc:
        return cls()

    def get_channel(self, _channel_id: str) -> dict[str, Any]:
        return {"messages": list(self.messages)}

    def close(self) -> None:
        self.closed = True


@pytest.mark.parametrize(
    ("value", "expected"),
    [
        ("2.5", 2.5),
        ("Wed, 21 Oct 2015 07:28:20 GMT", 20.0),
        ("Wednesday, 21-Oct-15 07:28:20 GMT", 20.0),
        ("Wed Oct 21 07:28:20 2015", 20.0),
        ("Wed, 21 Oct 2015 07:27:59 GMT", -1.0),
        ("invalid", None),
        ("nan", None),
        ("inf", None),
        ("9" * 400, sys.float_info.max),
        ("1e999", sys.float_info.max),
    ],
)
def test_retry_after_seconds_parses_numeric_and_http_date(
    value: str, expected: float | None
) -> None:
    assert retry_after_seconds(value, now=1445412480.0) == expected


def test_chat_retries_server_directed_rate_limits(monkeypatch: pytest.MonkeyPatch) -> None:
    calls = 0
    delays: list[float] = []

    def handler(request: httpx.Request) -> httpx.Response:
        nonlocal calls
        calls += 1
        if calls == 1:
            return httpx.Response(
                429,
                json={"retry_after": 0.25},
                request=request,
            )
        return httpx.Response(200, json={"ok": True}, request=request)

    monkeypatch.setattr(chat.time, "sleep", delays.append)
    monkeypatch.setattr(chat.time, "monotonic", lambda: 1000.0)
    with httpx.Client(transport=httpx.MockTransport(handler)) as client:
        result = chat._get_with_backoff(client, "https://api.test/messages", params={})

    assert result.status_code == 200
    assert calls == 2
    assert delays == [0.25]


@pytest.mark.parametrize(
    ("headers", "payload"),
    [
        ({"retry-after": "61"}, {}),
        ({"retry-after": "Wed, 21 Oct 2015 07:30:00 GMT"}, {}),
        ({}, {"retry_after": 61}),
    ],
)
def test_chat_stops_when_server_retry_exceeds_budget(
    monkeypatch: pytest.MonkeyPatch, headers: dict[str, str], payload: dict[str, Any]
) -> None:
    calls = 0
    sleeps: list[float] = []

    def handler(request: httpx.Request) -> httpx.Response:
        nonlocal calls
        calls += 1
        return httpx.Response(429, headers=headers, json=payload, request=request)

    monkeypatch.setattr("cortana.connectors.http.time.time", lambda: 1445412480.0)
    monkeypatch.setattr(chat.time, "sleep", sleeps.append)
    with httpx.Client(transport=httpx.MockTransport(handler)) as client:
        result = chat._get_with_backoff(client, "https://api.test/messages", params={})
    assert result.status_code == 429
    assert calls == 1
    assert sleeps == []


@pytest.mark.parametrize(
    ("body", "expected"),
    [(b'{"retry_after": 1e999}', None), (b'{"retry_after": -1e999}', 0.0)],
)
def test_chat_handles_overflowed_json_retry_values(body: bytes, expected: float | None) -> None:
    request = httpx.Request("GET", "https://api.test/messages")
    response = httpx.Response(429, content=body, request=request)
    assert chat._retry_after(response, 0) == expected


def test_chat_retry_policy_respects_headers_and_bounded_fallback(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    request = httpx.Request("GET", "https://api.test/messages")
    monkeypatch.setattr("cortana.connectors.http.time.time", lambda: 1445412480.0)
    assert (
        chat._retry_after(httpx.Response(429, headers={"retry-after": "60"}, request=request), 0)
        == 60.0
    )
    assert (
        chat._retry_after(
            httpx.Response(429, headers={"retry-after": "9" * 400}, request=request), 0
        )
        is None
    )
    assert (
        chat._retry_after(
            httpx.Response(
                429, headers={"retry-after": "Wed, 21 Oct 2015 07:28:20 GMT"}, request=request
            ),
            0,
        )
        == 20.0
    )
    assert (
        chat._retry_after(
            httpx.Response(
                429, headers={"retry-after": "Wed, 21 Oct 2015 07:30:00 GMT"}, request=request
            ),
            0,
        )
        is None
    )
    assert (
        chat._retry_after(
            httpx.Response(
                429, headers={"retry-after": "Wed, 21 Oct 2015 07:27:59 GMT"}, request=request
            ),
            0,
        )
        == 0.0
    )
    assert (
        chat._retry_after(
            httpx.Response(429, headers={"retry-after": "2.5"}, request=request),
            0,
        )
        == 2.5
    )
    assert (
        chat._retry_after(
            httpx.Response(
                429,
                headers={"retry-after": "invalid"},
                json={"retry_after": 0.5},
                request=request,
            ),
            0,
        )
        == 0.5
    )
    assert chat._retry_after(httpx.Response(503, text="not-json", request=request), 3) == 8.0


def test_chat_returns_final_retryable_response_after_bound() -> None:
    request = httpx.Request("GET", "https://api.test/messages")

    def handler(_request: httpx.Request) -> httpx.Response:
        return httpx.Response(503, request=request)

    with httpx.Client(transport=httpx.MockTransport(handler)) as client:
        result = chat._get_with_backoff(
            client,
            "https://api.test/messages",
            params={},
            max_attempts=1,
        )
    assert result.status_code == 503


def test_chat_connectors_reassemble_slack_and_normalize_discord(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    monkeypatch.setenv("SLACK_TEST_TOKEN", "secret")
    monkeypatch.setattr(chat.httpx, "Client", FakeSlackClient)
    slack_documents = list(chat.fetch_slack(["C1"], "work", "SLACK_TEST_TOKEN", max_documents=1))
    assert slack_documents[0].content == "U1: Launch?\nU2: Yes"
    assert slack_documents[0].metadata["participants"] == ["U1", "U2"]

    token = tmp_path / "discord-rpc-token.json"
    client = tmp_path / "discord-rpc-client.json"
    write_token(token, '{"access_token":"secret","expiry":"2099-01-01T00:00:00Z"}')
    write_token(client, '{"client_id":"client"}')
    monkeypatch.setattr(chat, "_DiscordRpc", FakeDiscordRpc)
    discord_documents = list(chat.fetch_discord(["D1"], "work", token, client, max_documents=1))
    assert "https://files.test/report.pdf" in discord_documents[0].content
    assert discord_documents[0].metadata["author_id"] == "u1"


def test_discord_connector_honors_document_cap(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    token = tmp_path / "discord-rpc-token.json"
    client = tmp_path / "discord-rpc-client.json"
    write_token(token, '{"access_token":"secret","expiry":"2099-01-01T00:00:00Z"}')
    write_token(client, '{"client_id":"client"}')
    FakeDiscordRpc.messages = [
        {
            "id": "100",
            "content": "First",
            "attachments": [],
            "timestamp": "2026-07-29T12:00:00Z",
            "author": {"id": "u1", "username": "Ada"},
        },
        {
            "id": "99",
            "content": "Second",
            "attachments": [],
            "timestamp": "2026-07-29T11:00:00Z",
            "author": {"id": "u2", "username": "Grace"},
        },
    ]
    monkeypatch.setattr(chat, "_DiscordRpc", FakeDiscordRpc)
    cache = tmp_path / "cache"
    documents = list(
        chat.fetch_discord(["D1"], "work", token, client, cache_dir=cache, max_documents=1)
    )

    assert [document.source_id for document in documents] == ["100"]
    assert not (cache / "discord.sqlite3").exists()


def test_discord_connector_refreshes_expired_desktop_rpc_tokens(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    token = tmp_path / "discord-rpc-token.json"
    client = tmp_path / "discord-rpc-client.json"
    write_token(
        token,
        json.dumps(
            {
                "access_token": "expired-access",
                "refresh_token": "refresh-token",
                "token_type": "Bearer",
                "expiry": "2000-01-01T00:00:00Z",
            }
        ),
    )
    write_token(client, '{"client_id":"client","client_secret":"secret"}')
    calls: list[dict[str, str]] = []

    class RefreshClient:
        def __init__(self, *_args: object, **_kwargs: object) -> None:
            pass

        def __enter__(self) -> RefreshClient:
            return self

        def __exit__(self, *_args: object) -> None:
            pass

        def post(self, _url: str, *, data: dict[str, str]) -> httpx.Response:
            calls.append(data)
            return response(
                {
                    "access_token": "fresh-access",
                    "refresh_token": "fresh-refresh",
                    "expires_in": 3600,
                    "token_type": "Bearer",
                }
            )

    monkeypatch.setattr(chat.httpx, "Client", RefreshClient)
    monkeypatch.setattr(chat, "_DiscordRpc", FakeDiscordRpc)
    list(chat.fetch_discord(["D1"], "work", token, client, max_documents=1))

    assert calls == [
        {
            "client_id": "client",
            "client_secret": "secret",
            "refresh_token": "refresh-token",
            "grant_type": "refresh_token",
        }
    ]
    refreshed = json.loads(token.read_text(encoding="utf-8"))
    assert refreshed["access_token"] == "fresh-access"
    assert refreshed["refresh_token"] == "fresh-refresh"
    assert token.stat().st_mode & 0o777 == 0o600


def test_slack_message_pages_fail_closed_on_invalid_shapes() -> None:
    assert chat._slack_messages({"messages": [None, {"ts": "1.0"}]}) == [{"ts": "1.0"}]
    with pytest.raises(RuntimeError, match="invalid message page"):
        chat._slack_messages({"messages": "not-a-list"})
    with pytest.raises(RuntimeError, match="no usable records"):
        chat._slack_messages({"messages": [None]})


def test_discord_skips_malformed_messages_without_aborting_the_batch() -> None:
    assert (
        chat._discord_document(
            {"id": "bad", "content": "content", "timestamp": "not-a-timestamp"},
            "D1",
            "work",
        )
        is None
    )
    document = chat._discord_document(
        {
            "id": "100",
            "content": "Status",
            "attachments": [None, {"url": "https://files.test/report.pdf"}],
            "timestamp": "2026-07-29T12:00:00Z",
            "author": None,
        },
        "D1",
        "work",
    )
    assert document is not None
    assert document.source_id == "100"
    assert document.metadata["author_id"] is None
    assert chat._discord_page([None, {"id": "bad"}, {"id": "100"}]) == [{"id": "100"}]
    assert len(chat._discord_page([{"id": "100"}, {"id": "100"}])) == 2
    with pytest.raises(RuntimeError, match="duplicate"):
        chat._discord_page([{"id": "100"}, {"id": "100"}], strict=True)
    with pytest.raises(RuntimeError, match="no usable records"):
        chat._discord_page([None, {"id": "bad"}])


@pytest.mark.parametrize("malformed", [None, {"id": "bad"}, "invalid"])
def test_discord_cached_sync_rejects_partially_malformed_page(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, malformed: Any
) -> None:
    good = {
        "id": "99",
        "content": "original",
        "attachments": [],
        "timestamp": "2026-07-29T12:00:00Z",
    }
    monkeypatch.setattr(FakeDiscordRpc, "messages", [good, malformed])
    with pytest.raises(RuntimeError, match="Discord message"):
        list(chat._fetch_discord_cached(FakeDiscordRpc(), ["D1"], "work", tmp_path))
    with sqlite3.connect(tmp_path / "discord.sqlite3") as db:
        assert db.execute("SELECT count(*) FROM discord_messages").fetchone() == (0,)


def test_discord_cached_sync_rejects_missing_message_list(tmp_path: Path) -> None:
    class MissingMessages(FakeDiscordRpc):
        def get_channel(self, _channel_id: str) -> dict[str, Any]:
            return {"id": "D1"}

    with pytest.raises(RuntimeError, match="Discord message page"):
        list(chat._fetch_discord_cached(MissingMessages(), ["D1"], "work", tmp_path))


def test_discord_cached_sync_accepts_an_explicit_empty_message_list(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    monkeypatch.setattr(FakeDiscordRpc, "messages", [])
    assert list(chat._fetch_discord_cached(FakeDiscordRpc(), ["D1"], "work", tmp_path)) == []


def test_discord_duplicate_message_ids_preserve_cached_attachment(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    good = {
        "id": "99",
        "content": "",
        "attachments": [{"url": "https://files.test/original"}],
        "timestamp": "2026-07-29T12:00:00Z",
    }
    monkeypatch.setattr(FakeDiscordRpc, "messages", [good])
    assert len(list(chat._fetch_discord_cached(FakeDiscordRpc(), ["D1"], "work", tmp_path))) == 1
    monkeypatch.setattr(FakeDiscordRpc, "messages", [good, {**good, "attachments": []}])
    with pytest.raises(RuntimeError, match="duplicate"):
        list(chat._fetch_discord_cached(FakeDiscordRpc(), ["D1"], "work", tmp_path))
    monkeypatch.setattr(FakeDiscordRpc, "messages", [])
    assert (
        "https://files.test/original"
        in list(chat._fetch_discord_cached(FakeDiscordRpc(), ["D1"], "work", tmp_path))[0].content
    )


def test_discord_cross_channel_id_collision_preserves_cached_messages(tmp_path: Path) -> None:
    original = {
        "id": "99",
        "content": "original",
        "attachments": [],
        "timestamp": "2026-07-29T12:00:00Z",
    }

    class Channels(FakeDiscordRpc):
        pages: ClassVar[dict[str, list[dict[str, Any]]]] = {}

        def get_channel(self, channel_id: str) -> dict[str, Any]:
            return {"messages": self.pages[channel_id]}

    rpc = Channels()
    rpc.pages = {"A": [original]}
    assert len(list(chat._fetch_discord_cached(rpc, ["A"], "work", tmp_path))) == 1
    rpc.pages = {
        "A": [{**original, "content": "changed during failed run"}],
        "B": [{**original, "content": "different channel"}],
    }
    with pytest.raises(RuntimeError, match="channel"):
        list(chat._fetch_discord_cached(rpc, ["A", "B"], "work", tmp_path))
    with sqlite3.connect(tmp_path / "discord.sqlite3") as db:
        channel, body = db.execute(
            "SELECT channel_id,body FROM discord_messages WHERE id='99'"
        ).fetchone()
    assert channel == "A"
    assert json.loads(body)["content"] == "original"


def test_discord_cache_upserts_rpc_snapshots_without_pruning_history(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    token = tmp_path / "discord-rpc-token.json"
    client = tmp_path / "discord-rpc-client.json"
    write_token(token, '{"access_token":"secret","expiry":"2099-01-01T00:00:00Z"}')
    write_token(client, '{"client_id":"client"}')
    FakeDiscordRpc.messages = [
        {
            "id": "99",
            "content": "Status",
            "attachments": [],
            "timestamp": "2026-07-29T12:00:00Z",
            "author": {"id": "u1", "username": "Ada"},
        }
    ]
    monkeypatch.setattr(chat, "_DiscordRpc", FakeDiscordRpc)
    cache = tmp_path / "cache"
    first = list(chat.fetch_discord(["D1"], "work", token, client, cache_dir=cache))
    FakeDiscordRpc.messages = [
        *FakeDiscordRpc.messages,
        {
            "id": "100",
            "content": "Follow-up",
            "attachments": [],
            "timestamp": "2026-07-29T13:00:00Z",
            "author": {"id": "u2", "username": "Grace"},
        },
    ]
    second = list(chat.fetch_discord(["D1"], "work", token, client, cache_dir=cache))

    assert [document.source_id for document in first] == ["99"]
    assert [document.source_id for document in second] == ["99", "100"]
    assert (cache / "discord.sqlite3").stat().st_mode & 0o777 == 0o600
    assert cache.stat().st_mode & 0o777 == 0o700


@pytest.mark.parametrize("split_pages", [False, True])
@pytest.mark.parametrize("full_refresh", [False, True])
def test_slack_duplicate_parent_does_not_replace_cached_thread(
    tmp_path: Path, split_pages: bool, full_refresh: bool
) -> None:
    cache_path = tmp_path / "cache"
    original = {"ts": "10.0", "user": "U1", "text": "original", "reply_count": 0}
    with chat._slack_cache(cache_path) as cache:
        cache.execute(
            "INSERT INTO slack_threads(channel_id,parent_ts,body) VALUES(?,?,?)",
            ("C1", "10.0", json.dumps({"parent": original, "thread": [original]})),
        )
        cache.execute(
            "INSERT INTO slack_channels(channel_id,latest_ts,last_full) VALUES(?,?,?)",
            (
                "C1",
                "9.0",
                "2000-01-01T00:00:00+00:00" if full_refresh else "9999-01-01T00:00:00+00:00",
            ),
        )
    changed = {**original, "text": "changed"}
    duplicate = {**original, "text": ""}

    def handler(request: httpx.Request) -> httpx.Response:
        cursor = request.url.params.get("cursor")
        if split_pages:
            messages = [duplicate] if cursor else [changed]
            next_cursor = "" if cursor else "next"
        else:
            messages = [changed, duplicate]
            next_cursor = ""
        return response(
            {"ok": True, "messages": messages, "response_metadata": {"next_cursor": next_cursor}},
            request=request,
        )

    with (
        httpx.Client(
            base_url="https://slack.test", transport=httpx.MockTransport(handler)
        ) as client,
        pytest.raises(RuntimeError, match="duplicate"),
    ):
        list(chat._fetch_slack_cached(client, ["C1"], "work", cache_path))
    with sqlite3.connect(cache_path / "slack.sqlite3") as cache:
        body = cache.execute(
            "SELECT body FROM slack_threads WHERE channel_id='C1' AND parent_ts='10.0'"
        ).fetchone()
        cursor = cache.execute(
            "SELECT latest_ts FROM slack_channels WHERE channel_id='C1'"
        ).fetchone()
    assert body is not None
    assert json.loads(body[0])["parent"]["text"] == "original"
    assert cursor == ("9.0",)


@pytest.mark.parametrize("split_pages", [False, True])
@pytest.mark.parametrize("variant", ["10.00", "010.0", "10"])
def test_slack_timestamp_variants_preserve_cached_identity(
    tmp_path: Path, split_pages: bool, variant: str
) -> None:
    cache_path = tmp_path / "cache"
    original = {"ts": "10.0", "user": "U1", "text": "original", "reply_count": 0}
    with chat._slack_cache(cache_path) as cache:
        cache.execute(
            "INSERT INTO slack_threads(channel_id,parent_ts,body) VALUES(?,?,?)",
            ("C1", "10.0", json.dumps({"parent": original, "thread": [original]})),
        )
        cache.execute(
            "INSERT INTO slack_channels(channel_id,latest_ts,last_full) VALUES(?,?,?)",
            ("C1", "9.0", "2000-01-01T00:00:00+00:00"),
        )

    def handler(request: httpx.Request) -> httpx.Response:
        cursor = request.url.params.get("cursor")
        if split_pages and not cursor:
            messages, next_cursor = [original], "next"
        else:
            messages, next_cursor = [{**original, "ts": variant, "text": "variant"}], ""
        return response(
            {"ok": True, "messages": messages, "response_metadata": {"next_cursor": next_cursor}},
            request=request,
        )

    with (
        httpx.Client(
            base_url="https://slack.test", transport=httpx.MockTransport(handler)
        ) as client,
        pytest.raises(RuntimeError, match="ambiguous"),
    ):
        list(chat._fetch_slack_cached(client, ["C1"], "work", cache_path))
    with sqlite3.connect(cache_path / "slack.sqlite3") as cache:
        rows = cache.execute("SELECT parent_ts,body FROM slack_threads").fetchall()
        cursor = cache.execute(
            "SELECT latest_ts FROM slack_channels WHERE channel_id='C1'"
        ).fetchone()
    assert [(key, json.loads(body)["parent"]["text"]) for key, body in rows] == [
        ("10.0", "original")
    ]
    assert cursor == ("9.0",)


@pytest.mark.parametrize("timestamp", ["1e1", "inf", "10.", 10.0])
def test_slack_rejects_nonstandard_history_timestamp(tmp_path: Path, timestamp: object) -> None:
    def handler(request: httpx.Request) -> httpx.Response:
        return response(
            {"ok": True, "messages": [{"ts": timestamp, "text": "value", "reply_count": 0}]},
            request=request,
        )

    with (
        httpx.Client(
            base_url="https://slack.test", transport=httpx.MockTransport(handler)
        ) as client,
        pytest.raises(RuntimeError, match="timestamp"),
    ):
        list(chat._fetch_slack_cached(client, ["C1"], "work", tmp_path))
    with sqlite3.connect(tmp_path / "slack.sqlite3") as cache:
        assert cache.execute("SELECT count(*) FROM slack_threads").fetchone() == (0,)


def test_slack_existing_timestamp_aliases_are_preserved(tmp_path: Path) -> None:
    with chat._slack_cache(tmp_path) as cache:
        for timestamp in ["10.0", "10.00"]:
            message = {"ts": timestamp, "text": "kept", "reply_count": 0}
            cache.execute(
                "INSERT INTO slack_threads(channel_id,parent_ts,body) VALUES(?,?,?)",
                ("C1", timestamp, json.dumps({"parent": message, "thread": [message]})),
            )
    with (
        httpx.Client(
            base_url="https://slack.test",
            transport=httpx.MockTransport(
                lambda request: response({"ok": True, "messages": []}, request=request)
            ),
        ) as client,
        pytest.raises(RuntimeError, match="ambiguous"),
    ):
        list(chat._fetch_slack_cached(client, ["C1"], "work", tmp_path))
    with sqlite3.connect(tmp_path / "slack.sqlite3") as cache:
        assert cache.execute("SELECT count(*) FROM slack_threads").fetchone() == (2,)


def test_slack_timestamp_ambiguity_check_does_not_round_distinct_ids(tmp_path: Path) -> None:
    with chat._slack_cache(tmp_path) as cache:
        chat._remember_slack_timestamp(cache, "1700000000.0000001")
        chat._remember_slack_timestamp(cache, "1700000000.0000002")
        assert cache.execute("SELECT count(*) FROM slack_timestamp_spellings").fetchone() == (2,)


def test_slack_incremental_cursor_orders_distinct_high_precision_timestamps(tmp_path: Path) -> None:
    older = "1700000000.0000002"
    newer = "1700000000.0000003"
    original = {"ts": older, "text": "older", "reply_count": 0}
    with chat._slack_cache(tmp_path) as cache:
        cache.execute(
            "INSERT INTO slack_threads VALUES(?,?,?)",
            ("C1", older, json.dumps({"parent": original, "thread": [original]})),
        )
        cache.execute(
            "INSERT INTO slack_channels VALUES(?,?,?)",
            ("C1", older, "9999-01-01T00:00:00+00:00"),
        )

    def handler(request: httpx.Request) -> httpx.Response:
        assert request.url.params["oldest"] == older
        return response(
            {"ok": True, "messages": [{"ts": newer, "text": "newer", "reply_count": 0}]},
            request=request,
        )

    with httpx.Client(
        base_url="https://slack.test", transport=httpx.MockTransport(handler)
    ) as client:
        documents = list(chat._fetch_slack_cached(client, ["C1"], "work", tmp_path))
    assert {document.source_id for document in documents} == {f"C1:{older}", f"C1:{newer}"}
    with sqlite3.connect(tmp_path / "slack.sqlite3") as cache:
        assert cache.execute("SELECT latest_ts FROM slack_channels").fetchone() == (newer,)


@pytest.mark.skipif(os.name != "posix", reason="POSIX process termination and permissions")
def test_slack_cache_recovers_spilled_uncommitted_writes_after_process_death(
    tmp_path: Path,
) -> None:
    with chat._slack_cache(tmp_path) as cache:
        cache.executemany(
            "INSERT INTO slack_threads VALUES(?,?,?)",
            (("C1", str(i), "a" * 10000) for i in range(1000)),
        )
    script = """
import sys
from pathlib import Path
sys.path.insert(0, sys.argv[2])
from cortana.connectors.chat import _slack_cache
cache = _slack_cache(Path(sys.argv[1]))
cache.execute("UPDATE slack_threads SET body=replace(body, 'a', 'b')")
print('ready', flush=True)
sys.stdin.readline()
"""
    process = subprocess.Popen(
        [
            sys.executable,
            "-c",
            script,
            str(tmp_path),
            str(Path(chat.__file__).resolve().parents[2]),
        ],
        stdin=subprocess.PIPE,
        stdout=subprocess.PIPE,
        text=True,
    )
    try:
        assert process.stdout is not None
        assert process.stdout.readline().strip() == "ready"
        journal = tmp_path / "slack.sqlite3-journal"
        assert journal.stat().st_size > 2_000_000
        assert journal.stat().st_mode & 0o777 == 0o600
    finally:
        process.kill()
        process.communicate(timeout=10)
    with sqlite3.connect(tmp_path / "slack.sqlite3") as cache:
        assert cache.execute("PRAGMA integrity_check").fetchone() == ("ok",)
        assert cache.execute(
            "SELECT count(*) FROM slack_threads WHERE substr(body,1,1)='a'"
        ).fetchone() == (1000,)


def test_slack_invalid_cursor_rolls_back_current_channel_cache(tmp_path: Path) -> None:
    cache_path = tmp_path / "cache"
    original = {"ts": "10.0", "user": "U1", "text": "original", "reply_count": 0}
    with chat._slack_cache(cache_path) as cache:
        cache.execute(
            "INSERT INTO slack_threads(channel_id,parent_ts,body) VALUES(?,?,?)",
            ("C1", "10.0", json.dumps({"parent": original, "thread": [original]})),
        )
        cache.execute(
            "INSERT INTO slack_channels(channel_id,latest_ts,last_full) VALUES(?,?,?)",
            ("C1", "9.0", "2000-01-01T00:00:00+00:00"),
        )

    def handler(request: httpx.Request) -> httpx.Response:
        return response(
            {"ok": True, "messages": [{**original, "text": "changed"}], "has_more": True},
            request=request,
        )

    with (
        httpx.Client(
            base_url="https://slack.test", transport=httpx.MockTransport(handler)
        ) as client,
        pytest.raises(RuntimeError, match="without a cursor"),
    ):
        list(chat._fetch_slack_cached(client, ["C1"], "work", cache_path))
    with sqlite3.connect(cache_path / "slack.sqlite3") as cache:
        body = cache.execute("SELECT body FROM slack_threads WHERE parent_ts='10.0'").fetchone()
        cursor = cache.execute(
            "SELECT latest_ts FROM slack_channels WHERE channel_id='C1'"
        ).fetchone()
    assert body is not None
    assert json.loads(body[0])["parent"]["text"] == "original"
    assert cursor == ("9.0",)


@pytest.mark.parametrize("timestamp", [None, "not-a-timestamp"])
def test_discord_invalid_refresh_preserves_cached_message(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, timestamp: str | None
) -> None:
    good = {
        "id": "99",
        "content": "original",
        "attachments": [],
        "timestamp": "2026-07-29T12:00:00Z",
    }
    monkeypatch.setattr(FakeDiscordRpc, "messages", [good])
    rpc = FakeDiscordRpc()
    cache = tmp_path / "cache"
    assert [d.content for d in chat._fetch_discord_cached(rpc, ["D1"], "work", cache)] == [
        "unknown: original"
    ]
    monkeypatch.setattr(FakeDiscordRpc, "messages", [{**good, "timestamp": timestamp}])
    with pytest.raises(RuntimeError, match="timestamp"):
        list(chat._fetch_discord_cached(rpc, ["D1"], "work", cache))
    monkeypatch.setattr(FakeDiscordRpc, "messages", [])
    assert [d.content for d in chat._fetch_discord_cached(rpc, ["D1"], "work", cache)] == [
        "unknown: original"
    ]


@pytest.mark.parametrize("change", [{"content": None}, {"attachments": None}, {"attachments": {}}])
def test_discord_invalid_content_cannot_replace_cached_message(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, change: dict[str, Any]
) -> None:
    good = {
        "id": "99",
        "content": "original",
        "attachments": [],
        "timestamp": "2026-07-29T12:00:00Z",
    }
    monkeypatch.setattr(FakeDiscordRpc, "messages", [good])
    cache = tmp_path / "cache"
    list(chat._fetch_discord_cached(FakeDiscordRpc(), ["D1"], "work", cache))
    monkeypatch.setattr(FakeDiscordRpc, "messages", [{**good, **change}])
    with pytest.raises(RuntimeError, match="content"):
        list(chat._fetch_discord_cached(FakeDiscordRpc(), ["D1"], "work", cache))
    monkeypatch.setattr(FakeDiscordRpc, "messages", [])
    assert [
        d.content for d in chat._fetch_discord_cached(FakeDiscordRpc(), ["D1"], "work", cache)
    ] == ["unknown: original"]


@pytest.mark.parametrize(
    "attachments", [[None], [{}], [{"url": None}], [{"url": 42}], [{"url": ""}]]
)
def test_discord_malformed_attachment_preserves_prior_attachment_only_message(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, attachments: list[Any]
) -> None:
    good = {
        "id": "99",
        "content": "",
        "attachments": [{"url": "https://files.test/old"}],
        "timestamp": "2026-07-29T12:00:00Z",
    }
    cache = tmp_path / "cache"
    monkeypatch.setattr(FakeDiscordRpc, "messages", [good])
    assert (
        "https://files.test/old"
        in list(chat._fetch_discord_cached(FakeDiscordRpc(), ["D1"], "work", cache))[0].content
    )
    monkeypatch.setattr(FakeDiscordRpc, "messages", [{**good, "attachments": attachments}])
    with pytest.raises(RuntimeError, match="content or attachments"):
        list(chat._fetch_discord_cached(FakeDiscordRpc(), ["D1"], "work", cache))
    monkeypatch.setattr(FakeDiscordRpc, "messages", [])
    assert (
        "https://files.test/old"
        in list(chat._fetch_discord_cached(FakeDiscordRpc(), ["D1"], "work", cache))[0].content
    )


def test_discord_missing_attachments_preserves_prior_attachment_only_message(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    good = {
        "id": "99",
        "content": "",
        "attachments": [{"url": "https://files.test/old"}],
        "timestamp": "2026-07-29T12:00:00Z",
    }
    monkeypatch.setattr(FakeDiscordRpc, "messages", [good])
    list(chat._fetch_discord_cached(FakeDiscordRpc(), ["D1"], "work", tmp_path))
    incomplete = dict(good)
    del incomplete["attachments"]
    monkeypatch.setattr(FakeDiscordRpc, "messages", [incomplete])
    with pytest.raises(RuntimeError, match="content or attachments"):
        list(chat._fetch_discord_cached(FakeDiscordRpc(), ["D1"], "work", tmp_path))
    monkeypatch.setattr(FakeDiscordRpc, "messages", [])
    assert (
        "https://files.test/old"
        in list(chat._fetch_discord_cached(FakeDiscordRpc(), ["D1"], "work", tmp_path))[0].content
    )


@pytest.mark.parametrize(
    "body",
    [
        "not-json",
        '{"id":"99","timestamp":"bad"}',
        '{"id":"99","content":"","attachments":[null],"timestamp":"2026-07-29T12:00:00Z"}',
        '{"id":"99","timestamp":"2026-07-29T12:00:00Z"}',
        '{"id":"99","timestamp":"2026-07-29T12:00:00Z","content":"x","attachments":null}',
        '{"id":"100","timestamp":"2026-07-29T12:00:00Z"}',
    ],
)
def test_discord_invalid_cached_message_aborts_without_deleting_history(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, body: str
) -> None:
    cache = tmp_path / "cache"
    with chat._discord_cache(cache) as db:
        db.execute(
            "INSERT INTO discord_messages(id,channel_id,body) VALUES(?,?,?)", ("99", "D1", body)
        )
    monkeypatch.setattr(FakeDiscordRpc, "messages", [])
    with pytest.raises(RuntimeError, match="Discord cache"):
        list(chat._fetch_discord_cached(FakeDiscordRpc(), ["D1"], "work", cache))
    with sqlite3.connect(cache / "discord.sqlite3") as db:
        assert db.execute("SELECT body FROM discord_messages WHERE id='99'").fetchone() == (body,)
    monkeypatch.setattr(
        FakeDiscordRpc,
        "messages",
        [
            {
                "id": "99",
                "content": "recovered",
                "attachments": [],
                "timestamp": "2026-07-29T12:00:00Z",
            }
        ],
    )
    assert [
        d.content for d in chat._fetch_discord_cached(FakeDiscordRpc(), ["D1"], "work", cache)
    ] == ["unknown: recovered"]


def test_discord_empty_content_is_not_treated_as_malformed(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    monkeypatch.setattr(
        FakeDiscordRpc,
        "messages",
        [{"id": "99", "content": "", "attachments": [], "timestamp": "2026-07-29T12:00:00Z"}],
    )
    assert list(chat._fetch_discord_cached(FakeDiscordRpc(), ["D1"], "work", tmp_path)) == []


def test_slack_cache_uses_incremental_oldest_and_emits_complete_snapshots(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    monkeypatch.setenv("SLACK_TEST_TOKEN", "secret")
    real_client = httpx.Client
    history_calls = 0
    oldest_values: list[str | None] = []

    def handler(request: httpx.Request) -> httpx.Response:
        nonlocal history_calls
        if request.url.path.endswith("/conversations.history"):
            history_calls += 1
            oldest = request.url.params.get("oldest")
            oldest_values.append(oldest)
            if history_calls == 1:
                messages = [{"ts": "10.0", "user": "U1", "text": "Launch?", "reply_count": 1}]
            elif history_calls == 2:
                messages = [{"ts": "12.0", "user": "U3", "text": "Shipped", "reply_count": 0}]
            else:
                messages = []
            return response(
                {"ok": True, "messages": messages, "response_metadata": {"next_cursor": ""}},
                request=request,
            )
        if request.url.path.endswith("/conversations.replies"):
            return response(
                {
                    "ok": True,
                    "messages": [
                        {"ts": "10.0", "user": "U1", "text": "Launch?"},
                        {"ts": "11.0", "user": "U2", "text": "Yes"},
                    ],
                },
                request=request,
            )
        raise AssertionError(f"unexpected Slack request: {request.url}")

    monkeypatch.setattr(
        chat.httpx,
        "Client",
        lambda **_kwargs: real_client(
            base_url="https://slack.test",
            transport=httpx.MockTransport(handler),
        ),
    )
    cache = tmp_path / "cache"
    first = list(chat.fetch_slack(["C1"], "work", "SLACK_TEST_TOKEN", cache_dir=cache))
    second = list(chat.fetch_slack(["C1"], "work", "SLACK_TEST_TOKEN", cache_dir=cache))

    assert [document.source_id for document in first] == ["C1:10.0"]
    assert [document.source_id for document in second] == ["C1:10.0", "C1:12.0"]
    assert oldest_values == [None, "10.0"]
    assert (cache / "slack.sqlite3").stat().st_mode & 0o777 == 0o600
    assert cache.stat().st_mode & 0o777 == 0o700

    # A complete refresh removes a deleted parent without relying on a bounded
    # emission cap to decide what remains searchable.
    with sqlite3.connect(cache / "slack.sqlite3") as connection:
        connection.execute("UPDATE slack_channels SET last_full=?", ("2000-01-01T00:00:00+00:00",))
        connection.commit()
    assert list(chat.fetch_slack(["C1"], "work", "SLACK_TEST_TOKEN", cache_dir=cache)) == []


def test_slack_cache_rebuilds_when_cursor_is_corrupt(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    monkeypatch.setenv("SLACK_TEST_TOKEN", "secret")
    real_client = httpx.Client
    oldest_values: list[str | None] = []

    def handler(request: httpx.Request) -> httpx.Response:
        if request.url.path.endswith("/conversations.history"):
            oldest_values.append(request.url.params.get("oldest"))
            return response(
                {
                    "ok": True,
                    "messages": [{"ts": "20.0", "user": "U1", "text": "Recovered"}],
                    "response_metadata": {"next_cursor": ""},
                },
                request=request,
            )
        raise AssertionError(f"unexpected Slack request: {request.url}")

    monkeypatch.setattr(
        chat.httpx,
        "Client",
        lambda **_kwargs: real_client(
            base_url="https://slack.test",
            transport=httpx.MockTransport(handler),
        ),
    )
    cache = tmp_path / "cache"
    cache.mkdir()
    with sqlite3.connect(cache / "slack.sqlite3") as connection:
        connection.executescript(
            """
            CREATE TABLE slack_threads(
                channel_id TEXT NOT NULL,parent_ts TEXT NOT NULL,body TEXT NOT NULL,
                PRIMARY KEY(channel_id,parent_ts)
            );
            CREATE TABLE slack_channels(
                channel_id TEXT PRIMARY KEY,latest_ts TEXT,last_full TEXT NOT NULL
            );
            INSERT INTO slack_channels VALUES ('C1', 'not-a-timestamp', '2099-01-01T00:00:00+00:00');
            """
        )

    documents = list(chat.fetch_slack(["C1"], "work", "SLACK_TEST_TOKEN", cache_dir=cache))

    assert [document.source_id for document in documents] == ["C1:20.0"]
    assert oldest_values == [None]


def test_slack_incremental_pagination_continues_while_next_cursor_exists(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    monkeypatch.setenv("SLACK_TEST_TOKEN", "secret")
    real_client = httpx.Client
    history_requests: list[tuple[str | None, str | None]] = []

    def handler(request: httpx.Request) -> httpx.Response:
        if request.url.path.endswith("/conversations.history"):
            cursor = request.url.params.get("cursor")
            history_requests.append((request.url.params.get("oldest"), cursor))
            messages = (
                [{"ts": "11.0", "user": "U2", "text": "Older new message"}]
                if cursor
                else [{"ts": "12.0", "user": "U1", "text": "Newest"}]
            )
            return response(
                {
                    "ok": True,
                    "messages": messages,
                    "response_metadata": {"next_cursor": "" if cursor else "next-page"},
                },
                request=request,
            )
        raise AssertionError(f"unexpected Slack request: {request.url}")

    monkeypatch.setattr(
        chat.httpx,
        "Client",
        lambda **_kwargs: real_client(
            base_url="https://slack.test",
            transport=httpx.MockTransport(handler),
        ),
    )
    cache = tmp_path / "cache"
    cache.mkdir()
    with sqlite3.connect(cache / "slack.sqlite3") as connection:
        connection.execute(
            "CREATE TABLE slack_channels("
            "channel_id TEXT PRIMARY KEY,latest_ts TEXT,last_full TEXT NOT NULL)"
        )
        connection.execute(
            "INSERT INTO slack_channels(channel_id,latest_ts,last_full) VALUES(?,?,?)",
            ("C1", "10.0", "2099-01-01T00:00:00+00:00"),
        )
        connection.commit()

    documents = list(chat.fetch_slack(["C1"], "work", "SLACK_TEST_TOKEN", cache_dir=cache))

    assert [document.source_id for document in documents] == ["C1:11.0", "C1:12.0"]
    assert history_requests == [("10.0", None), (None, "next-page")]
    connection = sqlite3.connect(cache / "slack.sqlite3")
    try:
        row = connection.execute(
            "SELECT latest_ts,last_full FROM slack_channels WHERE channel_id='C1'"
        ).fetchone()
    finally:
        connection.close()
    assert row == ("12.0", "2099-01-01T00:00:00+00:00")


def test_slack_incremental_page_failure_keeps_cached_cursor(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    monkeypatch.setenv("SLACK_TEST_TOKEN", "secret")
    real_client = httpx.Client
    history_calls = 0

    def handler(request: httpx.Request) -> httpx.Response:
        nonlocal history_calls
        if request.url.path.endswith("/conversations.history"):
            history_calls += 1
            if history_calls == 1:
                return response(
                    {
                        "ok": True,
                        "messages": [{"ts": "12.0", "user": "U1", "text": "Newest"}],
                        "response_metadata": {"next_cursor": "next-page"},
                    },
                    request=request,
                )
            raise RuntimeError("simulated Slack history failure")
        raise AssertionError(f"unexpected Slack request: {request.url}")

    monkeypatch.setattr(
        chat.httpx,
        "Client",
        lambda **_kwargs: real_client(
            base_url="https://slack.test",
            transport=httpx.MockTransport(handler),
        ),
    )
    cache = tmp_path / "cache"
    cache.mkdir()
    with sqlite3.connect(cache / "slack.sqlite3") as connection:
        connection.execute(
            "CREATE TABLE slack_channels("
            "channel_id TEXT PRIMARY KEY,latest_ts TEXT,last_full TEXT NOT NULL)"
        )
        connection.execute(
            "INSERT INTO slack_channels(channel_id,latest_ts,last_full) VALUES(?,?,?)",
            ("C1", "10.0", "2099-01-01T00:00:00+00:00"),
        )
        connection.commit()

    with pytest.raises(RuntimeError, match="simulated Slack history failure"):
        list(chat.fetch_slack(["C1"], "work", "SLACK_TEST_TOKEN", cache_dir=cache))

    assert history_calls == 2
    connection = sqlite3.connect(cache / "slack.sqlite3")
    try:
        row = connection.execute(
            "SELECT latest_ts,last_full FROM slack_channels WHERE channel_id='C1'"
        ).fetchone()
    finally:
        connection.close()
    assert row == ("10.0", "2099-01-01T00:00:00+00:00")


def test_slack_bounded_run_does_not_mutate_cursor_cache(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    monkeypatch.setenv("SLACK_TEST_TOKEN", "secret")
    real_client = httpx.Client
    history_calls = 0

    def handler(request: httpx.Request) -> httpx.Response:
        nonlocal history_calls
        if request.url.path.endswith("/conversations.history"):
            history_calls += 1
            return response(
                {
                    "ok": True,
                    "messages": [
                        {"ts": "20.0", "user": "U1", "text": "Newest"},
                        {"ts": "19.0", "user": "U2", "text": "Older"},
                    ],
                    "response_metadata": {"next_cursor": "next-page"},
                },
                request=request,
            )
        raise AssertionError(f"unexpected Slack request: {request.url}")

    monkeypatch.setattr(
        chat.httpx,
        "Client",
        lambda **_kwargs: real_client(
            base_url="https://slack.test",
            transport=httpx.MockTransport(handler),
        ),
    )
    cache = tmp_path / "cache"

    documents = list(
        chat.fetch_slack(["C1"], "work", "SLACK_TEST_TOKEN", cache_dir=cache, max_documents=1)
    )

    assert [document.source_id for document in documents] == ["C1:20.0"]
    assert history_calls == 1
    assert not (cache / "slack.sqlite3").exists()


@pytest.mark.parametrize(
    "provider",
    [
        pytest.param("Slack", id="slack"),
        pytest.param("Discord", id="discord"),
        pytest.param("Google", id="google"),
    ],
)
def test_private_cache_rejects_symlinked_directory(tmp_path: Path, provider: str) -> None:
    external = tmp_path / "external-cache"
    external.mkdir()
    linked_directory = tmp_path / "cache"
    try:
        linked_directory.symlink_to(external, target_is_directory=True)
    except (NotImplementedError, OSError):
        return

    with pytest.raises(RuntimeError) as error:
        if provider == "Slack":
            chat._slack_cache(linked_directory)
        elif provider == "Discord":
            chat._discord_cache(linked_directory)
        else:
            _private_cache(linked_directory / "drive.sqlite3")
    assert str(error.value) == (
        f"{provider} cache directory must not contain a symlink: {linked_directory}"
    )


@pytest.mark.parametrize("provider", ["Slack", "Discord"])
def test_chat_cache_rejects_symlinked_database(tmp_path: Path, provider: str) -> None:
    linked_directory = tmp_path / "cache"
    linked_directory.mkdir()
    external_database = tmp_path / "external.sqlite3"
    external_database.touch()
    try:
        (linked_directory / f"{provider.lower()}.sqlite3").symlink_to(external_database)
    except (NotImplementedError, OSError):
        pytest.skip("file symlinks unavailable")
    with pytest.raises(RuntimeError, match=f"{provider} cache path must not be a symlink"):
        (chat._slack_cache if provider == "Slack" else chat._discord_cache)(linked_directory)


def test_private_json_writer_rejects_symlinked_parent(tmp_path: Path) -> None:
    external = tmp_path / "external"
    external.mkdir()
    linked = tmp_path / "linked"
    try:
        linked.symlink_to(external, target_is_directory=True)
    except (NotImplementedError, OSError):
        pytest.skip("directory symlinks unavailable")
    with pytest.raises(RuntimeError, match="Discord cache directory must not contain a symlink"):
        chat._write_private_json(linked / "token.json", {"token": "value"}, "Discord token")
    assert not (external / "token.json").exists()


def test_chat_connector_rejects_missing_token(monkeypatch: pytest.MonkeyPatch) -> None:
    monkeypatch.delenv("MISSING_TOKEN", raising=False)
    with pytest.raises(RuntimeError, match="MISSING_TOKEN is required"):
        list(chat.fetch_slack(["C1"], "work", "MISSING_TOKEN"))


def test_google_drive_content_concurrency_is_bounded_parallel() -> None:
    assert google.DRIVE_CONTENT_CONCURRENCY == 4


def test_google_drive_fetches_bodies_in_bounded_parallel_batches(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    token = tmp_path / "token.json"
    write_token(token, '{"token":"access"}')
    active = 0
    maximum = 0
    lock = threading.Lock()

    def fake_content(_session: GoogleSession, _item: dict[str, Any]) -> tuple[str, None]:
        nonlocal active, maximum
        with lock:
            active += 1
            maximum = max(maximum, active)
        time.sleep(0.03)
        with lock:
            active -= 1
        return "body", None

    monkeypatch.setattr(google, "_safe_drive_content", fake_content)

    def handler(request: httpx.Request) -> httpx.Response:
        if request.url.path == "/drive/v3/files":
            return response(
                {
                    "files": [
                        {
                            "id": f"doc-{index}",
                            "name": f"Document {index}",
                            "mimeType": "text/plain",
                            "modifiedTime": "2026-07-29T12:00:00Z",
                        }
                        for index in range(8)
                    ]
                },
                request=request,
            )
        raise AssertionError(f"unexpected Drive request: {request.url}")

    with httpx.Client(transport=httpx.MockTransport(handler)) as client:
        documents = list(fetch_drive(token, "work", client=client, max_documents=8))

    assert len(documents) == 8
    assert 1 < maximum <= google.DRIVE_CONTENT_CONCURRENCY


def test_large_pdf_uses_bounded_head_tail_page_sample() -> None:
    class FakePage:
        def __init__(self, text: str) -> None:
            self.text = text
            self.calls = 0

        def extract_text(self) -> str:
            self.calls += 1
            return self.text

    pages = [FakePage(f"page-{index}\n" + ("x" * 10_000)) for index in range(129)]
    result = google._extract_pdf_text(type("Reader", (), {"pages": pages})())

    assert result.truncated is True
    assert result.original_chars is None
    assert len(result) <= google.MAX_DRIVE_STREAM_CHARS
    assert "page-0" in result
    assert "page-128" in result
    assert google.PDF_SAMPLE_MARKER.strip() in result
    assert sum(page.calls for page in pages) < len(pages)


def test_large_low_text_pdf_does_not_walk_every_page() -> None:
    class FakePage:
        def __init__(self, index: int) -> None:
            self.index = index
            self.calls = 0

        def extract_text(self) -> str:
            self.calls += 1
            return f"page-{self.index}\n"

    pages = [FakePage(index) for index in range(10_000)]
    result = google._extract_pdf_text(type("Reader", (), {"pages": pages})())

    assert result.truncated is True
    assert google.PDF_SAMPLE_MARKER.strip() in result
    assert sum(page.calls for page in pages) <= google.MAX_DRIVE_SAMPLE_PAGES
    assert "page-0" in result
    assert "page-9999" in result


def test_empty_text_pdf_emits_explicit_unavailable_marker() -> None:
    class EmptyPage:
        def extract_text(self) -> str:
            return ""

    result = google._extract_pdf_text(type("Reader", (), {"pages": [EmptyPage()]})())

    assert str(result) == google.PDF_NO_TEXT_MARKER
    assert result.truncated is True
    assert result.original_chars is None


def test_docx_text_is_extracted_with_a_bounded_zip_reader(tmp_path: Path) -> None:
    path = tmp_path / "document.docx"
    with zipfile.ZipFile(path, "w") as archive:
        archive.writestr(
            "word/document.xml",
            """<document xmlns='urn:word'><body><p><t>Hello</t><t> world</t></p></body></document>""",
        )

    result = google._extract_docx_text(str(path))

    assert "Hello world" in result
    assert result.truncated is False
    assert result.original_chars is not None


def test_text_heavy_pdf_stops_after_bounded_payload() -> None:
    class FakePage:
        def __init__(self, text: str) -> None:
            self.text = text
            self.calls = 0

        def extract_text(self) -> str:
            self.calls += 1
            return self.text

    pages = [FakePage("x" * 10_000) for _ in range(30)]
    result = google._extract_pdf_text(type("Reader", (), {"pages": pages})())

    assert result.truncated is True
    assert result.original_chars is None
    assert len(result) <= google.MAX_DRIVE_STREAM_CHARS
    assert google.PDF_EARLY_STOP_MARKER.strip() in result
    assert sum(page.calls for page in pages) < len(pages)


def test_pdf_extraction_enforces_a_cooperative_wall_clock_budget() -> None:
    class SlowPage:
        def extract_text(self) -> str:
            time.sleep(0.02)
            return "slow page"

    with pytest.raises(google._DrivePdfExtractionTimeout):
        google._extract_pdf_text(
            type("Reader", (), {"pages": [SlowPage(), SlowPage()]})(),
            deadline=time.monotonic() + 0.005,
        )


def test_pdf_parser_timeout_is_a_transient_failure(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    class Response:
        def __enter__(self) -> Response:
            return self

        def __exit__(self, *_args: object) -> None:
            return None

        def iter_bytes(self):
            yield b"complete-pdf-body"

    class Session:
        def stream(self, *_args: object, **_kwargs: object) -> Response:
            return Response()

    monkeypatch.setitem(
        sys.modules,
        "pypdf",
        types.SimpleNamespace(PdfReader=lambda *_args, **_kwargs: object()),
    )

    def timeout(*_args: object, **_kwargs: object) -> str:
        raise google._DrivePdfExtractionTimeout("test timeout")

    monkeypatch.setattr(google, "_extract_pdf_text", timeout)
    with pytest.raises(google._DrivePdfExtractionTimeout):
        google._drive_content(Session(), {"id": "pdf", "mimeType": "application/pdf"})


def test_google_gmail_detail_concurrency_is_four() -> None:
    assert google.GMAIL_DETAIL_CONCURRENCY == 4


def test_google_session_retries_transient_get_timeout(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    token = tmp_path / "token.json"
    write_token(token, '{"token":"access"}')
    attempts = 0

    def handler(request: httpx.Request) -> httpx.Response:
        nonlocal attempts
        attempts += 1
        if attempts == 1:
            raise httpx.ReadTimeout("transient read timeout", request=request)
        return response({"ok": True}, request=request)

    monkeypatch.setattr(google.time, "sleep", lambda _seconds: None)
    client = httpx.Client(transport=httpx.MockTransport(handler))
    with GoogleSession(token, client) as session:
        result = session.request("GET", "https://example.test/retry")

    assert result.json() == {"ok": True}
    assert attempts == 2


def test_google_session_retries_transient_403_with_rate_limit_reason(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    token = tmp_path / "token.json"
    write_token(token, '{"token":"access"}')
    attempts = 0
    delays: list[float] = []

    def handler(request: httpx.Request) -> httpx.Response:
        nonlocal attempts
        attempts += 1
        if attempts == 1:
            return response(
                {"error": {"errors": [{"reason": "rateLimitExceeded"}]}, "code": 403},
                status=403,
                request=request,
            )
        return response({"ok": True}, request=request)

    monkeypatch.setattr(google.time, "sleep", delays.append)
    client = httpx.Client(transport=httpx.MockTransport(handler))
    with GoogleSession(token, client) as session:
        result = session.request("GET", "https://example.test/retry")

    assert result.json() == {"ok": True}
    assert attempts == 2
    assert delays == [0.25]


def test_google_session_does_not_retry_permanent_403(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    token = tmp_path / "token.json"
    write_token(token, '{"token":"access"}')
    attempts = 0
    delays: list[float] = []

    def handler(request: httpx.Request) -> httpx.Response:
        nonlocal attempts
        attempts += 1
        return response(
            {"error": {"errors": [{"reason": "forbidden"}]}, "code": 403},
            status=403,
            request=request,
        )

    monkeypatch.setattr(google.time, "sleep", delays.append)
    client = httpx.Client(transport=httpx.MockTransport(handler))
    with GoogleSession(token, client) as session, pytest.raises(httpx.HTTPStatusError):
        session.request("GET", "https://example.test/retry")

    assert attempts == 1
    assert delays == []


def test_google_private_cache_rejects_symlink(tmp_path: Path) -> None:
    target = tmp_path / "cache-target.sqlite3"
    target.touch()
    linked = tmp_path / "cache.sqlite3"
    try:
        linked.symlink_to(target)
    except (NotImplementedError, OSError):
        return

    with pytest.raises(RuntimeError, match="must not be a symlink"):
        _private_cache(linked)


def test_google_drive_exports_supported_content(tmp_path: Path) -> None:
    token = tmp_path / "token.json"
    write_token(token, '{"token":"access"}')

    def handler(request: httpx.Request) -> httpx.Response:
        if request.url.path == "/drive/v3/files":
            return response(
                {
                    "files": [
                        {
                            "id": "doc1",
                            "name": "Roadmap",
                            "mimeType": "application/vnd.google-apps.document",
                            "modifiedTime": "2026-07-29T12:00:00Z",
                            "webViewLink": "https://docs.google.com/document/d/doc1",
                            "owners": [{"displayName": "Ada"}],
                        },
                        {
                            "id": "bin1",
                            "name": "Image",
                            "mimeType": "image/png",
                            "modifiedTime": "2026-07-29T12:00:00Z",
                        },
                    ]
                },
                request=request,
            )
        return httpx.Response(200, text="Quarterly roadmap", request=request)

    client = httpx.Client(transport=httpx.MockTransport(handler))
    # Bounded trials tolerate the unsupported image/png file (no content);
    # complete runs fail closed on unsupported content.
    documents = list(fetch_drive(token, "work", client=client, max_documents=10))

    assert len(documents) == 1
    assert documents[0].content == "Quarterly roadmap"
    assert documents[0].metadata["owners"] == ["Ada"]


def test_google_drive_ignores_folder_containers_in_strict_mode(tmp_path: Path) -> None:
    token = tmp_path / "token.json"
    write_token(token, '{"token":"access"}')

    def handler(request: httpx.Request) -> httpx.Response:
        if request.url.path == "/drive/v3/files":
            return response(
                {
                    "files": [
                        {
                            "id": "folder1",
                            "name": "Holtz",
                            "mimeType": google.GOOGLE_DRIVE_FOLDER_MIME_TYPE,
                            "modifiedTime": "2026-07-29T12:00:00Z",
                        },
                        {
                            "id": "shortcut-folder1",
                            "name": "Pink Binder",
                            "mimeType": google.GOOGLE_DRIVE_SHORTCUT_MIME_TYPE,
                            "shortcutDetails": {
                                "targetId": "folder2",
                                "targetMimeType": google.GOOGLE_DRIVE_FOLDER_MIME_TYPE,
                            },
                            "modifiedTime": "2026-07-29T12:00:00Z",
                        },
                        {
                            "id": "doc1",
                            "name": "Roadmap",
                            "mimeType": "text/plain",
                            "modifiedTime": "2026-07-29T12:00:00Z",
                        },
                    ]
                },
                request=request,
            )
        return httpx.Response(200, text="Quarterly roadmap", request=request)

    documents = list(
        fetch_drive(
            token,
            "work",
            client=httpx.Client(transport=httpx.MockTransport(handler)),
        )
    )

    assert [document.source_id for document in documents] == ["doc1"]


def test_google_drive_bounded_validation_caps_listing_page_and_documents(
    tmp_path: Path,
) -> None:
    token = tmp_path / "token.json"
    write_token(
        token,
        '{"token":"access","refresh_token":"refresh","client_id":"client",'
        '"token_uri":"https://oauth2.googleapis.com/token"}',
    )
    files = [
        {
            "id": f"doc{index}",
            "name": f"Document {index}",
            "mimeType": "text/plain",
            "modifiedTime": "2026-07-29T12:00:00Z",
        }
        for index in range(3)
    ]
    listing_page_sizes: list[str] = []
    content_requests: list[str] = []

    def handler(request: httpx.Request) -> httpx.Response:
        if request.url.path == "/drive/v3/files":
            page_size = request.url.params.get("pageSize", "")
            listing_page_sizes.append(page_size)
            size = int(page_size)
            payload: dict[str, Any] = {"files": files[:size]}
            if size < len(files):
                payload["nextPageToken"] = "next"
            return response(payload, request=request)
        content_requests.append(request.url.path)
        return httpx.Response(200, text="bounded content", request=request)

    documents = list(
        fetch_drive(
            token,
            "work",
            client=httpx.Client(transport=httpx.MockTransport(handler)),
            max_documents=2,
        )
    )

    assert [document.source_id for document in documents] == ["doc0", "doc1"]
    assert listing_page_sizes == ["2"]
    assert len(content_requests) == 2


def test_google_drive_downloads_are_batched_before_first_document(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    token = tmp_path / "token.json"
    write_token(token, '{"token":"access"}')
    files = [
        {
            "id": f"doc{index}",
            "name": f"Document {index}",
            "mimeType": "text/plain",
            "modifiedTime": "2026-07-29T12:00:00Z",
        }
        for index in range(65)
    ]
    started: list[str] = []

    def handler(request: httpx.Request) -> httpx.Response:
        assert request.url.path == "/drive/v3/files"
        return response({"files": files}, request=request)

    def safe_content(_session: GoogleSession, item: dict[str, Any]) -> tuple[str, str | None]:
        started.append(str(item["id"]))
        return "bounded body", None

    monkeypatch.setattr(google, "_safe_drive_content", safe_content)
    documents = fetch_drive(
        token,
        "work",
        client=httpx.Client(transport=httpx.MockTransport(handler)),
    )

    first = next(documents)
    assert first.source_id == "doc0"
    assert len(started) == google.DRIVE_BATCH_SIZE
    remaining = list(documents)
    assert len(remaining) == len(files) - 1
    assert len(started) == len(files)


def test_google_drive_streams_large_text_with_bounded_memory_and_metadata(tmp_path: Path) -> None:
    token = tmp_path / "token.json"
    write_token(token, '{"token":"access"}')
    body = "header\n" + ("middle-row\n" * (google.MAX_DRIVE_STREAM_CHARS // 8 + 1000)) + "final-row"

    def handler(request: httpx.Request) -> httpx.Response:
        if request.url.path == "/drive/v3/files":
            return response(
                {
                    "files": [
                        {
                            "id": "large",
                            "name": "Large text",
                            "mimeType": "text/plain",
                            "modifiedTime": "2026-07-29T12:00:00Z",
                        }
                    ]
                },
                request=request,
            )
        return httpx.Response(200, text=body, request=request)

    cache = tmp_path / "cache"
    first = next(
        iter(
            fetch_drive(
                token,
                "work",
                client=httpx.Client(transport=httpx.MockTransport(handler)),
                cache_dir=cache,
                max_content_chars=1000,
            )
        )
    )
    second = next(
        iter(
            fetch_drive(
                token,
                "work",
                client=httpx.Client(transport=httpx.MockTransport(handler)),
                cache_dir=cache,
                max_content_chars=1000,
            )
        )
    )

    for document in (first, second):
        assert len(document.content) <= 1000
        assert document.content.startswith("header")
        assert document.content.endswith("final-row")
        assert "Cortana omitted" in document.content
        assert document.metadata["content_truncated"] is True
        assert document.metadata["content_original_chars"] == len(body)
        serialized = json.loads(document.as_json())
        assert serialized["metadata"]["content_original_chars"] == len(body)


def test_google_drive_skips_malformed_listing_records(
    tmp_path: Path, capsys: pytest.CaptureFixture[str]
) -> None:
    token = tmp_path / "token.json"
    write_token(token, '{"token":"access"}')

    def handler(request: httpx.Request) -> httpx.Response:
        if request.url.path == "/drive/v3/files":
            return response(
                {
                    "files": [
                        None,
                        {"name": "missing id"},
                        {
                            "id": "bad-time",
                            "name": "Bad timestamp",
                            "mimeType": "text/plain",
                            "modifiedTime": "not-a-timestamp",
                        },
                        {
                            "id": "valid",
                            "name": "Keep this file",
                            "mimeType": "text/plain",
                            "modifiedTime": "2026-07-29T12:00:00Z",
                        },
                    ]
                },
                request=request,
            )
        return httpx.Response(200, text="Useful content", request=request)

    documents = list(
        fetch_drive(
            token,
            "work",
            client=httpx.Client(transport=httpx.MockTransport(handler)),
            max_documents=10,
        )
    )

    assert [document.source_id for document in documents] == ["valid"]
    diagnostic = capsys.readouterr().err
    assert "Drive file skipped: record=0 is not an object" in diagnostic
    assert "Drive file skipped: id=bad-time" in diagnostic


def test_google_drive_full_mode_rejects_malformed_listing_records(
    tmp_path: Path,
) -> None:
    token = tmp_path / "token.json"
    write_token(token, '{"token":"access"}')

    def handler(request: httpx.Request) -> httpx.Response:
        return response(
            {"files": [None, {"name": "missing id"}]},
            request=request,
        )

    client = httpx.Client(transport=httpx.MockTransport(handler))
    with pytest.raises(RuntimeError, match="Drive file record=0 is not an object"):
        list(fetch_drive(token, "work", client=client))


def test_google_drive_full_mode_rejects_non_object_listing(
    tmp_path: Path, capsys: pytest.CaptureFixture[str]
) -> None:
    token = tmp_path / "token.json"
    write_token(token, '{"token":"access"}')

    def handler(request: httpx.Request) -> httpx.Response:
        return response(["not", "an", "object"], request=request)

    client = httpx.Client(transport=httpx.MockTransport(handler))
    with pytest.raises(RuntimeError, match="Drive listing is not an object"):
        list(fetch_drive(token, "work", client=client))

    # A capped run still tolerates the malformed listing with a diagnostic.
    assert list(fetch_drive(token, "work", client=client, max_documents=5)) == []
    assert "Drive listing skipped" in capsys.readouterr().err


def test_google_drive_full_mode_rejects_incomplete_search(tmp_path: Path) -> None:
    token = tmp_path / "token.json"
    write_token(token, '{"token":"access"}')

    def handler(request: httpx.Request) -> httpx.Response:
        if request.url.path == "/drive/v3/files":
            return response(
                {
                    "files": [
                        {
                            "id": "doc1",
                            "name": "Doc",
                            "mimeType": "text/plain",
                            "modifiedTime": "2026-07-29T12:00:00Z",
                        }
                    ],
                    "incompleteSearch": True,
                },
                request=request,
            )
        return httpx.Response(200, text="body", request=request)

    client = httpx.Client(transport=httpx.MockTransport(handler))
    with pytest.raises(RuntimeError, match="Drive listing is incomplete"):
        list(fetch_drive(token, "work", client=client))

    # Bounded validation runs keep tolerating incomplete searches.
    capped = list(fetch_drive(token, "work", client=client, max_documents=5))
    assert [document.source_id for document in capped] == ["doc1"]


def test_google_drive_full_mode_rejects_invalid_modified_time(tmp_path: Path) -> None:
    token = tmp_path / "token.json"
    write_token(token, '{"token":"access"}')

    def handler(request: httpx.Request) -> httpx.Response:
        if request.url.path == "/drive/v3/files":
            return response(
                {
                    "files": [
                        {
                            "id": "bad-time",
                            "name": "Bad timestamp",
                            "mimeType": "text/plain",
                            "modifiedTime": "not-a-timestamp",
                        }
                    ]
                },
                request=request,
            )
        return httpx.Response(200, text="body", request=request)

    client = httpx.Client(transport=httpx.MockTransport(handler))
    with pytest.raises(RuntimeError, match="Drive file has invalid modifiedTime: id=bad-time"):
        list(fetch_drive(token, "work", client=client))


def test_google_drive_full_mode_rejects_missing_modified_time(tmp_path: Path) -> None:
    token = tmp_path / "token.json"
    write_token(token, '{"token":"access"}')

    def handler(request: httpx.Request) -> httpx.Response:
        if request.url.path == "/drive/v3/files":
            return response(
                {
                    "files": [
                        {"id": "missing-time", "name": "Missing time", "mimeType": "text/plain"}
                    ]
                },
                request=request,
            )
        return httpx.Response(200, text="body", request=request)

    client = httpx.Client(transport=httpx.MockTransport(handler))
    with pytest.raises(RuntimeError, match="Drive file has no modifiedTime: id=missing-time"):
        list(fetch_drive(token, "work", client=client))


def test_google_drive_bounded_mode_skips_records_missing_modified_time(
    tmp_path: Path, capsys: pytest.CaptureFixture[str]
) -> None:
    token = tmp_path / "token.json"
    write_token(token, '{"token":"access"}')
    cache = tmp_path / "cache"
    detail_requests = 0

    def handler(request: httpx.Request) -> httpx.Response:
        if request.url.path == "/drive/v3/files":
            return response(
                {
                    "files": [
                        {
                            "id": "good",
                            "name": "Good",
                            "mimeType": "text/plain",
                            "modifiedTime": "2026-07-29T12:00:00Z",
                        },
                        {"id": "missing", "name": "Missing Time", "mimeType": "text/plain"},
                    ]
                },
                request=request,
            )
        nonlocal detail_requests
        detail_requests += 1
        return httpx.Response(200, text="bounded body", request=request)

    documents = list(
        fetch_drive(
            token,
            "work",
            client=httpx.Client(transport=httpx.MockTransport(handler)),
            cache_dir=cache,
            max_documents=10,
        )
    )

    assert [document.source_id for document in documents] == ["good"]
    assert detail_requests == 1
    assert "Drive file skipped: id=missing reason=missing modifiedTime" in capsys.readouterr().err
    connection = sqlite3.connect(cache / "drive.sqlite3")
    try:
        rows = connection.execute("SELECT id FROM files").fetchall()
    finally:
        connection.close()
    assert rows == [("good",)]


def test_google_drive_bounds_oversized_exports_with_explicit_metadata(tmp_path: Path) -> None:
    token = tmp_path / "token.json"
    write_token(token, '{"token":"access"}')
    body = "header\n" + ("middle-row\n" * 100) + "final-row"

    def handler(request: httpx.Request) -> httpx.Response:
        if request.url.path == "/drive/v3/files":
            return response(
                {
                    "files": [
                        {
                            "id": "csv1",
                            "name": "Large export",
                            "mimeType": "text/csv",
                            "modifiedTime": "2026-07-29T12:00:00Z",
                        }
                    ]
                },
                request=request,
            )
        return httpx.Response(200, text=body, request=request)

    client = httpx.Client(transport=httpx.MockTransport(handler))
    document = list(fetch_drive(token, "work", client=client, max_content_chars=200))[0]

    assert len(document.content) <= 200
    assert document.content.startswith("header")
    assert document.content.endswith("final-row")
    assert "Cortana omitted" in document.content
    assert document.metadata["content_truncated"] is True
    assert document.metadata["content_original_chars"] == len(body)


def test_google_drive_reuses_content_until_modified(tmp_path: Path) -> None:
    token = tmp_path / "token.json"
    write_token(token, '{"token":"access"}')
    cache = tmp_path / "cache"
    content_requests = 0

    def handler(request: httpx.Request) -> httpx.Response:
        nonlocal content_requests
        if request.url.path == "/drive/v3/changes/startPageToken":
            return response({"startPageToken": "100"}, request=request)
        if request.url.path == "/drive/v3/changes":
            return response({"changes": [], "newStartPageToken": "100"}, request=request)
        if request.url.path == "/drive/v3/files":
            return response(
                {
                    "files": [
                        {
                            "id": "doc1",
                            "name": "Roadmap",
                            "mimeType": "application/vnd.google-apps.document",
                            "modifiedTime": "2026-07-29T12:00:00Z",
                        }
                    ]
                },
                request=request,
            )
        content_requests += 1
        return httpx.Response(200, text="Download once", request=request)

    client = httpx.Client(transport=httpx.MockTransport(handler))
    first = list(fetch_drive(token, "work", client=client, cache_dir=cache))
    second = list(fetch_drive(token, "work", client=client, cache_dir=cache))

    assert first == second
    assert content_requests == 1
    assert (cache / "drive.sqlite3").stat().st_mode & 0o777 == 0o600


def test_google_drive_applies_changes_delta_to_persisted_snapshot(tmp_path: Path) -> None:
    token = tmp_path / "token.json"
    write_token(token, '{"token":"access","refresh_token":"refresh","client_id":"client"}')
    cache = tmp_path / "cache"
    listing_calls = 0
    changes_calls = 0

    def handler(request: httpx.Request) -> httpx.Response:
        nonlocal listing_calls, changes_calls
        if request.url.path == "/drive/v3/changes/startPageToken":
            return response({"startPageToken": "100"}, request=request)
        if request.url.path == "/drive/v3/files":
            listing_calls += 1
            return response(
                {
                    "files": [
                        {
                            "id": "doc1",
                            "name": "Roadmap",
                            "mimeType": "text/plain",
                            "modifiedTime": "2026-07-29T12:00:00Z",
                        },
                        {
                            "id": "doc2",
                            "name": "Notes",
                            "mimeType": "text/plain",
                            "modifiedTime": "2026-07-29T12:00:00Z",
                        },
                    ]
                },
                request=request,
            )
        if request.url.path == "/drive/v3/changes":
            changes_calls += 1
            assert request.url.params["pageToken"] == "100"
            return response(
                {
                    "changes": [
                        {
                            "fileId": "doc1",
                            "file": {
                                "id": "doc1",
                                "name": "Roadmap updated",
                                "mimeType": "text/plain",
                                "modifiedTime": "2026-07-29T13:00:00Z",
                            },
                        },
                        {"fileId": "doc2", "removed": True},
                    ],
                    "newStartPageToken": "120",
                },
                request=request,
            )
        file_id = request.url.path.rsplit("/", 1)[-1]
        return httpx.Response(200, text=f"body-{file_id}", request=request)

    client = httpx.Client(transport=httpx.MockTransport(handler))
    first = list(fetch_drive(token, "work", client=client, cache_dir=cache))
    second = list(fetch_drive(token, "work", client=client, cache_dir=cache))

    assert [document.source_id for document in first] == ["doc1", "doc2"]
    assert [document.source_id for document in second] == ["doc1"]
    assert second[0].title == "Roadmap updated"
    assert second[0].content == "body-doc1"
    assert listing_calls == 1
    assert changes_calls == 1
    connection = sqlite3.connect(cache / "drive.sqlite3")
    try:
        assert connection.execute("SELECT page_token FROM sync_state").fetchone() == ("120",)
    finally:
        connection.close()


def test_google_drive_rebuilds_when_changes_cursor_expires(tmp_path: Path) -> None:
    token = tmp_path / "token.json"
    write_token(token, '{"token":"access","refresh_token":"refresh","client_id":"client"}')
    cache = tmp_path / "cache"
    listing_calls = 0
    change_attempts = 0

    def handler(request: httpx.Request) -> httpx.Response:
        nonlocal listing_calls, change_attempts
        if request.url.path == "/drive/v3/changes/startPageToken":
            return response(
                {"startPageToken": "100" if listing_calls == 0 else "200"}, request=request
            )
        if request.url.path == "/drive/v3/files":
            listing_calls += 1
            return response(
                {
                    "files": [
                        {
                            "id": "doc1",
                            "name": "Rebuilt",
                            "mimeType": "text/plain",
                            "modifiedTime": f"2026-07-29T{11 + listing_calls:02d}:00:00Z",
                        }
                    ]
                },
                request=request,
            )
        if request.url.path == "/drive/v3/changes":
            change_attempts += 1
            return httpx.Response(410, json={"error": "expired"}, request=request)
        return httpx.Response(200, text="rebuilt body", request=request)

    client = httpx.Client(transport=httpx.MockTransport(handler))
    list(fetch_drive(token, "work", client=client, cache_dir=cache))
    rebuilt = list(fetch_drive(token, "work", client=client, cache_dir=cache))

    assert [document.source_id for document in rebuilt] == ["doc1"]
    assert rebuilt[0].content == "rebuilt body"
    assert listing_calls == 2
    assert change_attempts == 1
    connection = sqlite3.connect(cache / "drive.sqlite3")
    try:
        assert connection.execute("SELECT page_token FROM sync_state").fetchone() == ("200",)
    finally:
        connection.close()


def test_google_drive_expired_cursor_failed_rebuild_preserves_cache_and_retries(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    token = tmp_path / "token.json"
    write_token(token, '{"token":"access"}')
    cache = tmp_path / "cache"
    phase = "initial"
    changes: list[str] = []

    def handler(request: httpx.Request) -> httpx.Response:
        if request.url.path.endswith("/changes/startPageToken"):
            return response(
                {"startPageToken": "100" if phase == "initial" else "200"}, request=request
            )
        if request.url.path.endswith("/changes"):
            changes.append(request.url.params["pageToken"])
            return response({}, status=410, request=request)
        if request.url.path.endswith("/files"):
            return response(
                {
                    "files": [
                        {
                            "id": "doc1",
                            "name": "note",
                            "mimeType": "text/plain",
                            "modifiedTime": "2026-01-01T00:00:00Z",
                        }
                    ]
                },
                request=request,
            )
        raise AssertionError(request.url.path)

    def content(_session: GoogleSession, _item: dict[str, Any]) -> str:
        if phase == "failure":
            raise ValueError("temporary")
        return "old" if phase == "initial" else "new"

    monkeypatch.setattr(google, "_drive_content", content)
    client = httpx.Client(transport=httpx.MockTransport(handler))
    assert list(fetch_drive(token, "work", client=client, cache_dir=cache))[0].content == "old"
    with sqlite3.connect(cache / "drive.sqlite3") as db:
        old_files = db.execute("SELECT * FROM files").fetchall()
        old_scope = db.execute("SELECT * FROM sync_state").fetchall()
    phase = "failure"
    for _ in range(2):
        with pytest.raises(RuntimeError, match="Drive file content unavailable"):
            list(fetch_drive(token, "work", client=client, cache_dir=cache))
        with sqlite3.connect(cache / "drive.sqlite3") as db:
            assert db.execute("SELECT * FROM files").fetchall() == old_files
            assert db.execute("SELECT * FROM sync_state").fetchall() == old_scope
    phase = "recovered"
    assert list(fetch_drive(token, "work", client=client, cache_dir=cache))[0].content == "new"
    assert changes == ["100", "100", "100"]
    with sqlite3.connect(cache / "drive.sqlite3") as db:
        assert db.execute("SELECT page_token FROM sync_state").fetchone() == ("200",)


def test_google_drive_invalidates_cursor_when_account_scope_changes(tmp_path: Path) -> None:
    token = tmp_path / "token.json"
    write_token(token, '{"token":"access","refresh_token":"account-one","client_id":"client"}')
    cache = tmp_path / "cache"
    listing_calls = 0
    changes_calls = 0

    def handler(request: httpx.Request) -> httpx.Response:
        nonlocal listing_calls, changes_calls
        if request.url.path == "/drive/v3/changes/startPageToken":
            return response(
                {"startPageToken": "100" if listing_calls == 0 else "200"}, request=request
            )
        if request.url.path == "/drive/v3/changes":
            changes_calls += 1
            return response({"changes": [], "newStartPageToken": "101"}, request=request)
        if request.url.path == "/drive/v3/files":
            listing_calls += 1
            return response(
                {
                    "files": [
                        {
                            "id": "same-id",
                            "name": "Account one" if listing_calls == 1 else "Account two",
                            "mimeType": "text/plain",
                            "modifiedTime": "2026-07-29T12:00:00Z",
                        }
                    ]
                },
                request=request,
            )
        return httpx.Response(200, text="account body", request=request)

    client = httpx.Client(transport=httpx.MockTransport(handler))
    first = list(fetch_drive(token, "work", client=client, cache_dir=cache))
    write_token(token, '{"token":"access","refresh_token":"account-two","client_id":"client"}')
    second = list(fetch_drive(token, "work", client=client, cache_dir=cache))

    assert first[0].title == "Account one"
    assert second[0].title == "Account two"
    assert listing_calls == 2
    assert changes_calls == 0


def test_google_drive_failed_delta_preserves_cache_and_holds_cursor(
    tmp_path: Path, capsys: pytest.CaptureFixture[str]
) -> None:
    token = tmp_path / "token.json"
    write_token(token, '{"token":"access","refresh_token":"refresh","client_id":"client"}')
    cache = tmp_path / "cache"
    fail_delta = False
    version = "v1"

    def handler(request: httpx.Request) -> httpx.Response:
        nonlocal fail_delta
        if request.url.path == "/drive/v3/changes/startPageToken":
            return response({"startPageToken": "100"}, request=request)
        if request.url.path == "/drive/v3/files":
            return response(
                {
                    "files": [
                        {
                            "id": "doc1",
                            "name": "Roadmap",
                            "mimeType": "text/plain",
                            "modifiedTime": "2026-07-29T12:00:00Z",
                        }
                    ]
                },
                request=request,
            )
        if request.url.path == "/drive/v3/changes":
            return response(
                {
                    "changes": [
                        {
                            "fileId": file_id,
                            "file": {
                                "id": file_id,
                                "name": "Changed",
                                "mimeType": "text/plain",
                                "modifiedTime": "2026-07-29T13:00:00Z",
                            },
                        }
                        for file_id in ("doc1", "doc2")
                    ],
                    "newStartPageToken": "120",
                },
                request=request,
            )
        if fail_delta:
            return httpx.Response(503, request=request)
        return httpx.Response(
            200,
            text=f"body-{version}" if "doc1" in str(request.url) else "body",
            request=request,
        )

    client = httpx.Client(transport=httpx.MockTransport(handler))
    list(fetch_drive(token, "work", client=client, cache_dir=cache))
    fail_delta = True
    # The missing same-scope body for doc2 must fail the complete delta.
    with pytest.raises(RuntimeError, match="Drive file content unavailable: id=doc2"):
        list(fetch_drive(token, "work", client=client, cache_dir=cache))
    diagnostics = capsys.readouterr().err
    assert "id=doc1 error=HTTPStatusError using_stale_cache=True" in diagnostics

    connection = sqlite3.connect(cache / "drive.sqlite3")
    try:
        assert connection.execute("SELECT page_token FROM sync_state").fetchone() == ("100",)
        assert connection.execute("SELECT id,body FROM files").fetchall() == [("doc1", "body-v1")]
    finally:
        connection.close()

    fail_delta = False
    version = "v2"
    recovered = list(fetch_drive(token, "work", client=client, cache_dir=cache))
    assert [document.content for document in recovered] == ["body-v2", "body"]
    assert [document.metadata["content_unavailable"] for document in recovered] == [False, False]
    connection = sqlite3.connect(cache / "drive.sqlite3")
    try:
        assert connection.execute("SELECT page_token FROM sync_state").fetchone() == ("120",)
    finally:
        connection.close()


def test_google_drive_capped_run_does_not_prune_cached_bodies(tmp_path: Path) -> None:
    token = tmp_path / "token.json"
    write_token(token, '{"token":"access"}')
    cache = tmp_path / "cache"
    content_requests = 0

    def handler(request: httpx.Request) -> httpx.Response:
        nonlocal content_requests
        if request.url.path == "/drive/v3/changes/startPageToken":
            return response({"startPageToken": "100"}, request=request)
        if request.url.path == "/drive/v3/files":
            page_size = int(request.url.params.get("pageSize") or 1000)
            return response(
                {
                    "files": [
                        {
                            "id": f"doc{index}",
                            "name": f"Doc {index}",
                            "mimeType": "text/plain",
                            "modifiedTime": "2026-07-29T12:00:00Z",
                        }
                        for index in (1, 2)
                    ][:page_size]
                },
                request=request,
            )
        content_requests += 1
        return httpx.Response(200, text="body", request=request)

    client = httpx.Client(transport=httpx.MockTransport(handler))
    full = list(fetch_drive(token, "work", client=client, cache_dir=cache))
    capped = list(fetch_drive(token, "work", client=client, cache_dir=cache, max_documents=1))

    assert [document.source_id for document in full] == ["doc1", "doc2"]
    assert [document.source_id for document in capped] == ["doc1"]
    assert content_requests == 2, "the capped run must reuse cached bodies"
    connection = sqlite3.connect(cache / "drive.sqlite3")
    try:
        bodies = connection.execute("SELECT id FROM files ORDER BY id").fetchall()
        cursor = connection.execute("SELECT page_token FROM sync_state").fetchone()
    finally:
        connection.close()
    assert bodies == [("doc1",), ("doc2",)], "a capped run must not prune cached bodies"
    assert cursor == ("100",), "a capped run must not advance the Drive cursor"


def test_google_drive_bounded_run_commits_new_cache_content(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    token = tmp_path / "token.json"
    write_token(token, '{"token":"access"}')
    cache = tmp_path / "cache"
    fail = False

    def handler(request: httpx.Request) -> httpx.Response:
        if request.url.path == "/drive/v3/files":
            return response(
                {
                    "files": [
                        {
                            "id": "doc1",
                            "name": "Roadmap",
                            "mimeType": "text/plain",
                            "modifiedTime": "2026-07-29T12:00:00Z",
                        }
                    ]
                },
                request=request,
            )
        return httpx.Response(200, text="body", request=request)

    def content(_session: GoogleSession, _item: dict[str, Any]) -> str:
        if fail:
            raise ValueError("detail unavailable")
        return "bounded cache body"

    monkeypatch.setattr(google, "_drive_content", content)
    client = httpx.Client(transport=httpx.MockTransport(handler))
    first = list(fetch_drive(token, "work", client=client, cache_dir=cache, max_documents=1))
    fail = True
    second = list(fetch_drive(token, "work", client=client, cache_dir=cache, max_documents=1))

    assert first[0].content == "bounded cache body"
    assert second[0].content == first[0].content


def test_google_drive_cache_preserves_unknown_pdf_character_count(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    token = tmp_path / "token.json"
    write_token(token, '{"token":"access"}')
    cache = tmp_path / "cache"

    def handler(request: httpx.Request) -> httpx.Response:
        if request.url.path == "/drive/v3/files":
            return response(
                {
                    "files": [
                        {
                            "id": "large-pdf",
                            "name": "Large PDF",
                            "mimeType": "application/pdf",
                            "modifiedTime": "2026-07-29T12:00:00Z",
                        }
                    ]
                },
                request=request,
            )
        return httpx.Response(200, text="unused", request=request)

    monkeypatch.setattr(
        google,
        "_drive_content",
        lambda _session, _item: google._DriveContent("head\n[marker]\ntail", None, True),
    )
    client = httpx.Client(transport=httpx.MockTransport(handler))
    first = list(fetch_drive(token, "work", client=client, cache_dir=cache, max_documents=1))
    second = list(fetch_drive(token, "work", client=client, cache_dir=cache, max_documents=1))

    assert first[0].metadata["content_original_chars"] is None
    assert second[0].metadata["content_original_chars"] is None
    connection = sqlite3.connect(cache / "drive.sqlite3")
    try:
        assert connection.execute(
            "SELECT original_chars,truncated FROM files WHERE id='large-pdf'"
        ).fetchone() == (google.UNKNOWN_CONTENT_CHARS, 1)
    finally:
        connection.close()


def test_google_drive_full_mode_fails_unresolved_content(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str]
) -> None:
    token = tmp_path / "token.json"
    write_token(token, '{"token":"access"}')

    def handler(request: httpx.Request) -> httpx.Response:
        if request.url.path == "/drive/v3/files":
            return response(
                {
                    "files": [
                        {
                            "id": "doc1",
                            "name": "Roadmap",
                            "mimeType": "application/vnd.google-apps.document",
                            "modifiedTime": "2026-07-29T12:00:00Z",
                        }
                    ]
                },
                request=request,
            )
        return httpx.Response(200, text="never reached", request=request)

    def content(_session: GoogleSession, _item: dict[str, Any]) -> str:
        raise ValueError("sensitive provider detail")

    monkeypatch.setattr(google, "_drive_content", content)
    client = httpx.Client(transport=httpx.MockTransport(handler))
    with pytest.raises(RuntimeError, match="Drive file content unavailable: id=doc1") as error:
        list(fetch_drive(token, "work", client=client))
    assert "sensitive provider detail" not in str(error.value)

    # Bounded trials keep the diagnostic skip for unresolved content.
    capped = list(fetch_drive(token, "work", client=client, max_documents=5))
    assert capped == []
    assert "drive file content unavailable: id=doc1 error=ValueError" in capsys.readouterr().err


def test_google_drive_full_mode_uses_stale_cached_content(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str]
) -> None:
    token = tmp_path / "token.json"
    write_token(token, '{"token":"access"}')
    cache = tmp_path / "cache"
    modified_time = "2026-07-29T12:00:00Z"
    fail = False

    def handler(request: httpx.Request) -> httpx.Response:
        return response(
            {
                "files": [
                    {
                        "id": "doc1",
                        "name": "Roadmap",
                        "mimeType": "application/vnd.google-apps.document",
                        "modifiedTime": modified_time,
                    }
                ]
            },
            request=request,
        )

    def content(_session: GoogleSession, _item: dict[str, Any]) -> str:
        if fail:
            raise ValueError("sensitive provider detail")
        return "Last known good content"

    monkeypatch.setattr(google, "_drive_content", content)
    client = httpx.Client(transport=httpx.MockTransport(handler))
    first = list(fetch_drive(token, "work", client=client, cache_dir=cache))
    modified_time = "2026-07-29T13:00:00Z"
    fail = True
    second = list(fetch_drive(token, "work", client=client, cache_dir=cache))

    assert second[0].content == first[0].content
    assert first[0].metadata["content_stale"] is False
    assert second[0].metadata["content_stale"] is True
    diagnostic = capsys.readouterr().err
    assert "error=ValueError using_stale_cache=True" in diagnostic
    assert "sensitive provider detail" not in diagnostic


def test_google_drive_full_mode_preserves_metadata_for_binary_content(tmp_path: Path) -> None:
    token = tmp_path / "token.json"
    write_token(token, '{"token":"access"}')

    def handler(request: httpx.Request) -> httpx.Response:
        if request.url.path == "/drive/v3/files":
            return response(
                {
                    "files": [
                        {
                            "id": "bin1",
                            "name": "Image",
                            "mimeType": "image/png",
                            "modifiedTime": "2026-07-29T12:00:00Z",
                        }
                    ]
                },
                request=request,
            )
        return httpx.Response(200, text="unused", request=request)

    documents = list(
        fetch_drive(
            token,
            "work",
            client=httpx.Client(transport=httpx.MockTransport(handler)),
        )
    )

    assert len(documents) == 1
    assert documents[0].content == google.DRIVE_NO_TEXT_MARKER
    assert documents[0].metadata["content_unavailable"] is True
    assert documents[0].metadata["content_truncated"] is True


def test_google_drive_rejects_oversized_pdf_from_listing_metadata() -> None:
    item = {
        "id": "huge-pdf",
        "mimeType": "application/pdf",
        "size": str(google.MAX_DRIVE_PDF_BYTES + 1),
    }

    with pytest.raises(
        RuntimeError,
        match=f"Drive PDF exceeds the {google.MAX_DRIVE_PDF_BYTES} byte safety limit",
    ):
        google._drive_content(None, item)  # type: ignore[arg-type]


def test_google_drive_full_mode_rejects_falsey_next_page_token(tmp_path: Path) -> None:
    token = tmp_path / "token.json"
    write_token(token, '{"token":"access"}')

    def handler(request: httpx.Request) -> httpx.Response:
        if request.url.path == "/drive/v3/files":
            return response(
                {
                    "files": [
                        {
                            "id": "doc1",
                            "name": "Doc",
                            "mimeType": "text/plain",
                            "modifiedTime": "2026-07-29T12:00:00Z",
                        }
                    ],
                    "nextPageToken": "",
                },
                request=request,
            )
        return httpx.Response(200, text="body", request=request)

    client = httpx.Client(transport=httpx.MockTransport(handler))
    with pytest.raises(RuntimeError, match="Drive listing has invalid nextPageToken"):
        list(fetch_drive(token, "work", client=client, cache_dir=tmp_path / "cache"))


def test_google_drive_full_mode_rejects_invalid_next_page_token(tmp_path: Path) -> None:
    token = tmp_path / "token.json"
    write_token(token, '{"token":"access"}')

    def handler(request: httpx.Request) -> httpx.Response:
        if request.url.path == "/drive/v3/files":
            return response(
                {
                    "files": [
                        {
                            "id": "doc1",
                            "name": "Doc",
                            "mimeType": "text/plain",
                            "modifiedTime": "2026-07-29T12:00:00Z",
                        }
                    ],
                    "nextPageToken": 123,
                },
                request=request,
            )
        return httpx.Response(200, text="body", request=request)

    client = httpx.Client(transport=httpx.MockTransport(handler))
    with pytest.raises(RuntimeError, match="Drive listing has invalid nextPageToken"):
        list(fetch_drive(token, "work", client=client, cache_dir=tmp_path / "cache"))


def test_google_drive_bounded_mode_stops_on_invalid_next_page_token(
    tmp_path: Path, capsys: pytest.CaptureFixture[str]
) -> None:
    token = tmp_path / "token.json"
    write_token(token, '{"token":"access"}')

    def handler(request: httpx.Request) -> httpx.Response:
        if request.url.path == "/drive/v3/files":
            return response(
                {
                    "files": [
                        {
                            "id": f"doc{index}",
                            "name": f"Doc {index}",
                            "mimeType": "text/plain",
                            "modifiedTime": "2026-07-29T12:00:00Z",
                        }
                        for index in range(2)
                    ],
                    "nextPageToken": 123,
                },
                request=request,
            )
        return httpx.Response(200, text="content", request=request)

    documents = list(
        fetch_drive(
            token,
            "work",
            client=httpx.Client(transport=httpx.MockTransport(handler)),
            cache_dir=tmp_path / "cache",
            max_documents=10,
        )
    )

    assert [document.source_id for document in documents] == ["doc0", "doc1"]
    assert (
        "Drive listing skipped: nextPageToken is not a non-empty string" in capsys.readouterr().err
    )


def test_google_drive_bounded_mode_stops_on_falsey_next_page_token(
    tmp_path: Path, capsys: pytest.CaptureFixture[str]
) -> None:
    token = tmp_path / "token.json"
    write_token(token, '{"token":"access"}')

    def handler(request: httpx.Request) -> httpx.Response:
        return response(
            {
                "files": [
                    {
                        "id": "doc",
                        "name": "Doc",
                        "mimeType": "text/plain",
                        "modifiedTime": "2026-07-29T12:00:00Z",
                    }
                ],
                "nextPageToken": "",
            },
            request=request,
        )

    documents = list(
        fetch_drive(
            token,
            "work",
            client=httpx.Client(transport=httpx.MockTransport(handler)),
            cache_dir=tmp_path / "cache",
            max_documents=10,
        )
    )

    assert [document.source_id for document in documents] == ["doc"]
    assert (
        "Drive listing skipped: nextPageToken is not a non-empty string" in capsys.readouterr().err
    )


def test_google_gmail_decodes_message_body(tmp_path: Path) -> None:
    token = tmp_path / "token.json"
    write_token(token, '{"token":"access"}')
    encoded = base64.urlsafe_b64encode(b"Deployment is green").decode()

    def handler(request: httpx.Request) -> httpx.Response:
        if request.url.path.endswith("/messages"):
            return response({"messages": [{"id": "m1"}]}, request=request)
        return response(
            {
                "id": "m1",
                "threadId": "t1",
                "internalDate": "1700000000000",
                "labelIds": ["INBOX"],
                "payload": {
                    "headers": [
                        {"name": "From", "value": "ada@example.test"},
                        {"name": "To", "value": "team@example.test"},
                        {"name": "Subject", "value": "Release"},
                    ],
                    "mimeType": "text/plain",
                    "body": {"data": encoded},
                },
            },
            request=request,
        )

    client = httpx.Client(transport=httpx.MockTransport(handler))
    documents = list(fetch_gmail(token, "work", client=client))

    assert documents[0].title == "Release"
    assert "Deployment is green" in documents[0].content
    assert documents[0].metadata["thread_id"] == "t1"


def test_google_gmail_caps_listing_page_and_documents(tmp_path: Path) -> None:
    token = tmp_path / "token.json"
    write_token(token, '{"token":"access"}')
    listing_limits: list[str] = []
    detail_requests: list[str] = []

    def handler(request: httpx.Request) -> httpx.Response:
        if request.url.path.endswith("/messages"):
            listing_limits.append(request.url.params.get("maxResults", ""))
            return response(
                {"messages": [{"id": "m1"}, {"id": "m2"}]},
                request=request,
            )
        detail_requests.append(request.url.path)
        message_id = request.url.path.rsplit("/", 1)[-1]
        return response(
            {
                "id": message_id,
                "payload": {
                    "headers": [{"name": "Subject", "value": message_id}],
                    "mimeType": "text/plain",
                    "body": {
                        "data": base64.urlsafe_b64encode(message_id.encode()).decode(),
                    },
                },
            },
            request=request,
        )

    documents = list(
        fetch_gmail(
            token,
            "work",
            client=httpx.Client(transport=httpx.MockTransport(handler)),
            max_documents=1,
        )
    )

    assert [document.source_id for document in documents] == ["m1"]
    assert listing_limits == ["1"]
    assert detail_requests == ["/gmail/v1/users/me/messages/m1"]


def test_google_gmail_skips_malformed_listing_records(
    tmp_path: Path, capsys: pytest.CaptureFixture[str]
) -> None:
    token = tmp_path / "token.json"
    write_token(token, '{"token":"access"}')

    def handler(request: httpx.Request) -> httpx.Response:
        if request.url.path.endswith("/messages"):
            return response(
                {"messages": [None, {"labelIds": ["INBOX"]}, {"id": "m1"}]},
                request=request,
            )
        return response(
            {
                "id": "m1",
                "payload": {
                    "headers": [{"name": "Subject", "value": "Keep this message"}],
                    "mimeType": "text/plain",
                    "body": {
                        "data": base64.urlsafe_b64encode(b"Useful mail").decode(),
                    },
                },
            },
            request=request,
        )

    documents = list(
        fetch_gmail(
            token,
            "work",
            client=httpx.Client(transport=httpx.MockTransport(handler)),
            max_documents=10,
        )
    )

    assert [document.source_id for document in documents] == ["m1"]
    assert "Gmail message skipped: record=0 is not an object" in capsys.readouterr().err


def test_google_gmail_full_mode_rejects_malformed_listing_records(
    tmp_path: Path,
) -> None:
    token = tmp_path / "token.json"
    write_token(token, '{"token":"access"}')

    def handler(request: httpx.Request) -> httpx.Response:
        return response(
            {"messages": [None, {"labelIds": ["INBOX"]}]},
            request=request,
        )

    client = httpx.Client(transport=httpx.MockTransport(handler))
    with pytest.raises(RuntimeError, match="Gmail message record=0 is not an object"):
        list(fetch_gmail(token, "work", client=client))


def test_google_gmail_full_mode_rejects_detail_id_mismatch(tmp_path: Path) -> None:
    token = tmp_path / "token.json"
    write_token(token, '{"token":"access"}')

    def handler(request: httpx.Request) -> httpx.Response:
        if request.url.path.endswith("/messages"):
            return response({"messages": [{"id": "m1"}]}, request=request)
        return response(
            {
                "id": "other-id",
                "payload": {
                    "headers": [{"name": "Subject", "value": "Mismatch"}],
                    "mimeType": "text/plain",
                    "body": {"data": base64.urlsafe_b64encode(b"body").decode()},
                },
            },
            request=request,
        )

    client = httpx.Client(transport=httpx.MockTransport(handler))
    with pytest.raises(RuntimeError, match="Gmail message detail id mismatch: requested=m1"):
        list(fetch_gmail(token, "work", client=client))


def test_google_gmail_full_mode_rejects_cached_detail_id_mismatch(tmp_path: Path) -> None:
    token = tmp_path / "token.json"
    write_token(token, '{"token":"access"}')
    cache = tmp_path / "cache"
    cache.mkdir()

    connection = sqlite3.connect(cache / "gmail.sqlite3")
    try:
        connection.execute(
            "CREATE TABLE IF NOT EXISTS messages(id TEXT PRIMARY KEY,body TEXT NOT NULL)"
        )
        connection.execute(
            "INSERT INTO messages(id,body) VALUES(?,?)",
            (
                "m1",
                '{"id":"other-id","payload":{"headers":[{"name":"Subject","value":"cached"}]}}',
            ),
        )
        connection.execute(
            "CREATE TABLE sync_state(scope TEXT PRIMARY KEY,history_id TEXT NOT NULL)"
        )
        connection.execute(
            "INSERT INTO sync_state VALUES(?, '')",
            (google._gmail_scope_fingerprint(token.read_bytes(), "work"),),
        )
        connection.commit()
    finally:
        connection.close()

    def handler(request: httpx.Request) -> httpx.Response:
        if request.url.path.endswith("/messages"):
            return response({"messages": [{"id": "m1"}]}, request=request)
        return response(
            {
                "id": "m1",
                "payload": {
                    "headers": [{"name": "Subject", "value": "Recovered"}],
                    "mimeType": "text/plain",
                    "body": {"data": base64.urlsafe_b64encode(b"recovered").decode()},
                },
            },
            request=request,
        )

    client = httpx.Client(transport=httpx.MockTransport(handler))
    documents = list(
        fetch_gmail(
            token,
            "work",
            client=client,
            cache_dir=cache,
        )
    )

    assert [document.source_id for document in documents] == ["m1"]
    connection = sqlite3.connect(cache / "gmail.sqlite3")
    try:
        cached = connection.execute("SELECT body FROM messages WHERE id='m1'").fetchone()
    finally:
        connection.close()
    assert cached is not None
    assert '"id":"m1"' in cached[0]


def test_google_gmail_bounded_mode_skips_cached_detail_id_mismatch(
    tmp_path: Path, capsys: pytest.CaptureFixture[str]
) -> None:
    token = tmp_path / "token.json"
    write_token(token, '{"token":"access"}')
    cache = tmp_path / "cache"
    cache.mkdir()

    connection = sqlite3.connect(cache / "gmail.sqlite3")
    try:
        connection.execute(
            "CREATE TABLE IF NOT EXISTS messages(id TEXT PRIMARY KEY,body TEXT NOT NULL)"
        )
        connection.execute(
            "INSERT INTO messages(id,body) VALUES(?,?)",
            (
                "m1",
                '{"id":"other-id","payload":{"headers":[{"name":"Subject","value":"cached"}]}}',
            ),
        )
        connection.execute(
            "CREATE TABLE sync_state(scope TEXT PRIMARY KEY,history_id TEXT NOT NULL)"
        )
        connection.execute(
            "INSERT INTO sync_state VALUES(?, '')",
            (google._gmail_scope_fingerprint(token.read_bytes(), "work"),),
        )
        connection.commit()
    finally:
        connection.close()

    def handler(request: httpx.Request) -> httpx.Response:
        if request.url.path.endswith("/messages"):
            return response({"messages": [{"id": "m1"}]}, request=request)
        return response({"error": "forbidden"}, status=403, request=request)

    client = httpx.Client(transport=httpx.MockTransport(handler))
    documents = list(
        fetch_gmail(
            token,
            "work",
            client=client,
            cache_dir=cache,
            max_documents=1,
        )
    )

    assert documents == []
    connection = sqlite3.connect(cache / "gmail.sqlite3")
    try:
        cached = connection.execute("SELECT body FROM messages WHERE id='m1'").fetchone()
    finally:
        connection.close()
    assert cached is None
    assert "Gmail message skipped: id=m1 reason=cached id mismatch" in capsys.readouterr().err


def test_google_gmail_full_mode_rejects_falsey_next_page_token(tmp_path: Path) -> None:
    token = tmp_path / "token.json"
    write_token(token, '{"token":"access"}')

    def handler(request: httpx.Request) -> httpx.Response:
        if request.url.path.endswith("/messages"):
            return response(
                {"messages": [], "nextPageToken": ""},
                request=request,
            )
        return response({"error": "unexpected"}, status=500, request=request)

    client = httpx.Client(transport=httpx.MockTransport(handler))
    with pytest.raises(RuntimeError, match="Gmail listing has invalid nextPageToken"):
        list(fetch_gmail(token, "work", client=client))


def test_google_gmail_full_mode_rejects_non_string_next_page_token(tmp_path: Path) -> None:
    token = tmp_path / "token.json"
    write_token(token, '{"token":"access"}')

    def handler(request: httpx.Request) -> httpx.Response:
        if request.url.path.endswith("/messages"):
            return response({"messages": [], "nextPageToken": 123}, request=request)
        return response({"error": "unexpected"}, status=500, request=request)

    client = httpx.Client(transport=httpx.MockTransport(handler))
    with pytest.raises(RuntimeError, match="Gmail listing has invalid nextPageToken"):
        list(fetch_gmail(token, "work", client=client))


def test_google_gmail_bounded_mode_stops_on_non_string_next_page_token(
    tmp_path: Path, capsys: pytest.CaptureFixture[str]
) -> None:
    token = tmp_path / "token.json"
    write_token(token, '{"token":"access"}')

    def handler(request: httpx.Request) -> httpx.Response:
        return response({"messages": [], "nextPageToken": 123}, request=request)

    client = httpx.Client(transport=httpx.MockTransport(handler))
    documents = list(fetch_gmail(token, "work", client=client, max_documents=1))

    assert documents == []
    assert (
        "Gmail listing skipped: nextPageToken is not a non-empty string" in capsys.readouterr().err
    )


def test_google_gmail_bounded_mode_stops_on_falsey_next_page_token(
    tmp_path: Path, capsys: pytest.CaptureFixture[str]
) -> None:
    token = tmp_path / "token.json"
    write_token(token, '{"token":"access"}')

    def handler(request: httpx.Request) -> httpx.Response:
        return response({"messages": [], "nextPageToken": ""}, request=request)

    client = httpx.Client(transport=httpx.MockTransport(handler))
    documents = list(fetch_gmail(token, "work", client=client, max_documents=1))

    assert documents == []
    assert (
        "Gmail listing skipped: nextPageToken is not a non-empty string" in capsys.readouterr().err
    )


def test_google_drive_full_mode_rejects_non_string_id_listings(
    tmp_path: Path,
) -> None:
    token = tmp_path / "token.json"
    write_token(token, '{"token":"access"}')

    def handler(request: httpx.Request) -> httpx.Response:
        return response({"files": [{"id": 123, "name": "bad-id"}]}, request=request)

    client = httpx.Client(transport=httpx.MockTransport(handler))
    with pytest.raises(RuntimeError, match="Drive file record=0 has a non-string id"):
        list(fetch_drive(token, "work", client=client))


def test_google_gmail_full_mode_rejects_non_string_id_records(tmp_path: Path) -> None:
    token = tmp_path / "token.json"
    write_token(token, '{"token":"access"}')

    def handler(request: httpx.Request) -> httpx.Response:
        return response({"messages": [{"id": 123}]}, request=request)

    client = httpx.Client(transport=httpx.MockTransport(handler))
    with pytest.raises(RuntimeError, match="Gmail message record=0 has a non-string id"):
        list(fetch_gmail(token, "work", client=client))


def test_google_gmail_full_mode_rejects_conversion_failure(tmp_path: Path) -> None:
    token = tmp_path / "token.json"
    write_token(token, '{"token":"access"}')

    def handler(request: httpx.Request) -> httpx.Response:
        if request.url.path.endswith("/messages"):
            return response({"messages": [{"id": "m1"}]}, request=request)
        return response(
            {
                "id": "m1",
                "payload": {
                    "headers": [{"name": "Date", "value": "not-a-date"}],
                    "mimeType": "text/plain",
                    "body": {"data": base64.urlsafe_b64encode(b"body").decode()},
                },
            },
            request=request,
        )

    client = httpx.Client(transport=httpx.MockTransport(handler))
    with pytest.raises(RuntimeError, match="Gmail message conversion failed: id=m1"):
        list(fetch_gmail(token, "work", client=client))


def test_google_gmail_reuses_private_message_cache(tmp_path: Path) -> None:
    token = tmp_path / "token.json"
    write_token(token, '{"token":"access"}')
    cache = tmp_path / "cache"
    detail_requests = 0

    def handler(request: httpx.Request) -> httpx.Response:
        nonlocal detail_requests
        if request.url.path.endswith("/messages"):
            return response({"messages": [{"id": "m1"}]}, request=request)
        detail_requests += 1
        return response(
            {
                "id": "m1",
                "threadId": "t1",
                "internalDate": "1700000000000",
                "payload": {
                    "headers": [{"name": "Subject", "value": "Cached"}],
                    "mimeType": "text/plain",
                    "body": {
                        "data": base64.urlsafe_b64encode(b"Download once").decode(),
                    },
                },
            },
            request=request,
        )

    client = httpx.Client(transport=httpx.MockTransport(handler))
    first = list(fetch_gmail(token, "work", client=client, cache_dir=cache))
    second = list(fetch_gmail(token, "work", client=client, cache_dir=cache))

    assert first == second
    assert detail_requests == 1
    assert (cache / "gmail.sqlite3").stat().st_mode & 0o777 == 0o600
    assert cache.stat().st_mode & 0o777 == 0o700


def test_google_gmail_applies_history_delta_to_persisted_snapshot(tmp_path: Path) -> None:
    token = tmp_path / "token.json"
    write_token(
        token,
        json.dumps(
            {
                "token": "access",
                "refresh_token": "refresh",
                "client_id": "client",
                "token_uri": "https://oauth2.googleapis.com/token",
                "email": "owner@example.test",
            }
        ),
    )
    cache = tmp_path / "cache"
    phase = "full"
    list_requests = 0
    history_requests: list[str] = []

    def message(message_id: str, history_id: str, body: str) -> dict[str, Any]:
        return {
            "id": message_id,
            "historyId": history_id,
            "payload": {
                "headers": [{"name": "Subject", "value": message_id}],
                "mimeType": "text/plain",
                "body": {"data": base64.urlsafe_b64encode(body.encode()).decode()},
            },
        }

    def handler(request: httpx.Request) -> httpx.Response:
        nonlocal list_requests
        path = request.url.path
        if path.endswith("/messages"):
            list_requests += 1
            return response({"messages": [{"id": "m1"}, {"id": "m2"}]}, request=request)
        if path.endswith("/history"):
            history_requests.append(request.url.params["startHistoryId"])
            assert phase == "delta"
            return response(
                {
                    "historyId": "120",
                    "history": [
                        {"id": "110", "messagesDeleted": [{"message": {"id": "m1"}}]},
                        {"id": "115", "messagesAdded": [{"message": {"id": "m3"}}]},
                        {"id": "120", "labelsAdded": [{"message": {"id": "m2"}}]},
                    ],
                },
                request=request,
            )
        message_id = path.rsplit("/", 1)[-1]
        if phase == "full":
            return response(
                {
                    "m1": message("m1", "100", "one"),
                    "m2": message("m2", "105", "two"),
                }[message_id],
                request=request,
            )
        return response(
            {
                "m2": message("m2", "120", "two updated"),
                "m3": message("m3", "115", "three"),
            }[message_id],
            request=request,
        )

    client = httpx.Client(transport=httpx.MockTransport(handler))
    first = list(fetch_gmail(token, "work", client=client, cache_dir=cache))
    phase = "delta"
    second = list(fetch_gmail(token, "work", client=client, cache_dir=cache))

    assert [document.source_id for document in first] == ["m1", "m2"]
    assert [document.source_id for document in second] == ["m2", "m3"]
    assert second[0].content.endswith("two updated")
    assert list_requests == 1, "the delta run must not relist the mailbox"
    assert history_requests == ["100"], "the cursor must start at the oldest cached history id"
    connection = sqlite3.connect(cache / "gmail.sqlite3")
    try:
        cursor = connection.execute("SELECT history_id FROM sync_state").fetchone()
        cached_ids = connection.execute("SELECT id FROM messages ORDER BY id").fetchall()
    finally:
        connection.close()
    assert cursor == ("120",)
    assert cached_ids == [("m2",), ("m3",)]


def test_google_gmail_rebuilds_when_history_cursor_expires(tmp_path: Path) -> None:
    token = tmp_path / "token.json"
    write_token(token, '{"token":"access","email":"owner@example.test"}')
    cache = tmp_path / "cache"
    phase = "full"
    list_requests = 0
    history_requests = 0

    def message(message_id: str, history_id: str) -> dict[str, Any]:
        return {
            "id": message_id,
            "historyId": history_id,
            "payload": {
                "headers": [{"name": "Subject", "value": message_id}],
                "mimeType": "text/plain",
                "body": {
                    "data": base64.urlsafe_b64encode(message_id.encode()).decode(),
                },
            },
        }

    def handler(request: httpx.Request) -> httpx.Response:
        nonlocal history_requests, list_requests
        path = request.url.path
        if path.endswith("/history"):
            history_requests += 1
            assert phase == "expired"
            return response({"error": "historyExpired"}, status=404, request=request)
        if path.endswith("/messages"):
            list_requests += 1
            message_id = "m1" if phase == "full" else "m2"
            return response({"messages": [{"id": message_id}]}, request=request)
        message_id = path.rsplit("/", 1)[-1]
        return response(
            message(message_id, "100" if message_id == "m1" else "200"), request=request
        )

    client = httpx.Client(transport=httpx.MockTransport(handler))
    first = list(fetch_gmail(token, "work", client=client, cache_dir=cache))
    phase = "expired"
    second = list(fetch_gmail(token, "work", client=client, cache_dir=cache))

    assert [document.source_id for document in first] == ["m1"]
    assert [document.source_id for document in second] == ["m2"]
    assert history_requests == 1
    assert list_requests == 2, "expired history must fall back to a full listing"
    connection = sqlite3.connect(cache / "gmail.sqlite3")
    try:
        cached_ids = connection.execute("SELECT id FROM messages").fetchall()
        cursor = connection.execute("SELECT history_id FROM sync_state").fetchone()
    finally:
        connection.close()
    assert cached_ids == [("m2",)]
    assert cursor == ("200",)


def test_google_gmail_invalidates_cursor_when_account_scope_changes(tmp_path: Path) -> None:
    token = tmp_path / "token.json"
    write_token(token, '{"token":"access","email":"first@example.test"}')
    cache = tmp_path / "cache"
    phase = "first"
    list_requests = 0
    history_requests = 0

    def message(message_id: str) -> dict[str, Any]:
        return {
            "id": message_id,
            "historyId": "100",
            "payload": {
                "headers": [{"name": "Subject", "value": message_id}],
                "mimeType": "text/plain",
                "body": {"data": base64.urlsafe_b64encode(message_id.encode()).decode()},
            },
        }

    def handler(request: httpx.Request) -> httpx.Response:
        nonlocal history_requests, list_requests
        path = request.url.path
        if path.endswith("/history"):
            history_requests += 1
            return response({"historyId": "110", "history": []}, request=request)
        if path.endswith("/messages"):
            list_requests += 1
            message_id = "m1" if phase == "first" else "m2"
            return response({"messages": [{"id": message_id}]}, request=request)
        return response(message(path.rsplit("/", 1)[-1]), request=request)

    client = httpx.Client(transport=httpx.MockTransport(handler))
    first = list(fetch_gmail(token, "work", client=client, cache_dir=cache))
    write_token(token, '{"token":"access","email":"second@example.test"}')
    phase = "second"
    second = list(fetch_gmail(token, "work", client=client, cache_dir=cache))

    assert [document.source_id for document in first] == ["m1"]
    assert [document.source_id for document in second] == ["m2"]
    assert list_requests == 2, "a changed account must rebuild from a listing"
    assert history_requests == 0, "a changed account must not reuse the old cursor"


def test_google_gmail_capped_run_does_not_prune_cached_messages(tmp_path: Path) -> None:
    token = tmp_path / "token.json"
    write_token(token, '{"token":"access"}')
    cache = tmp_path / "cache"
    detail_requests = 0

    def handler(request: httpx.Request) -> httpx.Response:
        nonlocal detail_requests
        if request.url.path.endswith("/messages"):
            maximum = int(request.url.params.get("maxResults") or 500)
            return response(
                {"messages": [{"id": "m1"}, {"id": "m2"}][:maximum]},
                request=request,
            )
        detail_requests += 1
        message_id = request.url.path.rsplit("/", 1)[-1]
        return response(
            {
                "id": message_id,
                "payload": {
                    "headers": [{"name": "Subject", "value": message_id}],
                    "mimeType": "text/plain",
                    "body": {
                        "data": base64.urlsafe_b64encode(message_id.encode()).decode(),
                    },
                },
            },
            request=request,
        )

    client = httpx.Client(transport=httpx.MockTransport(handler))
    full = list(fetch_gmail(token, "work", client=client, cache_dir=cache))
    capped = list(fetch_gmail(token, "work", client=client, cache_dir=cache, max_documents=1))

    assert [document.source_id for document in full] == ["m1", "m2"]
    assert [document.source_id for document in capped] == ["m1"]
    assert detail_requests == 2, "the capped run must reuse cached messages"
    connection = sqlite3.connect(cache / "gmail.sqlite3")
    try:
        messages = connection.execute("SELECT id FROM messages ORDER BY id").fetchall()
    finally:
        connection.close()
    assert messages == [("m1",), ("m2",)], "a capped run must not prune cached messages"


def test_google_gmail_bounded_run_commits_new_cache_content(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    token = tmp_path / "token.json"
    write_token(token, '{"token":"access"}')
    cache = tmp_path / "cache"
    fail = False

    def handler(request: httpx.Request) -> httpx.Response:
        if request.url.path.endswith("/messages"):
            return response({"messages": [{"id": "m1"}]}, request=request)
        if fail:
            return response({"error": "forbidden"}, status=403, request=request)
        return response(
            {
                "id": "m1",
                "payload": {
                    "headers": [{"name": "Subject", "value": "Cached"}],
                    "mimeType": "text/plain",
                    "body": {
                        "data": base64.urlsafe_b64encode(b"bounded cache body").decode(),
                    },
                },
            },
            request=request,
        )

    client = httpx.Client(transport=httpx.MockTransport(handler))
    first = list(fetch_gmail(token, "work", client=client, cache_dir=cache, max_documents=1))
    fail = True
    second = list(fetch_gmail(token, "work", client=client, cache_dir=cache, max_documents=1))

    assert first[0].content.endswith("bounded cache body")
    assert second[0].content == first[0].content


def test_google_gmail_retries_transient_bad_request_detail(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    token = tmp_path / "token.json"
    write_token(token, '{"token":"access"}')
    attempts = 0
    delays: list[float] = []

    def handler(request: httpx.Request) -> httpx.Response:
        nonlocal attempts
        if request.url.path.endswith("/messages"):
            return response(
                {"messages": [{"id": "m1"}]},
                request=request,
            )
        attempts += 1
        if attempts <= 3:
            return response({"error": "transient"}, status=400, request=request)
        return response(
            {
                "id": "m1",
                "threadId": "t1",
                "internalDate": "1700000000000",
                "payload": {
                    "headers": [{"name": "Subject", "value": "Recovered"}],
                    "mimeType": "text/plain",
                    "body": {
                        "data": base64.urlsafe_b64encode(b"Recovered body").decode(),
                    },
                },
            },
            request=request,
        )

    monkeypatch.setattr(google.time, "sleep", delays.append)
    client = httpx.Client(transport=httpx.MockTransport(handler))
    documents = list(fetch_gmail(token, "work", client=client, max_documents=1))

    assert [document.source_id for document in documents] == ["m1"]
    assert documents[0].title == "Recovered"
    assert attempts == 4
    assert delays == [0.25, 0.75, 1.5]


def test_google_gmail_detail_retries_a_throttled_403(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str]
) -> None:
    token = tmp_path / "token.json"
    write_token(token, '{"token":"access"}')
    attempts = 0
    delays: list[float] = []

    def handler(request: httpx.Request) -> httpx.Response:
        nonlocal attempts
        if request.url.path.endswith("/messages"):
            return response({"messages": [{"id": "throttled"}]}, request=request)
        attempts += 1
        # Outlast the session's two cheap retries: this is the sustained
        # throttle that used to be misread as an inaccessible message.
        if attempts <= 4:
            return response(
                {"error": {"errors": [{"reason": "userRateLimitExceeded"}]}, "code": 403},
                status=403,
                request=request,
            )
        return response(
            {
                "id": "throttled",
                "threadId": "t1",
                "internalDate": "1700000000000",
                "payload": {
                    "headers": [{"name": "Subject", "value": "Recovered"}],
                    "mimeType": "text/plain",
                    "body": {"data": base64.urlsafe_b64encode(b"Recovered body").decode()},
                },
            },
            request=request,
        )

    monkeypatch.setattr(google.time, "sleep", delays.append)
    client = httpx.Client(transport=httpx.MockTransport(handler))
    documents = list(fetch_gmail(token, "work", client=client, max_documents=1))

    # A rate-limit 403 is a throttle, not an inaccessible message: it must not be
    # skipped, because one skip too many fails the whole source closed.
    assert [document.source_id for document in documents] == ["throttled"]
    assert documents[0].title == "Recovered"
    assert 1.0 in delays
    assert "gmail message skipped" not in capsys.readouterr().err


def test_google_gmail_full_mode_recovers_details_on_second_pass(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str]
) -> None:
    token = tmp_path / "token.json"
    write_token(token, '{"token":"access"}')
    delays: list[float] = []
    throttled = True

    def handler(request: httpx.Request) -> httpx.Response:
        if request.url.path.endswith("/messages"):
            return response({"messages": [{"id": "throttled"}]}, request=request)
        if throttled:
            return response(
                {"error": {"errors": [{"reason": "userRateLimitExceeded"}]}, "code": 403},
                status=403,
                request=request,
            )
        return response(
            {
                "id": "throttled",
                "threadId": "t1",
                "internalDate": "1700000000000",
                "payload": {
                    "headers": [{"name": "Subject", "value": "Recovered"}],
                    "mimeType": "text/plain",
                    "body": {"data": base64.urlsafe_b64encode(b"Recovered body").decode()},
                },
            },
            request=request,
        )

    def record_sleep(delay: float) -> None:
        # The quota window resets while the second pass waits.
        nonlocal throttled
        delays.append(delay)
        if delay == google.GMAIL_SECOND_PASS_PAUSE_SECONDS:
            throttled = False

    monkeypatch.setattr(google.time, "sleep", record_sleep)
    client = httpx.Client(transport=httpx.MockTransport(handler))
    # A full run must not fail closed on throttling that outlasts the per-request
    # backoff: the second pass retries the denied details before refusing.
    documents = list(fetch_gmail(token, "work", client=client))

    assert [document.source_id for document in documents] == ["throttled"]
    assert documents[0].title == "Recovered"
    assert google.GMAIL_SECOND_PASS_PAUSE_SECONDS in delays
    assert "gmail message skipped" not in capsys.readouterr().err


def test_google_gmail_skips_isolated_inaccessible_message(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str]
) -> None:
    token = tmp_path / "token.json"
    write_token(token, '{"token":"access"}')
    monkeypatch.setattr(google, "GMAIL_SECOND_PASS_PAUSE_SECONDS", 0.0)

    def handler(request: httpx.Request) -> httpx.Response:
        if request.url.path.endswith("/messages"):
            return response(
                {"messages": [{"id": "available"}, {"id": "denied"}]},
                request=request,
            )
        if request.url.path.endswith("/denied"):
            return response({"error": "forbidden"}, status=403, request=request)
        return response(
            {
                "id": "available",
                "threadId": "t1",
                "internalDate": "1700000000000",
                "payload": {
                    "headers": [{"name": "Subject", "value": "Available"}],
                    "mimeType": "text/plain",
                    "body": {
                        "data": base64.urlsafe_b64encode(b"Still indexed").decode(),
                    },
                },
            },
            request=request,
        )

    client = httpx.Client(transport=httpx.MockTransport(handler))
    # Bounded trials tolerate an isolated denied detail; complete runs fail closed.
    documents = list(fetch_gmail(token, "work", client=client, max_documents=10))

    assert [document.source_id for document in documents] == ["available"]
    assert "gmail message skipped: id=denied status=403" in capsys.readouterr().err


def test_google_gmail_full_mode_rejects_isolated_detail_denial(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    token = tmp_path / "token.json"
    write_token(token, '{"token":"access"}')
    monkeypatch.setattr(google, "GMAIL_SECOND_PASS_PAUSE_SECONDS", 0.0)

    def handler(request: httpx.Request) -> httpx.Response:
        if request.url.path.endswith("/messages"):
            return response(
                {"messages": [{"id": "available"}, {"id": "denied"}]},
                request=request,
            )
        if request.url.path.endswith("/denied"):
            return response({"error": "forbidden"}, status=403, request=request)
        return response(
            {
                "id": "available",
                "threadId": "t1",
                "internalDate": "1700000000000",
                "payload": {
                    "headers": [{"name": "Subject", "value": "Available"}],
                    "mimeType": "text/plain",
                    "body": {"data": base64.urlsafe_b64encode(b"Still indexed").decode()},
                },
            },
            request=request,
        )

    client = httpx.Client(transport=httpx.MockTransport(handler))
    with pytest.raises(RuntimeError, match="Gmail message detail unavailable: id=denied"):
        list(fetch_gmail(token, "work", client=client))


def test_google_gmail_refuses_broad_detail_denial(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    token = tmp_path / "token.json"
    write_token(token, '{"token":"access"}')
    monkeypatch.setattr(google, "GMAIL_SECOND_PASS_PAUSE_SECONDS", 0.0)
    client = httpx.Client(
        transport=httpx.MockTransport(
            lambda request: response(
                {"messages": [{"id": f"m{index}"} for index in range(11)]},
                request=request,
            )
        )
    )
    monkeypatch.setattr(
        google,
        "_fetch_gmail_message",
        lambda _session, _message_id, **_kwargs: None,
    )

    with pytest.raises(RuntimeError, match="refusing partial snapshot"):
        list(fetch_gmail(token, "work", client=client))


def test_google_calendar_normalizes_events(tmp_path: Path) -> None:
    token = tmp_path / "token.json"
    write_token(token, '{"token":"access"}')

    def handler(request: httpx.Request) -> httpx.Response:
        if request.url.path.endswith("/calendarList"):
            return response(
                {"items": [{"id": "primary", "summary": "Work"}]},
                request=request,
            )
        return response(
            {
                "items": [
                    {
                        "id": "event-1",
                        "summary": "Release review",
                        "description": "Approve the rollout.",
                        "start": {"dateTime": "2026-07-29T12:00:00Z"},
                        "end": {"dateTime": "2026-07-29T12:30:00Z"},
                        "updated": "2026-07-29T11:00:00Z",
                        "htmlLink": "https://calendar.google.com/event?eid=1",
                        "status": "confirmed",
                        "attendees": [{"email": "ada@example.test"}],
                    }
                ]
            },
            request=request,
        )

    documents = list(
        fetch_calendar(
            token,
            "work",
            client=httpx.Client(transport=httpx.MockTransport(handler)),
        )
    )

    assert documents[0].source_id == "primary:event-1"
    assert "Approve the rollout." in documents[0].content
    assert documents[0].metadata["attendees"] == ["ada@example.test"]


def test_calendar_full_listing_reuses_cutoff_across_pages(monkeypatch: pytest.MonkeyPatch) -> None:
    real_datetime = dt.datetime
    calls = 0

    class Clock(real_datetime):
        @classmethod
        def now(cls, tz: dt.tzinfo | None = None) -> dt.datetime:
            nonlocal calls
            calls += 1
            return real_datetime(2026, 1, 1, tzinfo=dt.UTC) + dt.timedelta(seconds=calls)

    class Session:
        requests: ClassVar[list[dict[str, Any]]] = []

        def request(self, *_args: Any, **kwargs: Any) -> httpx.Response:
            params = kwargs["params"].copy()
            self.requests.append(params)
            if "pageToken" not in params:
                return response({"items": [], "nextPageToken": "page-2"})
            return response({"items": [], "nextSyncToken": "s1"})

    monkeypatch.setattr(google.dt, "datetime", Clock)
    session = Session()
    db = sqlite3.connect(":memory:")
    db.execute("CREATE TABLE events(calendar_id TEXT, event_id TEXT, body TEXT)")
    assert google._apply_calendar_pages(session, db, "primary", "budget", None) == "s1"
    assert len(session.requests) == 2
    assert session.requests[0]["timeMin"] == session.requests[1]["timeMin"]


def test_calendar_uncached_listing_reuses_cutoff_across_pages(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    token = tmp_path / "token.json"
    write_token(token, '{"token":"access"}')
    real_datetime = dt.datetime
    calls = 0
    requests: list[httpx.Request] = []

    class Clock(real_datetime):
        @classmethod
        def now(cls, tz: dt.tzinfo | None = None) -> dt.datetime:
            nonlocal calls
            calls += 1
            return real_datetime(2026, 1, 1, tzinfo=dt.UTC) + dt.timedelta(seconds=calls)

    def handler(request: httpx.Request) -> httpx.Response:
        if request.url.path.endswith("/calendarList"):
            return response({"items": [{"id": "primary"}]}, request=request)
        requests.append(request)
        if "pageToken" not in request.url.params:
            return response({"items": [], "nextPageToken": "next"}, request=request)
        return response({"items": []}, request=request)

    monkeypatch.setattr(google.dt, "datetime", Clock)
    client = httpx.Client(transport=httpx.MockTransport(handler))
    assert list(fetch_calendar(token, "work", client=client, max_documents=10)) == []
    assert len(requests) == 2
    assert requests[0].url.params["timeMin"] == requests[1].url.params["timeMin"]


def test_filtered_calendar_rebuild_ages_out_old_event(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    token = tmp_path / "token.json"
    write_token(token, '{"token":"access"}')
    cache = tmp_path / "cache"
    real_datetime = dt.datetime
    current = real_datetime(2026, 1, 1, tzinfo=dt.UTC)
    event_end = real_datetime(2021, 1, 3, tzinfo=dt.UTC)

    class Clock(real_datetime):
        @classmethod
        def now(cls, tz: dt.tzinfo | None = None) -> dt.datetime:
            return current

    def handler(request: httpx.Request) -> httpx.Response:
        if request.url.path.endswith("/calendarList"):
            return response({"items": [{"id": "primary"}]}, request=request)
        cutoff = real_datetime.fromisoformat(request.url.params["timeMin"])
        event = {
            "id": "old",
            "summary": "Budget",
            "start": {"dateTime": "2021-01-02T00:00:00Z"},
            "end": {"dateTime": "2021-01-03T00:00:00Z"},
        }
        return response({"items": [event] if event_end > cutoff else []}, request=request)

    monkeypatch.setattr(google.dt, "datetime", Clock)
    client = httpx.Client(transport=httpx.MockTransport(handler))
    first = list(fetch_calendar(token, "work", query="budget", client=client, cache_dir=cache))
    assert [doc.source_id for doc in first] == ["primary:old"]
    current = real_datetime(2026, 1, 3, tzinfo=dt.UTC)
    assert list(fetch_calendar(token, "work", query="budget", client=client, cache_dir=cache)) == []
    with sqlite3.connect(cache / "calendar.sqlite3") as db:
        assert db.execute("SELECT count(*) FROM events").fetchone() == (0,)


def test_calendar_tokenless_full_snapshots_replace_stale_cached_events(tmp_path: Path) -> None:
    token = tmp_path / "token.json"
    write_token(token, '{"token":"access"}')
    cache = tmp_path / "cache"
    phase = "initial"

    def handler(request: httpx.Request) -> httpx.Response:
        if request.url.path.endswith("/calendarList"):
            return response({"items": [{"id": "primary"}]}, request=request)
        assert "syncToken" not in request.url.params
        items = (
            [{"id": "old", "summary": "Old event", "start": {"date": "2026-01-01"}}]
            if phase == "initial"
            else []
        )
        return response({"items": items}, request=request)

    client = httpx.Client(transport=httpx.MockTransport(handler))
    assert [
        doc.source_id for doc in fetch_calendar(token, "work", client=client, cache_dir=cache)
    ] == ["primary:old"]
    phase = "later"
    assert list(fetch_calendar(token, "work", client=client, cache_dir=cache)) == []


def test_calendar_filtered_query_never_uses_unfiltered_delta(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    recorded_scopes: list[str] = []
    original_scope = google._calendar_scope_fingerprint

    def capture_scope(*args: Any) -> str:
        scope = original_scope(*args)
        recorded_scopes.append(scope)
        return scope

    monkeypatch.setattr(google, "_calendar_scope_fingerprint", capture_scope)
    token = tmp_path / "token.json"
    write_token(token, '{"token":"access"}')
    cache = tmp_path / "cache"
    phase = "initial"
    requests: list[httpx.Request] = []

    def handler(request: httpx.Request) -> httpx.Response:
        if request.url.path.endswith("/calendarList"):
            return response({"items": [{"id": "primary"}]}, request=request)
        requests.append(request)
        old = {"id": "old", "summary": "Budget", "start": {"date": "2026-01-01"}}
        unrelated = {"id": "other", "summary": "Dentist", "start": {"date": "2026-01-01"}}
        if "syncToken" in request.url.params:
            return response({"items": [unrelated], "nextSyncToken": "s2"}, request=request)
        return response(
            {"items": [old] if phase == "initial" else [], "nextSyncToken": "s1"}, request=request
        )

    client = httpx.Client(transport=httpx.MockTransport(handler))
    assert [
        doc.source_id
        for doc in fetch_calendar(token, "work", query="budget", client=client, cache_dir=cache)
    ] == ["primary:old"]
    # A previous version may have persisted a token for this filtered scope.
    with sqlite3.connect(cache / "calendar.sqlite3") as db:
        db.execute(
            "INSERT INTO sync_tokens VALUES(?,?,?)", ("primary", recorded_scopes[0], "legacy")
        )
    phase = "later"
    assert list(fetch_calendar(token, "work", query="budget", client=client, cache_dir=cache)) == []
    with sqlite3.connect(cache / "calendar.sqlite3") as db:
        assert db.execute("SELECT count(*) FROM sync_tokens").fetchone() == (0,)
    assert all(
        request.url.params.get("q") == "budget" and "syncToken" not in request.url.params
        for request in requests
    )


def test_calendar_failed_full_rebuild_rolls_back_every_calendar(tmp_path: Path) -> None:
    token = tmp_path / "token.json"
    write_token(token, '{"token":"access"}')
    cache = tmp_path / "cache"
    phase = "initial"

    def handler(request: httpx.Request) -> httpx.Response:
        if request.url.path.endswith("/calendarList"):
            return response({"items": [{"id": "first"}, {"id": "second"}]}, request=request)
        if phase == "failure" and "/second/" in request.url.path:
            return response({"items": "malformed"}, request=request)
        name = "first" if "/first/" in request.url.path else "second"
        events = [{"id": name, "summary": phase, "start": {"date": "2026-01-01"}}]
        return response({"items": events}, request=request)

    client = httpx.Client(transport=httpx.MockTransport(handler))
    initial = list(fetch_calendar(token, "work", client=client, cache_dir=cache))
    assert {doc.source_id for doc in initial} == {"first:first", "second:second"}
    phase = "failure"
    with pytest.raises(RuntimeError, match="Calendar event list is not a list"):
        list(fetch_calendar(token, "work", client=client, cache_dir=cache))
    with sqlite3.connect(cache / "calendar.sqlite3") as db:
        rows = db.execute("SELECT calendar_id,body FROM events ORDER BY calendar_id").fetchall()
    assert [(calendar, json.loads(body)["summary"]) for calendar, body in rows] == [
        ("first", "initial"),
        ("second", "initial"),
    ]


def test_google_calendar_reuses_persisted_sync_token_and_snapshot(
    tmp_path: Path,
) -> None:
    token = tmp_path / "token.json"
    write_token(
        token,
        '{"token":"access","refresh_token":"refresh","client_id":"client",'
        '"token_uri":"https://oauth2.googleapis.com/token"}',
    )
    cache = tmp_path / "cache"
    phase = 0
    event_requests: list[httpx.Request] = []

    def handler(request: httpx.Request) -> httpx.Response:
        nonlocal phase
        if request.url.path.endswith("/calendarList"):
            return response(
                {"items": [{"id": "primary", "summary": "Work"}]},
                request=request,
            )
        event_requests.append(request)
        if phase == 0:
            return response(
                {
                    "items": [
                        {
                            "id": "event-1",
                            "summary": "Keep this event",
                            "start": {"dateTime": "2026-07-29T12:00:00Z"},
                            "end": {"dateTime": "2026-07-29T12:30:00Z"},
                            "updated": "2026-07-29T11:00:00Z",
                        },
                        {
                            "id": "event-2",
                            "summary": "Remove this event",
                            "start": {"dateTime": "2026-07-29T13:00:00Z"},
                            "end": {"dateTime": "2026-07-29T13:30:00Z"},
                            "updated": "2026-07-29T11:00:00Z",
                        },
                    ],
                    "nextSyncToken": "sync-1",
                },
                request=request,
            )
        assert request.url.params.get("syncToken") == "sync-1"
        assert request.url.params.get("showDeleted") == "true"
        return response(
            {
                "items": [
                    {"id": "event-2", "status": "cancelled"},
                    {
                        "id": "event-3",
                        "summary": "New event",
                        "start": {"dateTime": "2026-07-30T12:00:00Z"},
                        "end": {"dateTime": "2026-07-30T12:30:00Z"},
                        "updated": "2026-07-30T11:00:00Z",
                    },
                ],
                "nextSyncToken": "sync-2",
            },
            request=request,
        )

    client = httpx.Client(transport=httpx.MockTransport(handler))
    first = list(fetch_calendar(token, "work", client=client, cache_dir=cache))
    # A normal OAuth refresh changes only the short-lived access token. The
    # durable calendar cursor must survive that rotation.
    write_token(
        token,
        '{"token":"rotated-access","refresh_token":"refresh","client_id":"client",'
        '"token_uri":"https://oauth2.googleapis.com/token"}',
    )
    phase = 1
    second = list(fetch_calendar(token, "work", client=client, cache_dir=cache))

    assert [document.source_id for document in first] == [
        "primary:event-1",
        "primary:event-2",
    ]
    assert [document.source_id for document in second] == [
        "primary:event-1",
        "primary:event-3",
    ]
    assert len(event_requests) == 2
    assert "syncToken" not in event_requests[0].url.params
    assert event_requests[1].url.params["syncToken"] == "sync-1"


def test_google_calendar_rebuilds_when_sync_token_expires(tmp_path: Path) -> None:
    token = tmp_path / "token.json"
    write_token(token, '{"token":"access"}')
    cache = tmp_path / "cache"
    phase = 0
    event_requests: list[httpx.Request] = []

    def handler(request: httpx.Request) -> httpx.Response:
        nonlocal phase
        if request.url.path.endswith("/calendarList"):
            return response(
                {"items": [{"id": "primary", "summary": "Work"}]},
                request=request,
            )
        event_requests.append(request)
        if phase == 0:
            return response(
                {
                    "items": [
                        {
                            "id": "old",
                            "summary": "Old",
                            "start": {"dateTime": "2026-07-29T12:00:00Z"},
                            "end": {"dateTime": "2026-07-29T12:30:00Z"},
                            "updated": "2026-07-29T11:00:00Z",
                        }
                    ],
                    "nextSyncToken": "expired-token",
                },
                request=request,
            )
        if phase == 1:
            phase = 2
            return response({"error": "sync token expired"}, status=410, request=request)
        assert "syncToken" not in request.url.params
        return response(
            {
                "items": [
                    {
                        "id": "replacement",
                        "summary": "Replacement",
                        "start": {"dateTime": "2026-07-30T12:00:00Z"},
                        "end": {"dateTime": "2026-07-30T12:30:00Z"},
                        "updated": "2026-07-30T11:00:00Z",
                    }
                ],
                "nextSyncToken": "fresh-token",
            },
            request=request,
        )

    client = httpx.Client(transport=httpx.MockTransport(handler))
    list(fetch_calendar(token, "work", client=client, cache_dir=cache))
    phase = 1
    rebuilt = list(fetch_calendar(token, "work", client=client, cache_dir=cache))

    assert [document.source_id for document in rebuilt] == ["primary:replacement"]
    assert event_requests[1].url.params["syncToken"] == "expired-token"
    assert "syncToken" not in event_requests[2].url.params


def test_google_calendar_caps_listing_page_and_documents(tmp_path: Path) -> None:
    token = tmp_path / "token.json"
    write_token(token, '{"token":"access"}')
    event_limits: list[str] = []

    def handler(request: httpx.Request) -> httpx.Response:
        if request.url.path.endswith("/calendarList"):
            return response({"items": [{"id": "primary", "summary": "Work"}]}, request=request)
        event_limits.append(request.url.params.get("maxResults", ""))
        return response(
            {
                "items": [
                    {
                        "id": "event-1",
                        "summary": "First",
                        "start": {"dateTime": "2026-07-29T12:00:00Z"},
                        "end": {"dateTime": "2026-07-29T12:30:00Z"},
                        "updated": "2026-07-29T11:00:00Z",
                    },
                    {
                        "id": "event-2",
                        "summary": "Second",
                        "start": {"dateTime": "2026-07-29T13:00:00Z"},
                        "end": {"dateTime": "2026-07-29T13:30:00Z"},
                        "updated": "2026-07-29T11:00:00Z",
                    },
                ]
            },
            request=request,
        )

    documents = list(
        fetch_calendar(
            token,
            "work",
            client=httpx.Client(transport=httpx.MockTransport(handler)),
            max_documents=1,
        )
    )

    assert [document.source_id for document in documents] == ["primary:event-1"]
    assert event_limits == ["1"]


def test_google_calendar_collapses_recurring_occurrences(tmp_path: Path) -> None:
    token = tmp_path / "token.json"
    write_token(token, '{"token":"access"}')

    def handler(request: httpx.Request) -> httpx.Response:
        if request.url.path.endswith("/calendarList"):
            return response(
                {"items": [{"id": "primary", "summary": "Work"}]},
                request=request,
            )
        return response(
            {
                "items": [
                    {
                        "id": "instance-1",
                        "recurringEventId": "daily-standup",
                        "summary": "Standup",
                        "start": {"dateTime": "2026-07-28T12:00:00Z"},
                        "end": {"dateTime": "2026-07-28T12:15:00Z"},
                        "updated": "2026-07-28T13:00:00Z",
                        "attendees": [{"email": "ada@example.test"}],
                    },
                    {
                        "id": "instance-2",
                        "recurringEventId": "daily-standup",
                        "summary": "Standup",
                        "start": {"dateTime": "2026-07-29T12:00:00Z"},
                        "end": {"dateTime": "2026-07-29T12:15:00Z"},
                        "updated": "2026-07-29T13:00:00Z",
                        "attendees": [{"email": "grace@example.test"}],
                    },
                ]
            },
            request=request,
        )

    documents = list(
        fetch_calendar(
            token,
            "work",
            client=httpx.Client(transport=httpx.MockTransport(handler)),
        )
    )

    assert len(documents) == 1
    assert documents[0].source_id == "primary:recurring:daily-standup"
    assert "2 occurrences" in documents[0].content
    assert documents[0].metadata["occurrence_count"] == 2
    assert documents[0].metadata["attendees"] == [
        "ada@example.test",
        "grace@example.test",
    ]


def test_google_calendar_skips_malformed_events(
    tmp_path: Path, capsys: pytest.CaptureFixture[str]
) -> None:
    token = tmp_path / "token.json"
    write_token(token, '{"token":"access"}')

    def handler(request: httpx.Request) -> httpx.Response:
        if request.url.path.endswith("/calendarList"):
            return response({"items": [{"id": "primary", "summary": "Work"}]}, request=request)
        return response(
            {
                "items": [
                    {"id": "broken", "start": "not-an-object"},
                    {
                        "id": "valid",
                        "summary": "Keep this event",
                        "start": {"dateTime": "2026-07-29T12:00:00Z"},
                        "end": {"dateTime": "2026-07-29T12:30:00Z"},
                        "updated": "2026-07-29T11:00:00Z",
                    },
                ]
            },
            request=request,
        )

    documents = list(
        fetch_calendar(
            token,
            "work",
            client=httpx.Client(transport=httpx.MockTransport(handler)),
            max_documents=10,
        )
    )

    assert [document.source_id for document in documents] == ["primary:valid"]
    assert "Calendar event skipped: id=broken" in capsys.readouterr().err


def test_google_calendar_full_mode_rejects_malformed_events(tmp_path: Path) -> None:
    token = tmp_path / "token.json"
    write_token(token, '{"token":"access"}')

    def handler(request: httpx.Request) -> httpx.Response:
        if request.url.path.endswith("/calendarList"):
            return response({"items": [{"id": "primary", "summary": "Work"}]}, request=request)
        return response(
            {"items": [{"id": "broken", "start": "not-an-object"}]},
            request=request,
        )

    client = httpx.Client(transport=httpx.MockTransport(handler))
    with pytest.raises(RuntimeError, match="Calendar event conversion failed: id=broken"):
        list(fetch_calendar(token, "work", client=client))


def test_google_calendar_full_mode_rejects_invalid_next_page_token(tmp_path: Path) -> None:
    token = tmp_path / "token.json"
    write_token(token, '{"token":"access"}')

    def handler(request: httpx.Request) -> httpx.Response:
        if request.url.path.endswith("/calendarList"):
            return response({"items": [{"id": "primary"}]}, request=request)
        return response({"items": [], "nextPageToken": 123}, request=request)

    client = httpx.Client(transport=httpx.MockTransport(handler))
    with pytest.raises(RuntimeError, match="Calendar events have invalid nextPageToken"):
        list(fetch_calendar(token, "work", client=client))


def test_google_session_refreshes_and_secures_token_file(tmp_path: Path) -> None:
    token = tmp_path / "token.json"
    write_token(
        token,
        json.dumps(
            {
                "refresh_token": "refresh",
                "client_id": "client",
                "client_secret": "secret",
                "token_uri": "https://oauth2.googleapis.com/token",
            }
        ),
    )

    def handler(request: httpx.Request) -> httpx.Response:
        if request.url.host == "oauth2.googleapis.com":
            return response({"access_token": "new-access", "expires_in": 100}, request=request)
        return response({"ok": True}, request=request)

    client = httpx.Client(transport=httpx.MockTransport(handler))
    with GoogleSession(token, client) as session:
        assert session.request("GET", "https://api.test/data").json() == {"ok": True}

    saved = json.loads(token.read_text(encoding="utf-8"))
    assert saved["token"] == "new-access"
    assert token.stat().st_mode & 0o777 == 0o600


def test_google_session_retries_unauthorized_response(tmp_path: Path) -> None:
    token = tmp_path / "token.json"
    write_token(
        token,
        json.dumps(
            {
                "token": "expired",
                "refresh_token": "refresh",
                "client_id": "client",
                "client_secret": "secret",
            }
        ),
    )
    calls = 0

    def handler(request: httpx.Request) -> httpx.Response:
        nonlocal calls
        if request.url.path == "/token":
            return response({"access_token": "fresh"}, request=request)
        calls += 1
        return response({"ok": True}, 401 if calls == 1 else 200, request)

    client = httpx.Client(transport=httpx.MockTransport(handler))
    with GoogleSession(token, client) as session:
        assert session.request("GET", "https://api.test/data").json() == {"ok": True}
    assert calls == 2


def test_google_session_refresh_allows_desktop_client_without_secret(tmp_path: Path) -> None:
    token = tmp_path / "token.json"
    write_token(
        token,
        json.dumps({"refresh_token": "refresh", "client_id": "desktop-client"}),
    )

    def handler(request: httpx.Request) -> httpx.Response:
        assert b"client_secret" not in request.content
        return response({"access_token": "fresh"}, request=request)

    with GoogleSession(
        token,
        httpx.Client(transport=httpx.MockTransport(handler)),
    ) as session:
        assert session._access_token() == "fresh"


@pytest.mark.parametrize("code", ["invalid_grant", "invalid_client"])
def test_google_session_reports_sanitized_refresh_error_code(tmp_path: Path, code: str) -> None:
    token = tmp_path / "token.json"
    write_token(
        token,
        json.dumps(
            {
                "refresh_token": "refresh-token-secret",
                "client_id": "client-id-secret",
            }
        ),
    )

    def handler(request: httpx.Request) -> httpx.Response:
        return response(
            {
                "error": code,
                "error_description": "do not expose this provider detail or token",
            },
            status=400,
            request=request,
        )

    with (
        GoogleSession(token, httpx.Client(transport=httpx.MockTransport(handler))) as session,
        pytest.raises(RuntimeError, match=rf"Google OAuth refresh failed \(400: {code}\)") as error,
    ):
        session._access_token()

    message = str(error.value)
    assert "refresh-token-secret" not in message
    assert "client-id-secret" not in message
    assert "do not expose" not in message
    if code == "invalid_grant":
        assert "reauthorize the Google source" in message


def test_google_session_keeps_unknown_refresh_error_generic(tmp_path: Path) -> None:
    token = tmp_path / "token.json"
    write_token(token, json.dumps({"refresh_token": "refresh", "client_id": "client"}))

    def handler(request: httpx.Request) -> httpx.Response:
        return httpx.Response(
            400,
            content=b'{"error":"provider-specific-secret","error_description":"private"}',
            request=request,
        )

    with (
        GoogleSession(token, httpx.Client(transport=httpx.MockTransport(handler))) as session,
        pytest.raises(RuntimeError, match=r"Google OAuth refresh failed \(400\)$") as error,
    ):
        session._access_token()

    assert "provider-specific-secret" not in str(error.value)
    assert "private" not in str(error.value)


def test_google_helpers_normalize_html_dates_and_snippets() -> None:
    assert _plain_text("<style>x{}</style><p>Hello &amp; world</p>", "text/html") == "Hello & world"
    assert _timestamp("Tue, 29 Jul 2026 12:00:00 +0000").year == 2026
    message = _gmail_document(
        {
            "id": "m2",
            "snippet": "Fallback text",
            "payload": {
                "headers": [
                    {"name": "Subject", "value": "Fallback"},
                    {"name": "Date", "value": "Tue, 29 Jul 2026 12:00:00 +0000"},
                ]
            },
        },
        "personal",
    )
    assert "Fallback text" in message.content
    assert message.uri.endswith("/m2")


def test_google_session_reports_unrefreshable_credentials(tmp_path: Path) -> None:
    token = tmp_path / "token.json"
    write_token(token, "{}")
    with (
        GoogleSession(token, httpx.Client()) as session,
        pytest.raises(RuntimeError, match="missing refresh_token"),
    ):
        session.request("GET", "https://api.test/data")


def test_google_session_rejects_invalid_json_and_non_google_refresh_uri(tmp_path: Path) -> None:
    invalid = tmp_path / "invalid.json"
    write_token(invalid, "not-json")
    with pytest.raises(RuntimeError, match="not valid JSON"):
        GoogleSession(invalid, httpx.Client())

    token = tmp_path / "external.json"
    write_token(
        token,
        json.dumps(
            {
                "refresh_token": "refresh",
                "client_id": "client",
                "token_uri": "https://attacker.example/token",
            }
        ),
    )
    with (
        GoogleSession(token, httpx.Client()) as session,
        pytest.raises(RuntimeError, match="HTTPS Google OAuth"),
    ):
        session.request("GET", "https://api.test/data")


def test_connector_cli_emits_buzz_jsonl(tmp_path: Path, capsys: pytest.CaptureFixture[str]) -> None:
    logs = tmp_path / "agents" / "logs"
    logs.mkdir(parents=True)
    with sqlite3.connect(logs.parent / "retention.db") as connection:
        connection.execute(
            "CREATE TABLE persona_events (kind, pubkey, d_tag, content, created_at, raw_event)"
        )
    (logs / "agent.log").write_text("event", encoding="utf-8")

    assert main(["--project", "agents", "buzz", "--root", str(tmp_path)]) == 0

    captured = capsys.readouterr()
    assert json.loads(captured.out)["project"] == "agents"
    assert "emitted=1" in captured.err


def test_connector_cli_applies_bounded_document_cap(
    monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str]
) -> None:
    documents = [
        Document(source="buzz", source_id=str(index), title="Event", content="body")
        for index in range(3)
    ]
    monkeypatch.setattr(connector_cli, "fetch_buzz", lambda *_args: documents)

    assert connector_cli.main(["--max-documents", "2", "buzz"]) == 0

    captured = capsys.readouterr()
    assert len(captured.out.splitlines()) == 2
    assert "emitted=2" in captured.err


def test_connector_cli_preserves_drive_cap_in_either_argument_position(
    tmp_path: Path,
) -> None:
    before = connector_cli.parser().parse_args(
        ["--max-documents", "7", "google-drive", "--token", str(tmp_path / "token.json")]
    )
    after = connector_cli.parser().parse_args(
        ["google-drive", "--token", str(tmp_path / "token.json"), "--max-documents", "9"]
    )

    assert before.max_documents == 7
    assert after.max_documents == 9


def test_connector_cli_rejects_non_positive_document_cap() -> None:
    with pytest.raises(RuntimeError, match="greater than zero"):
        connector_cli.main(["--max-documents", "0", "buzz"])


def test_connector_cli_reports_version(capsys: pytest.CaptureFixture[str]) -> None:
    assert connector_cli.main(["--version"]) == 0
    output = capsys.readouterr()
    assert output.out.strip() == __version__
    assert output.err == ""


def test_connector_cli_dispatches_chat_sources(monkeypatch: pytest.MonkeyPatch) -> None:
    expected = [Document(source="test", source_id="1", title="One", content="Body")]
    monkeypatch.setattr(connector_cli, "fetch_slack", lambda *_args, **_kwargs: expected)
    monkeypatch.setattr(connector_cli, "fetch_discord", lambda *_args, **_kwargs: expected)

    slack_args = connector_cli.parser().parse_args(
        ["--project", "work", "slack", "--channel", "C1"]
    )
    discord_args = connector_cli.parser().parse_args(
        [
            "--project",
            "work",
            "discord",
            "--channel",
            "D1",
            "--token",
            "/tmp/discord-token.json",
            "--oauth-client",
            "/tmp/discord-client.json",
        ]
    )
    assert list(connector_cli._documents(slack_args)) == expected
    assert list(connector_cli._documents(discord_args)) == expected


def test_connector_cli_requires_existing_google_token(tmp_path: Path) -> None:
    args = connector_cli.parser().parse_args(
        ["google-drive", "--token", str(tmp_path / "missing.json")]
    )
    with pytest.raises(RuntimeError, match="does not exist"):
        connector_cli._documents(args)


def test_connector_cli_requires_connector_when_not_reporting_version() -> None:
    with pytest.raises(RuntimeError, match="connector command is required"):
        connector_cli.main([])


def test_connector_entrypoint_reports_expected_failures(
    monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str]
) -> None:
    def fail(_argv: list[str] | None = None) -> int:
        raise RuntimeError("expected failure")

    monkeypatch.setattr(connector_cli, "main", fail)

    assert connector_cli.entrypoint() == 1
    assert capsys.readouterr().err == "connector error: expected failure\n"


@pytest.mark.parametrize("detail", [None, {"id": "other"}])
def test_gmail_history_delta_refuses_missing_or_mismatched_details(
    monkeypatch: pytest.MonkeyPatch, detail: dict[str, Any] | None
) -> None:
    class Session:
        def request(self, *_args: Any, **_kwargs: Any) -> httpx.Response:
            return response(
                {
                    "historyId": "120",
                    "history": [
                        {"id": "110", "messagesDeleted": [{"message": {"id": "old"}}]},
                        {"id": "120", "messagesAdded": [{"message": {"id": "m1"}}]},
                    ],
                }
            )

    connection = sqlite3.connect(":memory:")
    connection.executescript("""
        CREATE TABLE messages(id TEXT PRIMARY KEY, body TEXT NOT NULL);
        CREATE TABLE sync_state(scope TEXT, history_id TEXT, unfiltered_snapshot INTEGER NOT NULL DEFAULT 0);
        INSERT INTO sync_state(scope,history_id,unfiltered_snapshot) VALUES('scope', '100',1);
        INSERT INTO messages VALUES('old', '{"id":"old"}');
    """)
    monkeypatch.setattr(google, "_fetch_gmail_message", lambda *_args, **_kwargs: detail)
    with pytest.raises(RuntimeError, match="Gmail history message detail"):
        list(google._fetch_gmail_history_delta(Session(), connection, "work", "scope", "100"))
    assert connection.execute("SELECT history_id FROM sync_state").fetchone() == ("100",)
    assert connection.execute("SELECT id,body FROM messages").fetchall() == [
        ("old", '{"id":"old"}')
    ]


def test_gmail_history_retries_from_unchanged_cursor_after_unavailable_detail(
    tmp_path: Path,
) -> None:
    token = tmp_path / "token.json"
    write_token(token, '{"token":"access"}')
    cache = tmp_path / "cache"
    phase = "initial"
    history_starts: list[str] = []

    def handler(request: httpx.Request) -> httpx.Response:
        if request.url.path.endswith("/history"):
            history_starts.append(request.url.params["startHistoryId"])
            return response(
                {
                    "historyId": "120",
                    "history": [{"id": "120", "labelsAdded": [{"message": {"id": "m1"}}]}],
                },
                request=request,
            )
        if request.url.path.endswith("/messages"):
            return response({"messages": [{"id": "m1"}]}, request=request)
        if phase == "unavailable":
            return response({}, status=404, request=request)
        body = "original" if phase == "initial" else "updated"
        return response(
            {
                "id": "m1",
                "historyId": "100",
                "payload": {
                    "mimeType": "text/plain",
                    "body": {"data": base64.urlsafe_b64encode(body.encode()).decode()},
                },
            },
            request=request,
        )

    client = httpx.Client(transport=httpx.MockTransport(handler))
    assert list(fetch_gmail(token, "work", client=client, cache_dir=cache))[0].content.endswith(
        "original"
    )
    phase = "unavailable"
    with pytest.raises(RuntimeError, match="Gmail history message detail unavailable"):
        list(fetch_gmail(token, "work", client=client, cache_dir=cache))
    with sqlite3.connect(cache / "gmail.sqlite3") as connection:
        assert connection.execute("SELECT history_id FROM sync_state").fetchone() == ("100",)
        cached = json.loads(connection.execute("SELECT body FROM messages").fetchone()[0])
        assert base64.urlsafe_b64decode(cached["payload"]["body"]["data"]) == b"original"
    phase = "recovered"
    assert list(fetch_gmail(token, "work", client=client, cache_dir=cache))[0].content.endswith(
        "updated"
    )
    assert history_starts == ["100", "100"]


@pytest.mark.parametrize("encoded", ["!!!!", "a", "ab$%", 123])
def test_gmail_rejects_malformed_encoded_bodies(encoded: object) -> None:
    message = {
        "id": "m1",
        "snippet": "short",
        "payload": {"mimeType": "text/plain", "body": {"data": encoded}},
    }
    with pytest.raises(ValueError, match="invalid Gmail body"):
        _gmail_document(message, "work")


def test_gmail_body_accepts_unpadded_base64url() -> None:
    message = {"id": "m1", "payload": {"mimeType": "text/plain", "body": {"data": "aGk"}}}
    assert _gmail_document(message, "work").content.endswith("hi")


def test_gmail_history_bad_detail_keeps_cache_and_cursor_and_retries(tmp_path: Path) -> None:
    token = tmp_path / "token.json"
    write_token(token, '{"token":"access"}')
    cache = tmp_path / "cache"
    phase = "initial"
    history_starts: list[str] = []

    def handler(request: httpx.Request) -> httpx.Response:
        if request.url.path.endswith("/history"):
            history_starts.append(request.url.params["startHistoryId"])
            return response(
                {
                    "historyId": "120",
                    "history": [{"id": "120", "messagesAdded": [{"message": {"id": "m1"}}]}],
                },
                request=request,
            )
        if request.url.path.endswith("/messages"):
            return response({"messages": [{"id": "m1"}]}, request=request)
        data = {"initial": "b2xk", "invalid": "!!!!", "fixed": "bmV3"}[phase]
        return response(
            {
                "id": "m1",
                "historyId": "100",
                "snippet": "short",
                "payload": {"mimeType": "text/plain", "body": {"data": data}},
            },
            request=request,
        )

    client = httpx.Client(transport=httpx.MockTransport(handler))
    assert list(fetch_gmail(token, "work", client=client, cache_dir=cache))[0].content.endswith(
        "old"
    )
    phase = "invalid"
    with pytest.raises(RuntimeError, match=r"Gmail .*conversion failed"):
        list(fetch_gmail(token, "work", client=client, cache_dir=cache))
    with sqlite3.connect(cache / "gmail.sqlite3") as db:
        assert db.execute("SELECT history_id FROM sync_state").fetchone() == ("100",)
        assert (
            json.loads(db.execute("SELECT body FROM messages").fetchone()[0])["payload"]["body"][
                "data"
            ]
            == "b2xk"
        )
    phase = "fixed"
    assert list(fetch_gmail(token, "work", client=client, cache_dir=cache))[0].content.endswith(
        "new"
    )
    assert history_starts == ["100", "100"]


def test_gmail_recovers_malformed_cached_body_without_deleting_it_before_refetch(
    tmp_path: Path,
) -> None:
    token = tmp_path / "token.json"
    write_token(token, '{"token":"access"}')
    cache = tmp_path / "cache"
    phase = "initial"
    detail_requests = 0

    def handler(request: httpx.Request) -> httpx.Response:
        nonlocal detail_requests
        if request.url.path.endswith("/history"):
            return response({"historyId": "120", "history": []}, request=request)
        if request.url.path.endswith("/messages"):
            return response({"messages": [{"id": "m1"}]}, request=request)
        detail_requests += 1
        if phase == "unavailable":
            return response({}, status=404, request=request)
        return response(
            {
                "id": "m1",
                "historyId": "100",
                "payload": {"mimeType": "text/plain", "body": {"data": "Zml4ZWQ="}},
            },
            request=request,
        )

    client = httpx.Client(transport=httpx.MockTransport(handler))
    list(fetch_gmail(token, "work", client=client, cache_dir=cache))
    with sqlite3.connect(cache / "gmail.sqlite3") as db:
        bad = {"id": "m1", "payload": {"mimeType": "text/plain", "body": {"data": "!!!!"}}}
        db.execute("UPDATE messages SET body=? WHERE id='m1'", (json.dumps(bad),))
    with pytest.raises(RuntimeError, match="Gmail cached message conversion failed"):
        list(fetch_gmail(token, "work", client=client, cache_dir=cache))
    with sqlite3.connect(cache / "gmail.sqlite3") as db:
        assert db.execute("SELECT history_id FROM sync_state").fetchone() == ("",)
        assert json.loads(db.execute("SELECT body FROM messages").fetchone()[0]) == bad
    phase = "unavailable"
    with pytest.raises(RuntimeError, match="Gmail message detail unavailable"):
        list(fetch_gmail(token, "work", client=client, cache_dir=cache))
    with sqlite3.connect(cache / "gmail.sqlite3") as db:
        assert json.loads(db.execute("SELECT body FROM messages").fetchone()[0]) == bad
    phase = "fixed"
    assert list(fetch_gmail(token, "work", client=client, cache_dir=cache))[0].content.endswith(
        "fixed"
    )
    assert detail_requests >= 3


def test_gmail_full_and_bounded_runs_do_not_cache_malformed_body(tmp_path: Path) -> None:
    token = tmp_path / "token.json"
    write_token(token, '{"token":"access"}')
    cache = tmp_path / "cache"
    invalid = True

    def handler(request: httpx.Request) -> httpx.Response:
        if request.url.path.endswith("/messages"):
            return response({"messages": [{"id": "m1"}]}, request=request)
        return response(
            {
                "id": "m1",
                "payload": {
                    "mimeType": "text/plain",
                    "body": {"data": "!!!!" if invalid else "Zml4ZWQ="},
                },
            },
            request=request,
        )

    client = httpx.Client(transport=httpx.MockTransport(handler))
    with pytest.raises(RuntimeError, match="Gmail message conversion failed"):
        list(fetch_gmail(token, "work", client=client, cache_dir=cache))
    assert list(fetch_gmail(token, "work", client=client, cache_dir=cache, max_documents=1)) == []
    with sqlite3.connect(cache / "gmail.sqlite3") as db:
        assert db.execute("SELECT count(*) FROM messages").fetchone() == (0,)
    invalid = False
    assert list(fetch_gmail(token, "work", client=client, cache_dir=cache))[0].content.endswith(
        "fixed"
    )


def test_gmail_invalid_cached_body_rolls_back_other_history_changes() -> None:
    class Session:
        def request(self, *_args: Any, **_kwargs: Any) -> httpx.Response:
            return response(
                {
                    "historyId": "120",
                    "history": [{"id": "120", "messagesDeleted": [{"message": {"id": "old"}}]}],
                }
            )

    db = sqlite3.connect(":memory:")
    db.executescript("""
        CREATE TABLE messages(id TEXT PRIMARY KEY,body TEXT NOT NULL);
        CREATE TABLE sync_state(scope TEXT PRIMARY KEY,history_id TEXT NOT NULL,unfiltered_snapshot INTEGER NOT NULL DEFAULT 0);
        INSERT INTO sync_state(scope,history_id,unfiltered_snapshot) VALUES('scope','100',1);
    """)
    old = {"id": "old", "snippet": "keep"}
    bad = {"id": "bad", "payload": {"body": {"data": "!!!!"}}}
    db.executemany(
        "INSERT INTO messages VALUES(?,?)", [("old", json.dumps(old)), ("bad", json.dumps(bad))]
    )
    db.commit()
    with pytest.raises(RuntimeError, match="Gmail cached message conversion failed"):
        list(google._fetch_gmail_history_delta(Session(), db, "work", "scope", "100"))
    assert db.execute("SELECT id FROM messages ORDER BY id").fetchall() == [("bad",), ("old",)]
    assert db.execute("SELECT history_id FROM sync_state").fetchone() == ("",)


def test_gmail_bad_cache_recovery_preserves_scope_across_account_switch(tmp_path: Path) -> None:
    token = tmp_path / "token.json"
    write_token(token, '{"token":"account-a"}')
    cache = tmp_path / "cache"
    account = "a"
    unavailable = False
    detail_requests: list[tuple[str, str]] = []

    def handler(request: httpx.Request) -> httpx.Response:
        if request.url.path.endswith("/history"):
            return response({"historyId": "120", "history": []}, request=request)
        if request.url.path.endswith("/messages"):
            ids = ["bad", "shared"] if account == "a" else ["shared"]
            return response({"messages": [{"id": item} for item in ids]}, request=request)
        message_id = request.url.path.rsplit("/", 1)[-1]
        detail_requests.append((account, message_id))
        if unavailable:
            return response({}, status=404, request=request)
        encoded = base64.urlsafe_b64encode(f"account-{account}".encode()).decode()
        return response(
            {
                "id": message_id,
                "historyId": "100",
                "payload": {"mimeType": "text/plain", "body": {"data": encoded}},
            },
            request=request,
        )

    client = httpx.Client(transport=httpx.MockTransport(handler))
    assert len(list(fetch_gmail(token, "work", client=client, cache_dir=cache))) == 2
    with sqlite3.connect(cache / "gmail.sqlite3") as db:
        invalid = {"id": "bad", "payload": {"body": {"data": "!!!!"}}}
        db.execute("UPDATE messages SET body=? WHERE id='bad'", (json.dumps(invalid),))
    with pytest.raises(RuntimeError, match="Gmail cached message conversion failed"):
        list(fetch_gmail(token, "work", client=client, cache_dir=cache))
    unavailable = True
    with pytest.raises(RuntimeError, match="Gmail message detail unavailable"):
        list(fetch_gmail(token, "work", client=client, cache_dir=cache))
    unavailable = False
    account = "b"
    write_token(token, '{"token":"account-b"}')
    documents = list(fetch_gmail(token, "work", client=client, cache_dir=cache))
    assert len(documents) == 1
    assert documents[0].content.endswith("account-b")
    assert ("b", "shared") in detail_requests


@pytest.mark.parametrize("first_limit", [None, 1])
@pytest.mark.parametrize("second_limit", [None, 1])
def test_gmail_cache_without_cursor_does_not_cross_accounts(
    tmp_path: Path, first_limit: int | None, second_limit: int | None
) -> None:
    token = tmp_path / "token.json"
    write_token(token, '{"token":"account-a"}')
    cache = tmp_path / "cache"
    account = "a"
    details: list[str] = []

    def handler(request: httpx.Request) -> httpx.Response:
        if request.url.path.endswith("/messages"):
            return response({"messages": [{"id": "shared"}]}, request=request)
        details.append(account)
        encoded = base64.urlsafe_b64encode(f"account-{account}".encode()).decode()
        return response({"id": "shared", "payload": {"body": {"data": encoded}}}, request=request)

    client = httpx.Client(transport=httpx.MockTransport(handler))
    first = list(
        fetch_gmail(token, "work", client=client, cache_dir=cache, max_documents=first_limit)
    )
    assert first[0].content.endswith("account-a")
    account = "b"
    write_token(token, '{"token":"account-b"}')
    second = list(
        fetch_gmail(token, "work", client=client, cache_dir=cache, max_documents=second_limit)
    )
    assert second[0].content.endswith("account-b")
    assert details == ["a", "b"]


def test_gmail_unbound_legacy_cache_is_not_reused(tmp_path: Path) -> None:
    token = tmp_path / "token.json"
    write_token(token, '{"token":"new-account"}')
    cache_dir = tmp_path / "cache"
    db = google._gmail_cache(cache_dir)
    assert db is not None
    old = {"id": "shared", "snippet": "old account"}
    db.execute("INSERT INTO messages VALUES(?,?)", ("shared", json.dumps(old)))
    db.commit()
    db.close()

    def handler(request: httpx.Request) -> httpx.Response:
        if request.url.path.endswith("/messages"):
            return response({"messages": [{"id": "shared"}]}, request=request)
        return response({"id": "shared", "snippet": "new account"}, request=request)

    client = httpx.Client(transport=httpx.MockTransport(handler))
    docs = list(fetch_gmail(token, "work", client=client, cache_dir=cache_dir, max_documents=1))
    assert docs[0].content.endswith("new account")


def test_gmail_bounded_same_scope_preserves_history_cursor(tmp_path: Path) -> None:
    token = tmp_path / "token.json"
    write_token(token, '{"token":"access"}')
    cache = tmp_path / "cache"
    history_starts: list[str] = []

    def handler(request: httpx.Request) -> httpx.Response:
        if request.url.path.endswith("/history"):
            history_starts.append(request.url.params["startHistoryId"])
            return response({"historyId": "120", "history": []}, request=request)
        if request.url.path.endswith("/messages"):
            return response({"messages": [{"id": "m1"}]}, request=request)
        return response({"id": "m1", "historyId": "100", "snippet": "kept"}, request=request)

    client = httpx.Client(transport=httpx.MockTransport(handler))
    list(fetch_gmail(token, "work", client=client, cache_dir=cache))
    list(fetch_gmail(token, "work", client=client, cache_dir=cache, max_documents=1))
    with sqlite3.connect(cache / "gmail.sqlite3") as db:
        assert db.execute("SELECT history_id FROM sync_state").fetchone() == ("100",)
    assert list(fetch_gmail(token, "work", client=client, cache_dir=cache))[0].content.endswith(
        "kept"
    )
    assert history_starts == ["100"]


def test_gmail_bounded_cache_isolated_between_projects(tmp_path: Path) -> None:
    token = tmp_path / "token.json"
    write_token(token, '{"token":"access"}')
    cache = tmp_path / "cache"
    detail_count = 0

    def handler(request: httpx.Request) -> httpx.Response:
        nonlocal detail_count
        if request.url.path.endswith("/messages"):
            return response({"messages": [{"id": "shared"}]}, request=request)
        detail_count += 1
        return response({"id": "shared", "snippet": f"fetch {detail_count}"}, request=request)

    client = httpx.Client(transport=httpx.MockTransport(handler))
    assert list(fetch_gmail(token, "a", client=client, cache_dir=cache, max_documents=1))[
        0
    ].content.endswith("fetch 1")
    assert list(fetch_gmail(token, "b", client=client, cache_dir=cache, max_documents=1))[
        0
    ].content.endswith("fetch 2")


def test_gmail_expired_history_keeps_scope_when_rebuild_has_no_cursor(tmp_path: Path) -> None:
    token = tmp_path / "token.json"
    write_token(token, '{"token":"account-a"}')
    cache = tmp_path / "cache"
    phase = "initial"

    def handler(request: httpx.Request) -> httpx.Response:
        if request.url.path.endswith("/history"):
            return response({}, status=404, request=request)
        if request.url.path.endswith("/messages"):
            return response({"messages": [{"id": "shared"}]}, request=request)
        message: dict[str, Any] = {"id": "shared", "snippet": phase}
        if phase == "initial":
            message["historyId"] = "100"
        return response(message, request=request)

    client = httpx.Client(transport=httpx.MockTransport(handler))
    list(fetch_gmail(token, "work", client=client, cache_dir=cache))
    phase = "rebuilt"
    assert list(fetch_gmail(token, "work", client=client, cache_dir=cache))[0].content.endswith(
        "rebuilt"
    )
    with sqlite3.connect(cache / "gmail.sqlite3") as db:
        assert db.execute("SELECT scope,history_id FROM sync_state").fetchone() == (
            google._gmail_scope_fingerprint(token.read_bytes(), "work"),
            "",
        )
    phase = "new account"
    write_token(token, '{"token":"account-b"}')
    assert list(fetch_gmail(token, "work", client=client, cache_dir=cache, max_documents=1))[
        0
    ].content.endswith("new account")


def test_concurrent_gmail_fetches_cannot_cross_cache_scopes(tmp_path: Path) -> None:
    from concurrent.futures import ThreadPoolExecutor

    token_a = tmp_path / "a.json"
    token_b = tmp_path / "b.json"
    write_token(token_a, '{"token":"account-a"}')
    write_token(token_b, '{"token":"account-b"}')
    cache = tmp_path / "cache"
    a_listing = threading.Event()
    release_a = threading.Event()
    b_finished = threading.Event()

    def handler_a(request: httpx.Request) -> httpx.Response:
        if request.url.path.endswith("/messages"):
            a_listing.set()
            assert release_a.wait(10), "timed out waiting to release A"
            return response({"messages": [{"id": "shared"}]}, request=request)
        return response({"id": "shared", "snippet": "account-a"}, request=request)

    def handler_b(request: httpx.Request) -> httpx.Response:
        if request.url.path.endswith("/messages"):
            return response({"messages": [{"id": "shared"}]}, request=request)
        return response({"id": "shared", "snippet": "account-b"}, request=request)

    def run_b() -> list[Document]:
        try:
            return list(
                fetch_gmail(
                    token_b,
                    "work",
                    client=httpx.Client(transport=httpx.MockTransport(handler_b)),
                    cache_dir=cache,
                    max_documents=1,
                )
            )
        finally:
            b_finished.set()

    with ThreadPoolExecutor(max_workers=2) as pool:
        a = pool.submit(
            lambda: list(
                fetch_gmail(
                    token_a,
                    "work",
                    client=httpx.Client(transport=httpx.MockTransport(handler_a)),
                    cache_dir=cache,
                    max_documents=1,
                )
            )
        )
        try:
            assert a_listing.wait(10), "A did not reach listing"
            b = pool.submit(run_b)
            b_finished.wait(0.5)
        finally:
            release_a.set()
        a_documents = a.result(timeout=10)
        b_documents = b.result(timeout=10)
    assert a_documents[0].content.endswith("account-a")
    assert b_documents[0].content.endswith("account-b")


def test_gmail_cache_lock_is_exclusive_across_processes(tmp_path: Path) -> None:
    cache_dir = tmp_path / "cache"
    lock = google._gmail_cache_lock(cache_dir)
    probe = (
        "import sqlite3, sys\n"
        "connection = sqlite3.connect(sys.argv[1], timeout=0.1)\n"
        "connection.execute('BEGIN IMMEDIATE')\n"
    )
    try:
        blocked = subprocess.run(
            [sys.executable, "-c", probe, str(cache_dir / "gmail-lock.sqlite3")],
            capture_output=True,
            text=True,
            timeout=5,
            check=False,
        )
        assert blocked.returncode != 0
        assert "locked" in blocked.stderr.lower()
    finally:
        lock.close()
    released = subprocess.run(
        [sys.executable, "-c", probe, str(cache_dir / "gmail-lock.sqlite3")],
        capture_output=True,
        text=True,
        timeout=5,
        check=False,
    )
    assert released.returncode == 0, released.stderr


def test_gmail_generator_close_releases_cache_lock(tmp_path: Path) -> None:
    token = tmp_path / "token.json"
    write_token(token, '{"token":"access"}')
    cache = tmp_path / "cache"

    def handler(request: httpx.Request) -> httpx.Response:
        if request.url.path.endswith("/messages"):
            return response({"messages": [{"id": "m1"}]}, request=request)
        return response({"id": "m1", "snippet": "value"}, request=request)

    client = httpx.Client(transport=httpx.MockTransport(handler))
    documents = fetch_gmail(token, "work", client=client, cache_dir=cache, max_documents=1)
    assert next(iter(documents)).content.endswith("value")
    documents.close()
    lock = google._gmail_cache_lock(cache)
    lock.close()


def test_gmail_cache_open_failure_releases_cache_lock(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    cache = tmp_path / "cache"

    def fail_open(_cache_dir: Path | None) -> sqlite3.Connection | None:
        raise RuntimeError("injected cache failure")

    monkeypatch.setattr(google, "_gmail_cache", fail_open)
    with pytest.raises(RuntimeError, match="injected cache failure"):
        list(fetch_gmail(tmp_path / "unused", "work", cache_dir=cache))
    lock = google._gmail_cache_lock(cache)
    lock.close()


def test_gmail_cache_scope_uses_credentials_loaded_by_session(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    token = tmp_path / "token.json"
    token_a = '{"token":"account-a"}'
    token_b = '{"token":"account-b"}'
    write_token(token, token_b)
    cache = tmp_path / "cache"
    seen_details: list[str] = []

    def handler(request: httpx.Request) -> httpx.Response:
        account = request.headers["authorization"].removeprefix("Bearer ")
        if request.url.path.endswith("/messages"):
            return response({"messages": [{"id": "shared"}]}, request=request)
        seen_details.append(account)
        return response({"id": "shared", "snippet": account}, request=request)

    client = httpx.Client(transport=httpx.MockTransport(handler))
    assert list(fetch_gmail(token, "work", client=client, cache_dir=cache, max_documents=1))[
        0
    ].content.endswith("account-b")
    write_token(token, token_a)
    original_enter = GoogleSession.__enter__

    def replace_after_session_load(session: GoogleSession) -> GoogleSession:
        write_token(token, token_b)
        return original_enter(session)

    monkeypatch.setattr(GoogleSession, "__enter__", replace_after_session_load)
    result = list(fetch_gmail(token, "work", client=client, cache_dir=cache, max_documents=1))
    assert result[0].content.endswith("account-a")
    assert seen_details == ["account-b", "account-a"]


def test_gmail_scope_keeps_cache_across_access_token_rotation(tmp_path: Path) -> None:
    token = tmp_path / "token.json"
    credentials = {"token": "one", "refresh_token": "refresh", "client_id": "client"}
    write_token(token, json.dumps(credentials))
    cache = tmp_path / "cache"
    detail_count = 0

    def handler(request: httpx.Request) -> httpx.Response:
        nonlocal detail_count
        if request.url.path.endswith("/messages"):
            return response({"messages": [{"id": "shared"}]}, request=request)
        detail_count += 1
        return response({"id": "shared", "snippet": "stable"}, request=request)

    client = httpx.Client(transport=httpx.MockTransport(handler))
    list(fetch_gmail(token, "work", client=client, cache_dir=cache, max_documents=1))
    credentials["token"] = "two"
    write_token(token, json.dumps(credentials))
    docs = list(fetch_gmail(token, "work", client=client, cache_dir=cache, max_documents=1))
    assert docs[0].content.endswith("stable")
    assert detail_count == 1


@pytest.mark.parametrize("kind", ["drive", "calendar"])
@pytest.mark.parametrize(
    "shared",
    [
        {"client_id": "shared-client"},
        {"token_uri": "https://oauth2.googleapis.com/token"},
        {"client_id": "shared-client", "token_uri": "https://oauth2.googleapis.com/token"},
    ],
)
def test_google_cache_does_not_cross_accounts_with_shared_client_identity(
    tmp_path: Path, kind: str, shared: dict[str, str]
) -> None:
    token = tmp_path / "token.json"
    write_token(token, json.dumps({"token": "account-a", **shared}))
    cache = tmp_path / "cache"

    def handler(request: httpx.Request) -> httpx.Response:
        account = request.headers["authorization"].removeprefix("Bearer ")
        if request.url.path.endswith("/calendarList"):
            return response({"items": [{"id": "primary"}]}, request=request)
        if request.url.path.endswith("/events"):
            events = (
                []
                if "syncToken" in request.url.params
                else [{"id": "shared", "summary": account, "start": {"date": "2026-01-01"}}]
            )
            return response({"items": events, "nextSyncToken": "100"}, request=request)
        if request.url.path.endswith("/files"):
            return response(
                {
                    "files": [
                        {
                            "id": "shared",
                            "name": "note",
                            "mimeType": "text/plain",
                            "modifiedTime": "2026-01-01T00:00:00Z",
                        }
                    ]
                },
                request=request,
            )
        return httpx.Response(200, text=account, request=request)

    client = httpx.Client(transport=httpx.MockTransport(handler))

    def fetch() -> str:
        if kind == "drive":
            return list(
                fetch_drive(token, "work", client=client, cache_dir=cache, max_documents=1)
            )[0].content
        return list(fetch_calendar(token, "work", client=client, cache_dir=cache))[0].title

    assert fetch() == "account-a"
    write_token(token, json.dumps({"token": "account-b", **shared}))
    assert fetch() == "account-b"


@pytest.mark.parametrize("legacy", [False, True])
def test_drive_rebind_unavailable_content_fails_until_recovered(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, legacy: bool
) -> None:
    token = tmp_path / "token.json"
    write_token(token, '{"token":"account-a"}')
    cache = tmp_path / "cache"
    failing = False

    def handler(request: httpx.Request) -> httpx.Response:
        if request.url.path.endswith("/changes/startPageToken"):
            return response({"startPageToken": "100"}, request=request)
        if request.url.path.endswith("/files"):
            return response(
                {
                    "files": [
                        {
                            "id": "shared",
                            "name": "note",
                            "mimeType": "text/plain",
                            "modifiedTime": "2026-01-01T00:00:00Z",
                        }
                    ]
                },
                request=request,
            )
        raise AssertionError(f"unexpected request: {request.url.path}")

    def content(session: GoogleSession, _item: dict[str, Any]) -> str:
        if failing:
            raise ValueError("unavailable")
        return str(session.credentials["token"])

    monkeypatch.setattr(google, "_drive_content", content)
    client = httpx.Client(transport=httpx.MockTransport(handler))
    assert (
        list(fetch_drive(token, "work", client=client, cache_dir=cache))[0].content == "account-a"
    )
    if legacy:
        with sqlite3.connect(cache / "drive.sqlite3") as db:
            db.execute("DELETE FROM sync_state")
    with sqlite3.connect(cache / "drive.sqlite3") as db:
        original_files = db.execute("SELECT * FROM files").fetchall()
        original_scope = db.execute("SELECT * FROM sync_state").fetchall()
    write_token(token, '{"token":"account-b"}')
    failing = True
    for _ in range(2):
        with pytest.raises(RuntimeError, match="Drive file content unavailable"):
            list(fetch_drive(token, "work", client=client, cache_dir=cache))
        with sqlite3.connect(cache / "drive.sqlite3") as db:
            assert db.execute("SELECT * FROM files").fetchall() == original_files
            assert db.execute("SELECT * FROM sync_state").fetchall() == original_scope
    assert list(fetch_drive(token, "work", client=client, cache_dir=cache, max_documents=1)) == []
    with sqlite3.connect(cache / "drive.sqlite3") as db:
        assert db.execute("SELECT * FROM files").fetchall() == original_files
        assert db.execute("SELECT * FROM sync_state").fetchall() == original_scope
    failing = False
    assert (
        list(fetch_drive(token, "work", client=client, cache_dir=cache))[0].content == "account-b"
    )


@pytest.mark.parametrize(
    "listing",
    [
        [],
        {"files": [None]},
        {"files": [{"id": ""}]},
        {"files": [], "nextPageToken": 42},
        {"files": [], "incompleteSearch": True},
    ],
)
def test_drive_bounded_incomplete_rebind_preserves_old_cache(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, listing: object
) -> None:
    token = tmp_path / "token.json"
    cache = tmp_path / "cache"
    write_token(token, '{"token":"account-a"}')
    changed = False

    def handler(request: httpx.Request) -> httpx.Response:
        if request.url.path.endswith("/changes/startPageToken"):
            return response({"startPageToken": "100"}, request=request)
        if request.url.path.endswith("/files"):
            if changed:
                return response(listing, request=request)
            return response(
                {
                    "files": [
                        {
                            "id": "old",
                            "name": "old",
                            "mimeType": "text/plain",
                            "modifiedTime": "2026-01-01T00:00:00Z",
                        }
                    ]
                },
                request=request,
            )
        raise AssertionError(request.url.path)

    monkeypatch.setattr(google, "_drive_content", lambda *_args: "old-body")
    client = httpx.Client(transport=httpx.MockTransport(handler))
    list(fetch_drive(token, "work", client=client, cache_dir=cache))
    with sqlite3.connect(cache / "drive.sqlite3") as db:
        old_files = db.execute("SELECT * FROM files").fetchall()
        old_scope = db.execute("SELECT * FROM sync_state").fetchall()
    write_token(token, '{"token":"account-b"}')
    changed = True
    list(fetch_drive(token, "work", client=client, cache_dir=cache, max_documents=1))
    with sqlite3.connect(cache / "drive.sqlite3") as db:
        assert db.execute("SELECT * FROM files").fetchall() == old_files
        assert db.execute("SELECT * FROM sync_state").fetchall() == old_scope


def test_drive_rebind_large_listing_failure_and_close_restore_old_cache(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    token = tmp_path / "token.json"
    cache = tmp_path / "cache"
    write_token(token, '{"token":"account-a"}')
    phase = "initial"

    def handler(request: httpx.Request) -> httpx.Response:
        if request.url.path.endswith("/changes/startPageToken"):
            return response({"startPageToken": "100"}, request=request)
        if request.url.path.endswith("/files"):
            count = 1 if phase == "initial" else 130
            return response(
                {
                    "files": [
                        {
                            "id": f"doc-{index:03}",
                            "name": "note",
                            "mimeType": "text/plain",
                            "modifiedTime": "2026-01-01T00:00:00Z",
                        }
                        for index in range(count)
                    ]
                },
                request=request,
            )
        raise AssertionError(request.url.path)

    def content(session: GoogleSession, item: dict[str, Any]) -> str:
        if phase == "failure" and item["id"] == "doc-129":
            raise ValueError("unavailable")
        return str(session.credentials["token"])

    monkeypatch.setattr(google, "_drive_content", content)
    client = httpx.Client(transport=httpx.MockTransport(handler))
    list(fetch_drive(token, "work", client=client, cache_dir=cache))
    with sqlite3.connect(cache / "drive.sqlite3") as db:
        old_files = db.execute("SELECT * FROM files").fetchall()
        old_scope = db.execute("SELECT * FROM sync_state").fetchall()
    write_token(token, '{"token":"account-b"}')
    phase = "failure"
    with pytest.raises(RuntimeError, match="Drive file content unavailable"):
        list(fetch_drive(token, "work", client=client, cache_dir=cache))
    with sqlite3.connect(cache / "drive.sqlite3") as db:
        assert db.execute("SELECT * FROM files").fetchall() == old_files
        assert db.execute("SELECT * FROM sync_state").fetchall() == old_scope
    phase = "closing"
    iterator = iter(fetch_drive(token, "work", client=client, cache_dir=cache))
    assert next(iterator).content == "account-b"
    iterator.close()
    with sqlite3.connect(cache / "drive.sqlite3") as db:
        assert db.execute("SELECT * FROM files").fetchall() == old_files
        assert db.execute("SELECT * FROM sync_state").fetchall() == old_scope
    assert len(list(fetch_drive(token, "work", client=client, cache_dir=cache))) == 130


@pytest.mark.skipif(os.name != "posix", reason="process-kill recovery tested on POSIX")
def test_drive_rebind_recovers_old_cache_after_process_kill(tmp_path: Path) -> None:
    cache_dir = tmp_path / "cache"
    db = google._drive_cache(cache_dir)
    assert db is not None
    db.execute("INSERT INTO sync_state VALUES('old-scope', 'old-cursor')")
    db.executemany(
        "INSERT INTO files(id,modified_time,body) VALUES(?,?,?)",
        [(f"old-{i:04}", "old-time", "old-body" * 512) for i in range(200)],
    )
    db.commit()
    db.close()
    script = """
import sys, threading
from pathlib import Path
from cortana.connectors import google
db = google._drive_cache(Path(sys.argv[1]))
db.execute('PRAGMA cache_size=10')
db.execute('SAVEPOINT drive_rebind')
google._drive_reset_cache(db, 'new-scope', commit=False)
db.executemany('INSERT INTO files(id,modified_time,body) VALUES(?,?,?)',
    [(f'new-{i:04}', 'new-time', 'new-body' * 512) for i in range(200)])
print('ready', flush=True)
threading.Event().wait()
"""
    child = subprocess.Popen(
        [sys.executable, "-u", "-c", script, str(cache_dir)],
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        text=True,
        env={**os.environ, "PYTHONPATH": str(Path(google.__file__).resolve().parents[2])},
    )
    try:
        assert child.stdout is not None
        assert child.stdout.readline().strip() == "ready"
        assert (cache_dir / "drive.sqlite3-journal").exists()
    finally:
        child.kill()
        child.communicate(timeout=5)
    with sqlite3.connect(cache_dir / "drive.sqlite3") as recovered:
        assert recovered.execute("SELECT * FROM sync_state").fetchall() == [
            ("old-scope", "old-cursor")
        ]
        assert recovered.execute("SELECT count(*) FROM files").fetchone() == (200,)
        assert recovered.execute(
            "SELECT count(*) FROM files WHERE body != ?", ("old-body" * 512,)
        ).fetchone() == (0,)


def test_drive_scope_uses_session_loaded_credentials(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    token = tmp_path / "token.json"
    token_a = '{"token":"account-a"}'
    token_b = '{"token":"account-b"}'
    write_token(token, token_b)
    cache = tmp_path / "cache"

    def handler(request: httpx.Request) -> httpx.Response:
        account = request.headers["authorization"].removeprefix("Bearer ")
        if request.url.path.endswith("/changes/startPageToken"):
            return response({"startPageToken": "100"}, request=request)
        if request.url.path.endswith("/changes"):
            return response({"changes": [], "newStartPageToken": "100"}, request=request)
        if request.url.path.endswith("/files"):
            return response(
                {
                    "files": [
                        {
                            "id": "shared",
                            "name": "note",
                            "mimeType": "text/plain",
                            "modifiedTime": "2026-01-01T00:00:00Z",
                        }
                    ]
                },
                request=request,
            )
        return httpx.Response(200, text=account, request=request)

    client = httpx.Client(transport=httpx.MockTransport(handler))
    assert (
        list(fetch_drive(token, "work", client=client, cache_dir=cache))[0].content == "account-b"
    )
    write_token(token, token_a)
    original_enter = GoogleSession.__enter__

    def swap_after_session(session: GoogleSession) -> GoogleSession:
        write_token(token, token_b)
        return original_enter(session)

    monkeypatch.setattr(GoogleSession, "__enter__", swap_after_session)
    assert (
        list(fetch_drive(token, "work", client=client, cache_dir=cache))[0].content == "account-a"
    )


def test_calendar_scope_uses_session_loaded_credentials(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    token = tmp_path / "token.json"
    token_a = '{"token":"account-a"}'
    token_b = '{"token":"account-b"}'
    write_token(token, token_b)
    cache = tmp_path / "cache"

    def handler(request: httpx.Request) -> httpx.Response:
        account = request.headers["authorization"].removeprefix("Bearer ")
        if request.url.path.endswith("/calendarList"):
            return response({"items": [{"id": "primary"}]}, request=request)
        events = (
            []
            if "syncToken" in request.url.params
            else [{"id": "shared", "summary": account, "start": {"date": "2026-01-01"}}]
        )
        return response({"items": events, "nextSyncToken": "100"}, request=request)

    client = httpx.Client(transport=httpx.MockTransport(handler))
    assert (
        list(fetch_calendar(token, "work", client=client, cache_dir=cache))[0].title == "account-b"
    )
    original_init = GoogleSession.__init__

    def swap_before_session(
        session: GoogleSession, token_path: Path, client: httpx.Client | None = None
    ) -> None:
        write_token(token, token_a)
        original_init(session, token_path, client)

    monkeypatch.setattr(GoogleSession, "__init__", swap_before_session)
    assert (
        list(fetch_calendar(token, "work", client=client, cache_dir=cache))[0].title == "account-a"
    )


def test_drive_bounded_cache_rechecks_account_scope(tmp_path: Path) -> None:
    token = tmp_path / "token.json"
    write_token(token, '{"token":"account-a"}')
    cache = tmp_path / "cache"

    def handler(request: httpx.Request) -> httpx.Response:
        if request.url.path.endswith("/files"):
            return response(
                {
                    "files": [
                        {
                            "id": "shared",
                            "name": "note",
                            "mimeType": "text/plain",
                            "modifiedTime": "2026-01-01T00:00:00Z",
                        }
                    ]
                },
                request=request,
            )
        return httpx.Response(
            200, text=request.headers["authorization"].removeprefix("Bearer "), request=request
        )

    client = httpx.Client(transport=httpx.MockTransport(handler))
    assert (
        list(fetch_drive(token, "work", client=client, cache_dir=cache, max_documents=1))[0].content
        == "account-a"
    )
    write_token(token, '{"token":"account-b"}')
    assert (
        list(fetch_drive(token, "work", client=client, cache_dir=cache, max_documents=1))[0].content
        == "account-b"
    )


def test_concurrent_drive_fetches_cannot_cross_cache_scopes(tmp_path: Path) -> None:
    from concurrent.futures import ThreadPoolExecutor

    token_a, token_b = tmp_path / "a.json", tmp_path / "b.json"
    write_token(token_a, '{"token":"account-a"}')
    write_token(token_b, '{"token":"account-b"}')
    cache = tmp_path / "cache"
    waiting = threading.Event()
    release = threading.Event()
    finished = threading.Event()

    def handler(request: httpx.Request) -> httpx.Response:
        account = request.headers["authorization"].removeprefix("Bearer ")
        if request.url.path.endswith("/files"):
            if account == "account-a":
                waiting.set()
                assert release.wait(10)
            return response(
                {
                    "files": [
                        {
                            "id": "shared",
                            "name": "note",
                            "mimeType": "text/plain",
                            "modifiedTime": "2026-01-01T00:00:00Z",
                        }
                    ]
                },
                request=request,
            )
        return httpx.Response(200, text=account, request=request)

    def run(token: Path) -> list[Document]:
        try:
            return list(
                fetch_drive(
                    token,
                    "work",
                    client=httpx.Client(transport=httpx.MockTransport(handler)),
                    cache_dir=cache,
                    max_documents=1,
                )
            )
        finally:
            if token == token_b:
                finished.set()

    with ThreadPoolExecutor(max_workers=2) as pool:
        a = pool.submit(run, token_a)
        try:
            assert waiting.wait(10)
            b = pool.submit(run, token_b)
            finished.wait(0.5)
        finally:
            release.set()
        a_docs = a.result(timeout=10)
        b_docs = b.result(timeout=10)
    assert a_docs[0].content == "account-a"
    assert b_docs[0].content == "account-b"


def test_concurrent_calendar_fetches_cannot_cross_cache_scopes(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    from concurrent.futures import ThreadPoolExecutor

    token_a, token_b = tmp_path / "a.json", tmp_path / "b.json"
    write_token(token_a, '{"token":"account-a"}')
    write_token(token_b, '{"token":"account-b"}')
    cache = tmp_path / "cache"
    waiting = threading.Event()
    release = threading.Event()
    finished = threading.Event()
    original = google._iter_cached_calendar_documents

    def wrapped(db: sqlite3.Connection, calendar_id: str, calendar: dict[str, Any], project: str):
        if threading.current_thread().name.startswith("calendar-a") and not db.in_transaction:
            waiting.set()
            assert release.wait(10)
        yield from original(db, calendar_id, calendar, project)

    monkeypatch.setattr(google, "_iter_cached_calendar_documents", wrapped)

    def handler(request: httpx.Request) -> httpx.Response:
        account = request.headers["authorization"].removeprefix("Bearer ")
        if request.url.path.endswith("/calendarList"):
            return response({"items": [{"id": "primary"}]}, request=request)
        return response(
            {
                "items": [{"id": "shared", "summary": account, "start": {"date": "2026-01-01"}}],
                "nextSyncToken": "100",
            },
            request=request,
        )

    def run(token: Path) -> list[Document]:
        try:
            return list(
                fetch_calendar(
                    token,
                    "work",
                    client=httpx.Client(transport=httpx.MockTransport(handler)),
                    cache_dir=cache,
                )
            )
        finally:
            if token == token_b:
                finished.set()

    with (
        ThreadPoolExecutor(max_workers=1, thread_name_prefix="calendar-a") as pool_a,
        ThreadPoolExecutor(max_workers=1) as pool_b,
    ):
        a = pool_a.submit(run, token_a)
        try:
            assert waiting.wait(10)
            b = pool_b.submit(run, token_b)
            finished.wait(0.5)
        finally:
            release.set()
        a_docs = a.result(timeout=10)
        b_docs = b.result(timeout=10)
    assert a_docs[0].title == "account-a"
    assert b_docs[0].title == "account-b"


def test_calendar_without_cursor_rebinds_cache_for_new_account(tmp_path: Path) -> None:
    token = tmp_path / "token.json"
    write_token(token, '{"token":"account-a"}')
    cache = tmp_path / "cache"

    def handler(request: httpx.Request) -> httpx.Response:
        if request.url.path.endswith("/calendarList"):
            return response({"items": [{"id": "primary"}]}, request=request)
        account = request.headers["authorization"].removeprefix("Bearer ")
        events = (
            [{"id": "old", "summary": account, "start": {"date": "2026-01-01"}}]
            if account == "account-a"
            else []
        )
        return response({"items": events}, request=request)

    client = httpx.Client(transport=httpx.MockTransport(handler))
    assert (
        list(fetch_calendar(token, "work", client=client, cache_dir=cache))[0].title == "account-a"
    )
    write_token(token, '{"token":"account-b"}')
    assert list(fetch_calendar(token, "work", client=client, cache_dir=cache)) == []


@pytest.mark.parametrize("kind", ["drive", "calendar"])
def test_google_connector_cache_lock_excludes_other_processes(tmp_path: Path, kind: str) -> None:
    cache = tmp_path / "cache"
    lock = google._google_cache_lock(cache, kind)
    probe = (
        "import sqlite3,sys; sqlite3.connect(sys.argv[1], timeout=0.1).execute('BEGIN IMMEDIATE')"
    )
    try:
        blocked = subprocess.run(
            [sys.executable, "-c", probe, str(cache / f"{kind}-lock.sqlite3")],
            capture_output=True,
            text=True,
            timeout=5,
            check=False,
        )
        assert blocked.returncode != 0
        assert "locked" in blocked.stderr.lower()
    finally:
        lock.close()
    released = subprocess.run(
        [sys.executable, "-c", probe, str(cache / f"{kind}-lock.sqlite3")],
        capture_output=True,
        text=True,
        timeout=5,
        check=False,
    )
    assert released.returncode == 0, released.stderr


def test_drive_unbound_legacy_cache_is_not_reused(tmp_path: Path) -> None:
    token = tmp_path / "token.json"
    write_token(token, '{"token":"new-account"}')
    cache = tmp_path / "cache"
    db = google._drive_cache(cache)
    assert db is not None
    db.execute(
        "INSERT INTO files(id,modified_time,body) VALUES(?,?,?)",
        ("shared", "2026-01-01T00:00:00Z", "old account"),
    )
    db.commit()
    db.close()

    def handler(request: httpx.Request) -> httpx.Response:
        if request.url.path.endswith("/files"):
            return response(
                {
                    "files": [
                        {
                            "id": "shared",
                            "name": "note",
                            "mimeType": "text/plain",
                            "modifiedTime": "2026-01-01T00:00:00Z",
                        }
                    ]
                },
                request=request,
            )
        return httpx.Response(200, text="new account", request=request)

    client = httpx.Client(transport=httpx.MockTransport(handler))
    assert (
        list(fetch_drive(token, "work", client=client, cache_dir=cache, max_documents=1))[0].content
        == "new account"
    )


def test_calendar_unbound_legacy_cache_is_not_reused(tmp_path: Path) -> None:
    token = tmp_path / "token.json"
    write_token(token, '{"token":"new-account"}')
    cache = tmp_path / "cache"
    db = google._calendar_cache(cache)
    assert db is not None
    old = {"id": "old", "summary": "old account", "start": {"date": "2026-01-01"}}
    db.execute("INSERT INTO events VALUES(?,?,?)", ("primary", "old", json.dumps(old)))
    db.commit()
    db.close()

    def handler(request: httpx.Request) -> httpx.Response:
        if request.url.path.endswith("/calendarList"):
            return response({"items": [{"id": "primary"}]}, request=request)
        return response({"items": []}, request=request)

    client = httpx.Client(transport=httpx.MockTransport(handler))
    assert list(fetch_calendar(token, "work", client=client, cache_dir=cache)) == []


@pytest.mark.parametrize("kind", ["drive", "calendar"])
def test_google_cache_lock_released_after_generator_close(tmp_path: Path, kind: str) -> None:
    token = tmp_path / "token.json"
    write_token(token, '{"token":"access"}')
    cache = tmp_path / "cache"

    def handler(request: httpx.Request) -> httpx.Response:
        if request.url.path.endswith("/calendarList"):
            return response({"items": [{"id": "primary"}]}, request=request)
        if request.url.path.endswith("/events"):
            return response(
                {
                    "items": [{"id": "event", "summary": "event", "start": {"date": "2026-01-01"}}],
                    "nextSyncToken": "100",
                },
                request=request,
            )
        if request.url.path.endswith("/files"):
            return response(
                {
                    "files": [
                        {
                            "id": "file",
                            "name": "note",
                            "mimeType": "text/plain",
                            "modifiedTime": "2026-01-01T00:00:00Z",
                        }
                    ]
                },
                request=request,
            )
        return httpx.Response(200, text="content", request=request)

    client = httpx.Client(transport=httpx.MockTransport(handler))
    documents = (
        fetch_drive(token, "work", client=client, cache_dir=cache, max_documents=1)
        if kind == "drive"
        else fetch_calendar(token, "work", client=client, cache_dir=cache)
    )
    next(iter(documents))
    documents.close()
    lock = google._google_cache_lock(cache, kind)
    lock.close()


@pytest.mark.parametrize(
    "shared",
    [
        {"client_id": "shared-client"},
        {"token_uri": "https://oauth2.googleapis.com/token"},
        {"client_id": "shared-client", "token_uri": "https://oauth2.googleapis.com/token"},
    ],
)
def test_gmail_cache_does_not_cross_accounts_with_shared_client_id(
    tmp_path: Path, shared: dict[str, str]
) -> None:
    token = tmp_path / "token.json"
    account_a = {"token": "account-a", **shared}
    account_b = {"token": "account-b", **shared}
    write_token(token, json.dumps(account_a))
    cache = tmp_path / "cache"

    def handler(request: httpx.Request) -> httpx.Response:
        if request.url.path.endswith("/messages"):
            return response({"messages": [{"id": "shared"}]}, request=request)
        return response(
            {"id": "shared", "snippet": request.headers["authorization"].removeprefix("Bearer ")},
            request=request,
        )

    client = httpx.Client(transport=httpx.MockTransport(handler))
    assert list(fetch_gmail(token, "work", client=client, cache_dir=cache, max_documents=1))[
        0
    ].content.endswith("account-a")
    write_token(token, json.dumps(account_b))
    assert list(fetch_gmail(token, "work", client=client, cache_dir=cache, max_documents=1))[
        0
    ].content.endswith("account-b")


@pytest.mark.parametrize("kind", ["drive", "calendar"])
def test_google_cache_keeps_stable_account_across_access_token_rotation(
    tmp_path: Path, kind: str
) -> None:
    token = tmp_path / "token.json"
    creds = {"token": "access-one", "refresh_token": "stable-refresh", "client_id": "client"}
    write_token(token, json.dumps(creds))
    cache = tmp_path / "cache"
    content_calls = 0
    delta_calls = 0

    def handler(request: httpx.Request) -> httpx.Response:
        nonlocal content_calls, delta_calls
        if request.url.path.endswith("/calendarList"):
            return response({"items": [{"id": "primary"}]}, request=request)
        if request.url.path.endswith("/events"):
            if "syncToken" in request.url.params:
                delta_calls += 1
                return response({"items": [], "nextSyncToken": "100"}, request=request)
            return response(
                {
                    "items": [{"id": "event", "summary": "kept", "start": {"date": "2026-01-01"}}],
                    "nextSyncToken": "100",
                },
                request=request,
            )
        if request.url.path.endswith("/files"):
            return response(
                {
                    "files": [
                        {
                            "id": "shared",
                            "name": "note",
                            "mimeType": "text/plain",
                            "modifiedTime": "2026-01-01T00:00:00Z",
                        }
                    ]
                },
                request=request,
            )
        content_calls += 1
        return httpx.Response(200, text="kept", request=request)

    client = httpx.Client(transport=httpx.MockTransport(handler))

    def fetch() -> str:
        if kind == "drive":
            return list(
                fetch_drive(token, "work", client=client, cache_dir=cache, max_documents=1)
            )[0].content
        return list(fetch_calendar(token, "work", client=client, cache_dir=cache))[0].title

    assert fetch() == "kept"
    creds["token"] = "access-two"
    write_token(token, json.dumps(creds))
    assert fetch() == "kept"
    assert content_calls == (1 if kind == "drive" else 0)
    assert delta_calls == (1 if kind == "calendar" else 0)


@pytest.mark.parametrize("filter_kind", ["query", "labels"])
def test_gmail_filtered_full_sync_does_not_authorize_unfiltered_history(
    tmp_path: Path, filter_kind: str
) -> None:
    token = tmp_path / "token.json"
    write_token(token, '{"token":"access"}')
    cache = tmp_path / "cache"
    filtered = True
    history_calls = 0
    listing_calls = 0

    def handler(request: httpx.Request) -> httpx.Response:
        nonlocal history_calls, listing_calls
        if request.url.path.endswith("/history"):
            history_calls += 1
            return response({"historyId": "200", "history": []}, request=request)
        if request.url.path.endswith("/messages"):
            listing_calls += 1
            ids = ["one"] if filtered else ["one", "two"]
            return response({"messages": [{"id": item} for item in ids]}, request=request)
        message_id = request.url.path.rsplit("/", 1)[-1]
        return response(
            {"id": message_id, "historyId": "100", "snippet": message_id}, request=request
        )

    client = httpx.Client(transport=httpx.MockTransport(handler))
    args: dict[str, Any] = {"query": "budget"} if filter_kind == "query" else {"labels": ["INBOX"]}
    first = list(fetch_gmail(token, "work", client=client, cache_dir=cache, **args))
    assert [doc.source_id for doc in first] == ["one"]
    filtered = False
    second = list(fetch_gmail(token, "work", client=client, cache_dir=cache))
    assert [doc.source_id for doc in second] == ["one", "two"]
    assert history_calls == 0
    assert listing_calls == 2


def test_gmail_legacy_history_cursor_is_rebuilt_before_unfiltered_sync(tmp_path: Path) -> None:
    token = tmp_path / "token.json"
    write_token(token, '{"token":"access"}')
    cache = tmp_path / "cache"
    cache.mkdir()
    scope = google._gmail_scope_fingerprint(token.read_bytes(), "work")
    with sqlite3.connect(cache / "gmail.sqlite3") as db:
        db.executescript("""
            CREATE TABLE messages(id TEXT PRIMARY KEY,body TEXT NOT NULL);
            CREATE TABLE sync_state(scope TEXT PRIMARY KEY,history_id TEXT NOT NULL);
        """)
        db.execute("INSERT INTO sync_state VALUES(?,?)", (scope, "100"))
        db.execute(
            "INSERT INTO messages VALUES(?,?)",
            ("one", json.dumps({"id": "one", "historyId": "100", "snippet": "one"})),
        )
    history_calls = 0
    listing_calls = 0

    def handler(request: httpx.Request) -> httpx.Response:
        nonlocal history_calls, listing_calls
        if request.url.path.endswith("/history"):
            history_calls += 1
            return response({"historyId": "200", "history": []}, request=request)
        if request.url.path.endswith("/messages"):
            listing_calls += 1
            return response({"messages": [{"id": "one"}, {"id": "two"}]}, request=request)
        item = request.url.path.rsplit("/", 1)[-1]
        return response({"id": item, "historyId": "100", "snippet": item}, request=request)

    client = httpx.Client(transport=httpx.MockTransport(handler))
    assert [
        doc.source_id for doc in fetch_gmail(token, "work", client=client, cache_dir=cache)
    ] == ["one", "two"]
    assert history_calls == 0 and listing_calls == 1
    with sqlite3.connect(cache / "gmail.sqlite3") as db:
        assert db.execute("SELECT history_id,unfiltered_snapshot FROM sync_state").fetchone() == (
            "100",
            1,
        )


def test_gmail_failed_filtered_listing_invalidates_prior_full_cursor(tmp_path: Path) -> None:
    token = tmp_path / "token.json"
    write_token(token, '{"token":"access"}')
    cache = tmp_path / "cache"
    fail = False

    def handler(request: httpx.Request) -> httpx.Response:
        if request.url.path.endswith("/messages"):
            if fail:
                return response({"messages": "malformed"}, request=request)
            return response({"messages": [{"id": "one"}]}, request=request)
        return response({"id": "one", "historyId": "100", "snippet": "one"}, request=request)

    client = httpx.Client(transport=httpx.MockTransport(handler))
    list(fetch_gmail(token, "work", client=client, cache_dir=cache))
    with sqlite3.connect(cache / "gmail.sqlite3") as db:
        assert db.execute("SELECT history_id,unfiltered_snapshot FROM sync_state").fetchone() == (
            "100",
            1,
        )
    fail = True
    with pytest.raises(RuntimeError, match="Gmail message list is not a list"):
        list(fetch_gmail(token, "work", query="budget", client=client, cache_dir=cache))
    with sqlite3.connect(cache / "gmail.sqlite3") as db:
        assert db.execute("SELECT history_id,unfiltered_snapshot FROM sync_state").fetchone() == (
            "",
            0,
        )
        assert db.execute("SELECT id FROM messages").fetchall() == [("one",)]


def test_gmail_bounded_filtered_run_preserves_unfiltered_cursor(tmp_path: Path) -> None:
    token = tmp_path / "token.json"
    write_token(token, '{"token":"access"}')
    cache = tmp_path / "cache"
    history_calls: list[str] = []

    def handler(request: httpx.Request) -> httpx.Response:
        if request.url.path.endswith("/history"):
            history_calls.append(request.url.params["startHistoryId"])
            return response({"historyId": "120", "history": []}, request=request)
        if request.url.path.endswith("/messages"):
            return response({"messages": [{"id": "one"}]}, request=request)
        return response({"id": "one", "historyId": "100", "snippet": "one"}, request=request)

    client = httpx.Client(transport=httpx.MockTransport(handler))
    list(fetch_gmail(token, "work", client=client, cache_dir=cache))
    list(
        fetch_gmail(token, "work", query="budget", client=client, cache_dir=cache, max_documents=1)
    )
    with sqlite3.connect(cache / "gmail.sqlite3") as db:
        assert db.execute("SELECT history_id,unfiltered_snapshot FROM sync_state").fetchone() == (
            "100",
            1,
        )
    assert [
        doc.source_id for doc in fetch_gmail(token, "work", client=client, cache_dir=cache)
    ] == ["one"]
    assert history_calls == ["100"]


@pytest.mark.parametrize(
    "malformed",
    [
        {"fileId": "two"},
        {"fileId": "two", "removed": False, "file": None},
        {"fileId": "two", "removed": "false"},
        {"fileId": "two", "removed": None},
        {
            "fileId": "two",
            "file": {
                "id": "two",
                "trashed": "false",
                "mimeType": "text/plain",
                "modifiedTime": "2026-01-01T00:00:00Z",
            },
        },
        {
            "fileId": "two",
            "file": {
                "id": "two",
                "trashed": None,
                "mimeType": "text/plain",
                "modifiedTime": "2026-01-01T00:00:00Z",
            },
        },
    ],
)
def test_drive_malformed_change_cannot_delete_cached_snapshot(
    tmp_path: Path, malformed: dict[str, Any]
) -> None:
    token = tmp_path / "token.json"
    write_token(token, '{"token":"access"}')
    cache = tmp_path / "cache"
    phase = "initial"

    def handler(request: httpx.Request) -> httpx.Response:
        if request.url.path.endswith("/changes/startPageToken"):
            return response({"startPageToken": "100"}, request=request)
        if request.url.path.endswith("/changes"):
            assert request.url.params["pageToken"] == "100"
            changes = [{"fileId": "one", "removed": True}, malformed] if phase == "delta" else []
            return response({"changes": changes, "newStartPageToken": "200"}, request=request)
        if request.url.path.endswith("/files"):
            return response(
                {
                    "files": [
                        {
                            "id": item,
                            "name": item,
                            "mimeType": "text/plain",
                            "modifiedTime": "2026-01-01T00:00:00Z",
                        }
                        for item in ("one", "two")
                    ]
                },
                request=request,
            )
        return httpx.Response(200, text="body", request=request)

    client = httpx.Client(transport=httpx.MockTransport(handler))
    assert [
        doc.source_id for doc in fetch_drive(token, "work", client=client, cache_dir=cache)
    ] == ["one", "two"]
    phase = "delta"
    with pytest.raises(RuntimeError, match="Drive change"):
        list(fetch_drive(token, "work", client=client, cache_dir=cache))
    with sqlite3.connect(cache / "drive.sqlite3") as db:
        assert db.execute("SELECT id FROM files ORDER BY id").fetchall() == [("one",), ("two",)]
        assert db.execute("SELECT page_token FROM sync_state").fetchone() == ("100",)
    phase = "recovered"
    assert [
        doc.source_id for doc in fetch_drive(token, "work", client=client, cache_dir=cache)
    ] == ["one", "two"]


def test_drive_valid_removed_and_trashed_changes_still_reconcile(tmp_path: Path) -> None:
    token = tmp_path / "token.json"
    write_token(token, '{"token":"access"}')
    cache = tmp_path / "cache"
    phase = "initial"

    def handler(request: httpx.Request) -> httpx.Response:
        if request.url.path.endswith("/changes/startPageToken"):
            return response({"startPageToken": "100"}, request=request)
        if request.url.path.endswith("/changes"):
            assert phase == "delta"
            return response(
                {
                    "changes": [
                        {"fileId": "one", "removed": True},
                        {"fileId": "two", "file": {"id": "two", "trashed": True}},
                        {
                            "fileId": "three",
                            "removed": False,
                            "file": {
                                "id": "three",
                                "name": "updated",
                                "trashed": False,
                                "mimeType": "text/plain",
                                "modifiedTime": "2026-01-02T00:00:00Z",
                            },
                        },
                    ],
                    "newStartPageToken": "200",
                },
                request=request,
            )
        if request.url.path.endswith("/files"):
            return response(
                {
                    "files": [
                        {
                            "id": item,
                            "name": item,
                            "mimeType": "text/plain",
                            "modifiedTime": "2026-01-01T00:00:00Z",
                        }
                        for item in ("one", "two", "three")
                    ]
                },
                request=request,
            )
        return httpx.Response(200, text="body", request=request)

    client = httpx.Client(transport=httpx.MockTransport(handler))
    assert len(list(fetch_drive(token, "work", client=client, cache_dir=cache))) == 3
    phase = "delta"
    documents = list(fetch_drive(token, "work", client=client, cache_dir=cache))
    assert [(doc.source_id, doc.title) for doc in documents] == [("three", "updated")]
    with sqlite3.connect(cache / "drive.sqlite3") as db:
        assert db.execute("SELECT id FROM files").fetchall() == [("three",)]
        assert db.execute("SELECT page_token FROM sync_state").fetchone() == ("200",)
