from __future__ import annotations

import base64
import datetime as dt
import json
import sqlite3
import subprocess
import sys
import threading
from pathlib import Path
from typing import Any

import httpx
import pytest
from conftest import assert_private_path, response, write_token

from cortana.connectors import google
from cortana.connectors.google import (
    GoogleSession,
    _gmail_document,
    fetch_gmail,
)
from cortana.connectors.model import Document


def test_google_gmail_detail_concurrency_is_four() -> None:
    assert google.GMAIL_DETAIL_CONCURRENCY == 4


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
    tmp_path: Path, capsys: pytest.CaptureFixture[str], monkeypatch: pytest.MonkeyPatch
) -> None:
    # Detail retries back off between attempts; the backoff itself is not under test.
    monkeypatch.setattr(google.time, "sleep", lambda _seconds: None)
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
                "payload": {"mimeType": "text/plain", "body": {"data": "not base64!"}},
            },
            request=request,
        )

    client = httpx.Client(transport=httpx.MockTransport(handler))
    with pytest.raises(RuntimeError, match="Gmail message conversion failed: id=m1"):
        list(fetch_gmail(token, "work", client=client))


@pytest.mark.parametrize("internal_date", ["1700000000000", None])
def test_google_gmail_malformed_date_header_does_not_fail_full_sync(
    tmp_path: Path, capsys: pytest.CaptureFixture[str], internal_date: str | None
) -> None:
    token = tmp_path / "token.json"
    write_token(token, '{"token":"access"}')
    message: dict[str, Any] = {
        "id": "m1",
        "payload": {
            "headers": [{"name": "Date", "value": "not-a-date"}],
            "mimeType": "text/plain",
            "body": {"data": base64.urlsafe_b64encode(b"body").decode()},
        },
    }
    if internal_date is not None:
        message["internalDate"] = internal_date

    def handler(request: httpx.Request) -> httpx.Response:
        if request.url.path.endswith("/messages"):
            return response({"messages": [{"id": "m1"}]}, request=request)
        return response(message, request=request)

    client = httpx.Client(transport=httpx.MockTransport(handler))
    [document] = list(fetch_gmail(token, "work", client=client))

    # internalDate is authoritative and the sender-controlled header is never
    # parsed when it is present; without it, a malformed header degrades to a
    # warning instead of refusing the whole snapshot.
    warning = "Gmail message timestamp skipped: id=m1 reason=invalid Date header"
    if internal_date is not None:
        assert document.updated_at == dt.datetime.fromtimestamp(1_700_000_000, dt.UTC)
        assert warning not in capsys.readouterr().err
    else:
        assert warning in capsys.readouterr().err


def test_google_gmail_reuses_private_message_cache(tmp_path: Path) -> None:
    token = tmp_path / "token.json"
    write_token(token, '{"token":"access"}')
    cache = tmp_path / "cache"
    detail_requests = 0

    def handler(request: httpx.Request) -> httpx.Response:
        nonlocal detail_requests
        if request.url.path.endswith("/profile"):
            return response({}, request=request)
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
    assert_private_path((cache / "gmail.sqlite3"), 0o600)
    assert_private_path(cache, 0o700)


