from __future__ import annotations

import datetime as dt
import json
import sqlite3
import threading
from pathlib import Path
from typing import Any, ClassVar

import httpx
import pytest
from conftest import response, write_token

from cortana.connectors import google
from cortana.connectors.google import (
    GoogleSession,
    fetch_calendar,
)
from cortana.connectors.model import Document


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
