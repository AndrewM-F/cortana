from __future__ import annotations

import base64
import json
import re
import subprocess
import sys
import threading
import time
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path
from typing import Any

import httpx
import pytest
from conftest import assert_private_path, response, write_token

from cortana.connectors import google
from cortana.connectors.google import (
    GoogleSession,
    _gmail_document,
    _plain_text,
    _private_cache,
    _timestamp,
    fetch_calendar,
    fetch_drive,
)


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


def test_google_session_honors_bounded_retry_after(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    token = tmp_path / "token.json"
    write_token(token, '{"token":"access"}')
    hints = ["2", "3600"]
    attempts = 0
    delays: list[float] = []

    def handler(request: httpx.Request) -> httpx.Response:
        nonlocal attempts
        attempts += 1
        if hints:
            return httpx.Response(429, headers={"retry-after": hints.pop(0)}, request=request)
        return response({"ok": True}, request=request)

    monkeypatch.setattr(google.time, "sleep", delays.append)
    client = httpx.Client(transport=httpx.MockTransport(handler))
    with GoogleSession(token, client) as session, pytest.raises(httpx.HTTPStatusError):
        session.request("GET", "https://example.test/retry")

    # The first hint is waited out; a hint beyond the budget ends the retries.
    assert attempts == 2
    assert delays == [2.0]


def test_google_session_stream_retries_transient_failures_before_yielding(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    token = tmp_path / "token.json"
    write_token(token, '{"token":"access"}')
    outcomes: list[Any] = [
        httpx.ReadTimeout("slow headers"),
        403,
        503,
    ]
    delays: list[float] = []

    def handler(request: httpx.Request) -> httpx.Response:
        outcome = outcomes.pop(0) if outcomes else 200
        if isinstance(outcome, Exception):
            raise outcome
        if outcome == 403:
            return response(
                {"error": {"errors": [{"reason": "userRateLimitExceeded"}]}},
                status=403,
                request=request,
            )
        return httpx.Response(outcome, text="body", request=request)

    monkeypatch.setattr(google.time, "sleep", delays.append)
    client = httpx.Client(transport=httpx.MockTransport(handler))
    with GoogleSession(token, client) as session:
        with session.stream("GET", "https://example.test/file") as streamed:
            assert streamed.read() == b"body"
        with pytest.raises(httpx.HTTPStatusError):
            outcomes.extend([500, 500, 500, 500])
            with session.stream("GET", "https://example.test/file"):
                pytest.fail("a failed stream must not be yielded")

    assert delays == [0.25, 0.5, 1.0, 0.25, 0.5, 1.0]


def test_google_drive_download_survives_one_throttled_response(tmp_path: Path) -> None:
    token = tmp_path / "token.json"
    write_token(token, '{"token":"access"}')
    downloads = 0

    def handler(request: httpx.Request) -> httpx.Response:
        nonlocal downloads
        if request.url.path == "/drive/v3/files":
            return response(
                {
                    "files": [
                        {
                            "id": "doc1",
                            "name": "Notes",
                            "mimeType": "text/plain",
                            "modifiedTime": "2026-07-29T12:00:00Z",
                        }
                    ]
                },
                request=request,
            )
        downloads += 1
        if downloads == 1:
            return httpx.Response(429, headers={"retry-after": "0"}, request=request)
        return httpx.Response(200, text="Throttled once", request=request)

    with httpx.Client(transport=httpx.MockTransport(handler)) as client:
        documents = list(fetch_drive(token, "work", client=client))

    assert downloads == 2
    assert [document.content for document in documents] == ["Throttled once"]


def _status_then_ok(
    statuses: list[int], headers: dict[str, str] | None = None
) -> tuple[list[httpx.Request], httpx.MockTransport]:
    requests: list[httpx.Request] = []

    def handler(request: httpx.Request) -> httpx.Response:
        requests.append(request)
        if len(requests) <= len(statuses):
            return httpx.Response(
                statuses[len(requests) - 1], headers=headers, json={}, request=request
            )
        return response({"ok": True}, request=request)

    return requests, httpx.MockTransport(handler)


def test_google_session_backs_off_exponentially_on_transient_status(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    token = tmp_path / "token.json"
    write_token(token, '{"token":"access"}')
    delays: list[float] = []
    monkeypatch.setattr(google.time, "sleep", delays.append)
    requests, transport = _status_then_ok([503, 429, 500])

    with GoogleSession(token, httpx.Client(transport=transport)) as session:
        assert session.request("GET", "https://example.test/retry").json() == {"ok": True}

    assert len(requests) == 4
    assert delays == [0.25, 0.5, 1.0]


def test_google_session_honours_bounded_retry_after(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    token = tmp_path / "token.json"
    write_token(token, '{"token":"access"}')
    delays: list[float] = []
    monkeypatch.setattr(google.time, "sleep", delays.append)
    requests, transport = _status_then_ok([429], {"retry-after": "7"})

    with GoogleSession(token, httpx.Client(transport=transport)) as session:
        session.request("GET", "https://example.test/retry")

    assert len(requests) == 2
    assert delays == [7.0]


def test_google_session_does_not_sleep_through_long_retry_after(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    token = tmp_path / "token.json"
    write_token(token, '{"token":"access"}')
    delays: list[float] = []
    monkeypatch.setattr(google.time, "sleep", delays.append)
    requests, transport = _status_then_ok([429], {"retry-after": "3600"})

    with (
        GoogleSession(token, httpx.Client(transport=transport)) as session,
        pytest.raises(httpx.HTTPStatusError),
    ):
        session.request("GET", "https://example.test/retry")

    assert len(requests) == 1
    assert delays == []


def test_google_session_does_not_retry_non_idempotent_requests(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    token = tmp_path / "token.json"
    write_token(token, '{"token":"access"}')
    monkeypatch.setattr(google.time, "sleep", lambda _seconds: None)
    requests, transport = _status_then_ok([503])

    with (
        GoogleSession(token, httpx.Client(transport=transport)) as session,
        pytest.raises(httpx.HTTPStatusError),
    ):
        session.request("POST", "https://example.test/retry")

    assert len(requests) == 1


def _refreshable_token(path: Path, **extra: str) -> None:
    write_token(
        path,
        json.dumps(
            {
                "token": "stale",
                "refresh_token": "refresh",
                "client_id": "client",
                "token_uri": "https://oauth2.googleapis.com/token",
                **extra,
            }
        ),
    )


def test_google_session_refreshes_once_for_concurrent_unauthorized_requests(
    tmp_path: Path,
) -> None:
    token = tmp_path / "token.json"
    _refreshable_token(token)
    refreshes = 0
    barrier = threading.Barrier(4)

    def handler(request: httpx.Request) -> httpx.Response:
        nonlocal refreshes
        if request.url.host == "oauth2.googleapis.com":
            refreshes += 1
            return response({"access_token": f"fresh-{refreshes}"}, request=request)
        if request.headers["authorization"] == "Bearer stale":
            # Every worker sees the stale token rejected before any refresh.
            barrier.wait(5)
            return response({}, status=401, request=request)
        return response({"token": request.headers["authorization"]}, request=request)

    with (
        GoogleSession(token, httpx.Client(transport=httpx.MockTransport(handler))) as session,
        ThreadPoolExecutor(max_workers=4) as pool,
    ):
        results = list(
            pool.map(
                lambda _index: session.request("GET", "https://api.test/data").json(),
                range(4),
            )
        )

    assert refreshes == 1
    assert results == [{"token": "Bearer fresh-1"}] * 4
    assert json.loads(token.read_text(encoding="utf-8"))["token"] == "fresh-1"


@pytest.mark.parametrize(
    ("expiry", "expected"),
    [
        ("2000-01-01T00:00:00Z", "Bearer fresh"),
        ("2099-01-01T00:00:00Z", "Bearer stale"),
        ("not-a-date", "Bearer stale"),
    ],
)
def test_google_session_refreshes_before_recorded_expiry(
    tmp_path: Path, expiry: str, expected: str
) -> None:
    token = tmp_path / "token.json"
    _refreshable_token(token, expiry=expiry)
    seen: list[str] = []

    def handler(request: httpx.Request) -> httpx.Response:
        if request.url.host == "oauth2.googleapis.com":
            return response({"access_token": "fresh", "expires_in": 3600}, request=request)
        seen.append(request.headers["authorization"])
        return response({"ok": True}, request=request)

    with GoogleSession(token, httpx.Client(transport=httpx.MockTransport(handler))) as session:
        session.request("GET", "https://api.test/data")

    # An expired token is replaced before the request, never sent and rejected.
    assert seen == [expected]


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
    assert_private_path(token, 0o600)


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


def test_html_text_keeps_non_ascii_characters() -> None:
    assert _plain_text("<p>caf\u00e9 \u4e2d\u6587 \u2014 na\u00efve</p>", "text/html") == (
        "caf\u00e9 \u4e2d\u6587 \u2014 na\u00efve"
    )
    encoded = base64.urlsafe_b64encode("<p>Gr\u00fc\u00dfe</p>".encode()).decode().rstrip("=")
    message = _gmail_document(
        {"id": "m-html", "payload": {"mimeType": "text/html", "body": {"data": encoded}}},
        "work",
    )
    assert message.content.endswith("Gr\u00fc\u00dfe")


def test_html_text_strips_raw_text_and_tags_like_the_reference_patterns() -> None:
    value = (
        "a<SCRIPT type=x>1</script>b<style>c</STYLE>d<script>never closed "
        "<p>e</p><style unclosed <b>f</b> <<x>g< h"
    )
    expected = re.sub(r"<(script|style).*?</\1>", " ", value, flags=re.I | re.S)
    expected = re.sub(r"<[^>]+>", " ", expected)
    assert _plain_text(value, "text/html") == expected.strip()


def test_html_text_is_linear_for_unterminated_tags() -> None:
    started = time.perf_counter()
    _plain_text("<style x " * 30_000 + "<a " * 80_000, "text/html")
    # The backtracking patterns took tens of seconds on this input.
    assert time.perf_counter() - started < 2.0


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


@pytest.mark.parametrize("max_documents", [None, 50])
def test_google_listings_refuse_a_repeated_page_token(
    tmp_path: Path, max_documents: int | None
) -> None:
    token = tmp_path / "token.json"
    write_token(token, '{"token":"access"}')
    listings = 0

    def handler(request: httpx.Request) -> httpx.Response:
        nonlocal listings
        listings += 1
        assert listings < 10, "the loop must stop on the repeated token"
        if request.url.path == "/drive/v3/files":
            next_token = "b" if request.url.params.get("pageToken") == "a" else "a"
            return response({"files": [], "nextPageToken": next_token}, request=request)
        return response({"items": [], "nextPageToken": "same"}, request=request)

    with httpx.Client(transport=httpx.MockTransport(handler)) as client:
        with pytest.raises(RuntimeError, match="Drive listing repeated a page token"):
            list(fetch_drive(token, "work", client=client, max_documents=max_documents))
        listings = 0
        with pytest.raises(RuntimeError, match="Calendar listing repeated a page token"):
            list(fetch_calendar(token, "work", client=client, max_documents=max_documents))


@pytest.mark.parametrize(
    "payload", [{"expires_in": 3600}, {"access_token": "new", "expires_in": "soon"}]
)
def test_google_session_rejects_malformed_refresh_response(
    tmp_path: Path, payload: dict[str, object]
) -> None:
    token = tmp_path / "token.json"
    _refreshable_token(token)
    token.write_text(json.dumps({**json.loads(token.read_text()), "token": ""}))

    def handler(request: httpx.Request) -> httpx.Response:
        return response(payload, request=request)

    with (
        GoogleSession(token, httpx.Client(transport=httpx.MockTransport(handler))) as session,
        pytest.raises(RuntimeError, match="Google OAuth provider returned an invalid"),
    ):
        session.request("GET", "https://api.test/data")


def test_google_session_retries_transient_refresh_failures(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    token = tmp_path / "token.json"
    write_token(token, json.dumps({"refresh_token": "refresh", "client_id": "client"}))
    delays: list[float] = []
    monkeypatch.setattr(google.time, "sleep", delays.append)
    attempts = 0

    def handler(request: httpx.Request) -> httpx.Response:
        nonlocal attempts
        attempts += 1
        if attempts == 1:
            raise httpx.ReadTimeout("slow token endpoint", request=request)
        if attempts == 2:
            return httpx.Response(503, json={}, request=request)
        return response({"access_token": "fresh"}, request=request)

    with GoogleSession(token, httpx.Client(transport=httpx.MockTransport(handler))) as session:
        assert session._access_token() == "fresh"

    assert attempts == 3
    assert delays == [0.25, 0.5]
    assert json.loads(token.read_text())["token"] == "fresh"


def test_google_session_does_not_retry_rejected_refresh(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    token = tmp_path / "token.json"
    write_token(token, json.dumps({"refresh_token": "refresh", "client_id": "client"}))
    monkeypatch.setattr(google.time, "sleep", lambda _seconds: None)
    attempts = 0

    def handler(request: httpx.Request) -> httpx.Response:
        nonlocal attempts
        attempts += 1
        return response({"error": "invalid_grant"}, status=400, request=request)

    with (
        GoogleSession(token, httpx.Client(transport=httpx.MockTransport(handler))) as session,
        pytest.raises(RuntimeError, match="invalid_grant"),
    ):
        session._access_token()

    assert attempts == 1


def test_google_session_retries_the_request_replayed_after_refresh(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    token = tmp_path / "token.json"
    _refreshable_token(token)
    delays: list[float] = []
    monkeypatch.setattr(google.time, "sleep", delays.append)
    statuses = [401, 503, 200]
    seen: list[tuple[int, str]] = []

    def handler(request: httpx.Request) -> httpx.Response:
        if request.url.path == "/token":
            return response({"access_token": "fresh"}, request=request)
        status = statuses[len(seen)]
        seen.append((status, request.headers["authorization"]))
        return response({"ok": status == 200}, status, request)

    with GoogleSession(token, httpx.Client(transport=httpx.MockTransport(handler))) as session:
        assert session.request("GET", "https://api.test/data").json() == {"ok": True}

    assert seen == [(401, "Bearer stale"), (503, "Bearer fresh"), (200, "Bearer fresh")]
    assert delays == [0.25]


def test_google_session_refreshes_only_once_per_request(tmp_path: Path) -> None:
    token = tmp_path / "token.json"
    _refreshable_token(token)
    refreshes = 0
    calls = 0

    def handler(request: httpx.Request) -> httpx.Response:
        nonlocal refreshes, calls
        if request.url.path == "/token":
            refreshes += 1
            return response({"access_token": f"fresh-{refreshes}"}, request=request)
        calls += 1
        return response({}, 401, request)

    with (
        GoogleSession(token, httpx.Client(transport=httpx.MockTransport(handler))) as session,
        pytest.raises(httpx.HTTPStatusError),
    ):
        session.request("GET", "https://api.test/data")

    assert (refreshes, calls) == (1, 2)


@pytest.mark.parametrize("error", [httpx.ConnectError, httpx.ReadError, httpx.RemoteProtocolError])
def test_google_session_retries_a_dropped_connection(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, error: type[httpx.TransportError]
) -> None:
    monkeypatch.setattr(google.time, "sleep", lambda _seconds: None)
    token = tmp_path / "token.json"
    write_token(token, '{"refresh_token":"refresh","client_id":"client"}')
    seen: dict[str, int] = {}

    def handler(request: httpx.Request) -> httpx.Response:
        path = request.url.path
        seen[path] = seen.get(path, 0) + 1
        if seen[path] == 1:
            raise error("Server disconnected without sending a response.", request=request)
        return response({"access_token": "fresh", "expires_in": 3600}, request=request)

    client = httpx.Client(transport=httpx.MockTransport(handler))
    with GoogleSession(token, client) as session:
        assert session.request("GET", "https://example.test/list").status_code == 200
        with session.stream("GET", "https://example.test/file") as streamed:
            assert streamed.read()
        with pytest.raises(error):
            session.request("POST", "https://example.test/write")
    assert seen == {"/token": 2, "/list": 2, "/file": 2, "/write": 1}