def test_google_gmail_converts_each_cached_message_once(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    token = tmp_path / "token.json"
    write_token(token, '{"token":"access"}')
    cache = tmp_path / "cache"

    def handler(request: httpx.Request) -> httpx.Response:
        if request.url.path.endswith("/messages"):
            return response({"messages": [{"id": "m1"}, {"id": "m2"}]}, request=request)
        message_id = request.url.path.rsplit("/", 1)[1]
        return response(
            {
                "id": message_id,
                "threadId": "t1",
                "historyId": "7",
                "internalDate": "1700000000000",
                "payload": {
                    "headers": [{"name": "Subject", "value": f"Cached {message_id}"}],
                    "mimeType": "text/plain",
                    "body": {"data": base64.urlsafe_b64encode(b"Body").decode()},
                },
            },
            request=request,
        )

    conversions: list[str] = []
    convert = google._gmail_document

    def counting(message: dict[str, Any], project: str) -> Document:
        conversions.append(str(message.get("id")))
        return convert(message, project)

    client = httpx.Client(transport=httpx.MockTransport(handler))
    # A filtered source re-lists every run, so cached messages take the
    # listing path rather than the history delta.
    first = list(fetch_gmail(token, "work", "in:inbox", client=client, cache_dir=cache))
    monkeypatch.setattr(google, "_gmail_document", counting)
    second = list(fetch_gmail(token, "work", "in:inbox", client=client, cache_dir=cache))

    assert first == second
    assert conversions == ["m1", "m2"]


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
        if path.endswith("/profile"):
            return response({"historyId": "105"}, request=request)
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
    assert history_requests == ["105"], "the cursor must start where the listing started"
    connection = sqlite3.connect(cache / "gmail.sqlite3")
    try:
        cursor = connection.execute("SELECT history_id FROM sync_state").fetchone()
        cached_ids = connection.execute("SELECT id FROM messages ORDER BY id").fetchall()
    finally:
        connection.close()
    assert cursor == ("120",)
    assert cached_ids == [("m2",), ("m3",)]


def test_gmail_history_treats_trash_and_spam_as_deletions(tmp_path: Path) -> None:
    token = tmp_path / "token.json"
    write_token(token, '{"token":"access","email":"owner@example.test"}')
    cache = tmp_path / "cache"
    phase = "full"
    labels = {"m1": ["INBOX"], "m2": ["INBOX"], "m3": ["INBOX"], "m4": ["SPAM"]}

    def message(message_id: str, history_id: str) -> dict[str, Any]:
        return {
            "id": message_id,
            "historyId": history_id,
            "labelIds": labels[message_id],
            "payload": {
                "headers": [{"name": "Subject", "value": message_id}],
                "mimeType": "text/plain",
                "body": {"data": base64.urlsafe_b64encode(message_id.encode()).decode()},
            },
        }

    def handler(request: httpx.Request) -> httpx.Response:
        path = request.url.path
        if path.endswith("/profile"):
            return response({"historyId": "105"}, request=request)
        if path.endswith("/messages"):
            assert phase == "full"
            return response(
                {"messages": [{"id": "m1"}, {"id": "m2"}, {"id": "m3"}]}, request=request
            )
        if path.endswith("/history"):
            return response(
                {
                    "historyId": "130",
                    "history": [
                        # m1 moved to trash; m4 arrived straight into spam;
                        # m2 was trashed and restored, so it stays indexed.
                        {"id": "110", "labelsAdded": [{"message": {"id": "m1"}}]},
                        {"id": "115", "messagesAdded": [{"message": {"id": "m4"}}]},
                        {"id": "120", "labelsAdded": [{"message": {"id": "m2"}}]},
                        {"id": "125", "labelsRemoved": [{"message": {"id": "m2"}}]},
                    ],
                },
                request=request,
            )
        message_id = path.rsplit("/", 1)[-1]
        return response(message(message_id, "100" if phase == "full" else "130"), request=request)

    client = httpx.Client(transport=httpx.MockTransport(handler))
    first = list(fetch_gmail(token, "work", client=client, cache_dir=cache))
    phase = "delta"
    labels["m1"] = ["TRASH"]
    second = list(fetch_gmail(token, "work", client=client, cache_dir=cache))

    assert [document.source_id for document in first] == ["m1", "m2", "m3"]
    # The delta must match what a full listing (which omits trash and spam)
    # would return.
    assert [document.source_id for document in second] == ["m2", "m3"]
    connection = sqlite3.connect(cache / "gmail.sqlite3")
    try:
        cached_ids = connection.execute("SELECT id FROM messages ORDER BY id").fetchall()
    finally:
        connection.close()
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
        if request.url.path.endswith("/profile"):
            return response({}, request=request)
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
        # Outlast the session's short retries: this is the sustained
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
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    # Detail retries back off between attempts; the backoff itself is not under test.
    monkeypatch.setattr(google.time, "sleep", lambda _seconds: None)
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


def test_gmail_bad_cache_recovery_preserves_scope_across_account_switch(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    # Detail retries back off between attempts; the backoff itself is not under test.
    monkeypatch.setattr(google.time, "sleep", lambda _seconds: None)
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
        if request.url.path.endswith("/profile"):
            return response({}, request=request)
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


@pytest.mark.parametrize("max_documents", [None, 3])
def test_google_gmail_skips_a_message_repeated_by_a_shifted_page(
    tmp_path: Path, max_documents: int | None
) -> None:
    token = tmp_path / "token.json"
    write_token(token, '{"token":"access"}')
    details: list[str] = []

    def handler(request: httpx.Request) -> httpx.Response:
        if request.url.path.endswith("/profile"):
            return response({}, request=request)
        if request.url.path.endswith("/messages"):
            if request.url.params.get("pageToken") == "page-2":
                # New mail pushed m2 onto the next page as well.
                return response({"messages": [{"id": "m2"}, {"id": "m3"}]}, request=request)
            return response(
                {"messages": [{"id": "m1"}, {"id": "m2"}], "nextPageToken": "page-2"},
                request=request,
            )
        message_id = request.url.path.rsplit("/", 1)[-1]
        details.append(message_id)
        return response(
            {
                "id": message_id,
                "historyId": "10",
                "payload": {
                    "headers": [{"name": "Subject", "value": message_id}],
                    "mimeType": "text/plain",
                    "body": {"data": base64.urlsafe_b64encode(message_id.encode()).decode()},
                },
            },
            request=request,
        )

    with httpx.Client(transport=httpx.MockTransport(handler)) as client:
        documents = list(
            fetch_gmail(
                token,
                "work",
                client=client,
                cache_dir=tmp_path / "cache",
                max_documents=max_documents,
            )
        )

    assert [document.source_id for document in documents] == ["m1", "m2", "m3"]
    assert sorted(details) == ["m1", "m2", "m3"]


def _gmail_message(message_id: str, history_id: str) -> dict[str, Any]:
    return {
        "id": message_id,
        "historyId": history_id,
        "payload": {
            "headers": [{"name": "Subject", "value": message_id}],
            "mimeType": "text/plain",
            "body": {"data": base64.urlsafe_b64encode(message_id.encode()).decode()},
        },
    }


def test_gmail_cursor_starts_at_the_mailbox_history_id_not_the_oldest_message(
    tmp_path: Path,
) -> None:
    # Gmail keeps history for about a week. The oldest message's own history id
    # is far older, so a cursor taken from it always expired and every other
    # run downloaded the whole mailbox again.
    token = tmp_path / "token.json"
    write_token(token, '{"token":"access"}')
    cache = tmp_path / "cache"
    oldest_retained = 900
    messages = {"old": "5", "new": "990"}
    listings = 0

    def handler(request: httpx.Request) -> httpx.Response:
        nonlocal listings
        path = request.url.path
        if path.endswith("/profile"):
            return response({"emailAddress": "a@example.test", "historyId": "1000"})
        if path.endswith("/history"):
            if int(request.url.params["startHistoryId"]) < oldest_retained:
                return response({"error": {"code": 404}}, status=404, request=request)
            return response({"historyId": "1010"}, request=request)
        if path.endswith("/messages"):
            listings += 1
            return response({"messages": [{"id": item} for item in messages]}, request=request)
        message_id = path.rsplit("/", 1)[-1]
        return response(_gmail_message(message_id, messages[message_id]), request=request)

    client = httpx.Client(transport=httpx.MockTransport(handler))
    for _ in range(3):
        documents = list(fetch_gmail(token, "work", client=client, cache_dir=cache))
        assert sorted(document.source_id for document in documents) == ["new", "old"]
    assert listings == 1


def test_gmail_resumed_listing_keeps_the_history_id_of_the_first_attempt(tmp_path: Path) -> None:
    token = tmp_path / "token.json"
    write_token(token, '{"token":"access"}')
    cache = tmp_path / "cache"
    mailbox = "1000"
    fail = True
    starts: list[str] = []

    def handler(request: httpx.Request) -> httpx.Response:
        path = request.url.path
        if path.endswith("/profile"):
            return response({"historyId": mailbox}, request=request)
        if path.endswith("/history"):
            starts.append(request.url.params["startHistoryId"])
            return response({"historyId": "2010"}, request=request)
        if path.endswith("/messages"):
            if request.url.params.get("pageToken") is None:
                return response(
                    {"messages": [{"id": "m1"}], "nextPageToken": "two"}, request=request
                )
            if fail:
                return response({"error": {"code": 400}}, status=400, request=request)
            return response({"messages": [{"id": "m2"}]}, request=request)
        return response(_gmail_message(path.rsplit("/", 1)[-1], "7"), request=request)

    client = httpx.Client(transport=httpx.MockTransport(handler))
    with pytest.raises(httpx.HTTPStatusError):
        list(fetch_gmail(token, "work", client=client, cache_dir=cache))
    mailbox, fail = "2000", False
    list(fetch_gmail(token, "work", client=client, cache_dir=cache))
    list(fetch_gmail(token, "work", client=client, cache_dir=cache))
    assert starts == ["1000"]


def test_gmail_full_listing_reads_messages_cached_by_a_trial_run_again(tmp_path: Path) -> None:
    # The cursor of the full listing is the mailbox's id at that moment, so a
    # change between the trial and the listing is never reported again.
    token = tmp_path / "token.json"
    write_token(token, '{"token":"access"}')
    cache = tmp_path / "cache"
    mailbox, labels = "1000", ["INBOX", "UNREAD"]

    def handler(request: httpx.Request) -> httpx.Response:
        path = request.url.path
        if path.endswith("/profile"):
            return response({"historyId": mailbox}, request=request)
        if path.endswith("/history"):
            assert int(request.url.params["startHistoryId"]) >= 1100
            return response({"historyId": "1200"}, request=request)
        if path.endswith("/messages"):
            return response({"messages": [{"id": "m1"}]}, request=request)
        return response({**_gmail_message("m1", mailbox), "labelIds": labels}, request=request)

    client = httpx.Client(transport=httpx.MockTransport(handler))
    trial = list(fetch_gmail(token, "work", client=client, cache_dir=cache, max_documents=1))
    assert trial[0].metadata["labels"] == ["INBOX", "UNREAD"]
    mailbox, labels = "1100", ["INBOX"]
    for _ in range(2):
        documents = list(fetch_gmail(token, "work", client=client, cache_dir=cache))
        assert documents[0].metadata["labels"] == ["INBOX"]


def _gmail_part(mime_type: str, text: str, **extra: Any) -> dict[str, Any]:
    return {
        "mimeType": mime_type,
        "body": {"data": base64.urlsafe_b64encode(text.encode()).decode()},
        **extra,
    }


@pytest.mark.parametrize(
    "main_part",
    [
        _gmail_part("text/html", "<p>The actual announcement</p>"),
        {
            "mimeType": "multipart/related",
            "parts": [_gmail_part("text/html", "<p>The actual announcement</p>")],
        },
    ],
)
def test_gmail_keeps_the_html_message_above_a_plain_text_footer(main_part: dict[str, Any]) -> None:
    # Mailing lists append a text/plain footer to an HTML message.
    document = _gmail_document(
        {
            "id": "m1",
            "payload": {
                "mimeType": "multipart/mixed",
                "parts": [main_part, _gmail_part("text/plain", "Unsubscribe from the list")],
            },
        },
        "work",
    )
    assert "The actual announcement" in document.content
    assert "Unsubscribe from the list" in document.content


def test_gmail_alternative_uses_the_plain_text_once_and_skips_attachments() -> None:
    alternative = {
        "mimeType": "multipart/alternative",
        "parts": [
            _gmail_part("text/plain", "Lunch at noon"),
            _gmail_part("text/html", "<b>Lunch at noon</b>"),
        ],
    }
    document = _gmail_document(
        {
            "id": "m1",
            "payload": {
                "mimeType": "multipart/mixed",
                "parts": [
                    alternative,
                    _gmail_part("text/calendar", "BEGIN:VCALENDAR", filename="invite.ics"),
                    _gmail_part("image/png", "not text"),
                ],
            },
        },
        "work",
    )
    assert document.content.endswith("Lunch at noon")
    assert document.content.count("Lunch at noon") == 1
    assert "VCALENDAR" not in document.content and "not text" not in document.content


def test_gmail_body_in_a_legacy_charset_keeps_its_letters() -> None:
    def document(raw: bytes, charset: str) -> Document:
        return _gmail_document(
            {
                "id": "m1",
                "payload": {
                    "mimeType": "text/plain",
                    "headers": [
                        {"name": "Content-Type", "value": f'text/plain; charset="{charset}"'}
                    ],
                    "body": {"data": base64.urlsafe_b64encode(raw).decode()},
                },
            },
            "work",
        )

    assert document("Größe: 5 €".encode("cp1252"), "windows-1252").content.endswith("Größe: 5 €")
    # A body that is already UTF-8 wins over a stale header.
    assert document("Größe".encode(), "iso-8859-1").content.endswith("Größe")
    assert document(b"caf\xe9", "no-such-charset").content.endswith("caf\ufffd")
