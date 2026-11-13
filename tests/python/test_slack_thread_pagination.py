from __future__ import annotations

import json
import sqlite3
import subprocess
import sys
from pathlib import Path

import httpx
import pytest

from cortana.connectors import chat


@pytest.mark.parametrize("bounded", [False, True])
@pytest.mark.parametrize("hint", ["120", "Thu, 01 Jan 1970 00:18:40 GMT"])
def test_slack_429_retry_after_survives_next_fetch_and_new_process(
    monkeypatch: pytest.MonkeyPatch, tmp_path: Path, bounded: bool, hint: str
) -> None:
    monkeypatch.setenv("SLACK_TEST_TOKEN", "test")
    monkeypatch.setattr(chat.time, "time", lambda: 1000.0)
    monkeypatch.setattr(chat.time, "monotonic", lambda: 1000.0)
    calls = 0

    def handler(request: httpx.Request) -> httpx.Response:
        nonlocal calls
        calls += 1
        return httpx.Response(429, headers={"Retry-After": hint}, request=request)

    def fetch() -> list[chat.Document]:
        return list(
            chat.fetch_slack(
                ["C1"],
                "work",
                "SLACK_TEST_TOKEN",
                cache_dir=tmp_path,
                max_documents=1 if bounded else None,
                transport=httpx.MockTransport(handler),
            )
        )

    with pytest.raises(httpx.HTTPStatusError):
        fetch()
    with pytest.raises(RuntimeError, match="wait at least 120 seconds"):
        fetch()
    assert calls == 1
    program = """
import sys
from pathlib import Path
from cortana.connectors import chat
chat.time.time = lambda: 1030.0
chat.time.monotonic = lambda: 1030.0
try:
    chat._SlackRateLimit(Path(sys.argv[1])).wait_before_request()
except RuntimeError as error:
    print(error)
else:
    raise SystemExit('deadline was lost')
"""
    result = subprocess.run(
        [sys.executable, "-c", program, str(tmp_path)],
        capture_output=True,
        text=True,
        check=True,
        timeout=10,
    )
    assert "wait at least 90 seconds" in result.stdout


def test_slack_429_final_attempt_persists_retry_after(
    monkeypatch: pytest.MonkeyPatch, tmp_path: Path
) -> None:
    monkeypatch.setattr(chat.time, "time", lambda: 1000.0)
    monkeypatch.setattr(chat.time, "monotonic", lambda: 1000.0)
    transport = httpx.MockTransport(
        lambda request: httpx.Response(429, headers={"Retry-After": "120"}, request=request)
    )
    with httpx.Client(transport=transport) as client:
        assert (
            chat._get_with_backoff(
                client,
                "https://api.test/messages",
                params={},
                max_attempts=1,
                rate_limit=chat._SlackRateLimit(tmp_path),
            ).status_code
            == 429
        )
    with pytest.raises(RuntimeError, match="wait at least 120 seconds"):
        chat._SlackRateLimit(tmp_path).wait_before_request()


def test_slack_429_body_retry_after_does_not_shorten_existing_deadline(
    monkeypatch: pytest.MonkeyPatch, tmp_path: Path
) -> None:
    monkeypatch.setattr(chat.time, "time", lambda: 1000.0)
    monkeypatch.setattr(chat.time, "monotonic", lambda: 1000.0)
    limit = chat._SlackRateLimit(tmp_path)
    limit.record_delay(180)
    transport = httpx.MockTransport(
        lambda request: httpx.Response(429, json={"retry_after": 120}, request=request)
    )
    with httpx.Client(transport=transport) as client:
        response = client.get("https://api.test/messages")
    delay = chat._server_retry_after(response)
    assert delay == 120
    limit.record_delay(delay)
    with pytest.raises(RuntimeError, match="wait at least 180 seconds"):
        chat._SlackRateLimit(tmp_path).wait_before_request()


@pytest.mark.parametrize("delay", ["inf", "+Infinity", "NaN"])
def test_invalid_nonfinite_reset_does_not_block_next_page(
    monkeypatch: pytest.MonkeyPatch, delay: str
) -> None:
    monkeypatch.setenv("SLACK_TEST_TOKEN", "test")
    sleeps: list[float] = []
    monkeypatch.setattr(chat.time, "sleep", sleeps.append)
    calls = 0

    def handler(request: httpx.Request) -> httpx.Response:
        nonlocal calls
        calls += 1
        if calls == 1:
            return httpx.Response(
                200,
                headers={"x-ratelimit-remaining": "0", "x-ratelimit-reset-after": delay},
                json={"ok": True, "messages": [], "response_metadata": {"next_cursor": "next"}},
            )
        return httpx.Response(200, json={"ok": True, "messages": []})

    assert (
        list(
            chat.fetch_slack(
                ["C1"], "work", "SLACK_TEST_TOKEN", transport=httpx.MockTransport(handler)
            )
        )
        == []
    )
    assert calls == 2
    assert sleeps == []


@pytest.mark.parametrize("delay", ["90", "1e999"])
def test_long_reset_allows_final_page_after_bounded_wait(
    monkeypatch: pytest.MonkeyPatch, delay: str
) -> None:
    monkeypatch.setenv("SLACK_TEST_TOKEN", "test")
    sleeps: list[float] = []
    monkeypatch.setattr(chat.time, "sleep", sleeps.append)
    transport = httpx.MockTransport(
        lambda request: httpx.Response(
            200,
            headers={"x-ratelimit-remaining": "0", "x-ratelimit-reset-after": delay},
            json={"ok": True, "messages": [{"ts": "1.0", "text": "last page"}]},
            request=request,
        )
    )
    documents = list(chat.fetch_slack(["C1"], "work", "SLACK_TEST_TOKEN", transport=transport))
    assert [document.content for document in documents] == ["unknown: last page"]
    assert sleeps == [60.0]


@pytest.mark.parametrize("first_bounded", [False, True])
@pytest.mark.parametrize("second_bounded", [False, True])
def test_long_reset_survives_between_fetches_with_a_cache_directory(
    monkeypatch: pytest.MonkeyPatch, tmp_path: Path, first_bounded: bool, second_bounded: bool
) -> None:
    monkeypatch.setenv("SLACK_TEST_TOKEN", "test")
    clock = [1000.0]
    monkeypatch.setattr(chat.time, "time", lambda: clock[0])
    monkeypatch.setattr(chat.time, "monotonic", lambda: clock[0])
    monkeypatch.setattr(chat.time, "sleep", lambda delay: clock.__setitem__(0, clock[0] + delay))
    calls = 0

    def handler(request: httpx.Request) -> httpx.Response:
        nonlocal calls
        calls += 1
        if calls == 1:
            return httpx.Response(
                200,
                headers={"x-ratelimit-remaining": "0", "x-ratelimit-reset-after": "90"},
                json={"ok": True, "messages": []},
            )
        return httpx.Response(200, json={"ok": True, "messages": []})

    def fetch(bounded: bool) -> list[chat.Document]:
        return list(
            chat.fetch_slack(
                ["C1"],
                "work",
                "SLACK_TEST_TOKEN",
                cache_dir=tmp_path / "cache",
                max_documents=1 if bounded else None,
                transport=httpx.MockTransport(handler),
            )
        )

    assert fetch(first_bounded) == []
    with pytest.raises(RuntimeError, match="wait at least 30 seconds"):
        fetch(second_bounded)
    assert calls == 1
    clock[0] += 30
    assert fetch(second_bounded) == []
    assert calls == 2


def test_cached_reset_survives_a_new_process(
    monkeypatch: pytest.MonkeyPatch, tmp_path: Path
) -> None:
    monkeypatch.setattr(chat.time, "time", lambda: 1000.0)
    monkeypatch.setattr(chat.time, "monotonic", lambda: 1000.0)
    monkeypatch.setattr(chat.time, "sleep", lambda _: None)
    chat._SlackRateLimit(tmp_path).observe(
        httpx.Response(200, headers={"x-ratelimit-remaining": "0", "x-ratelimit-reset-after": "90"})
    )
    program = """
import sys
from pathlib import Path
from cortana.connectors import chat
chat.time.time = lambda: 1060.0
chat.time.monotonic = lambda: 1060.0
try:
    chat._SlackRateLimit(Path(sys.argv[1])).wait_before_request()
except RuntimeError as error:
    print(error)
else:
    raise SystemExit('deadline was lost')
"""
    result = subprocess.run(
        [sys.executable, "-c", program, str(tmp_path)],
        capture_output=True,
        text=True,
        check=True,
        timeout=10,
    )
    assert "wait at least 30 seconds" in result.stdout


def test_new_reset_does_not_shorten_a_persisted_deadline(
    monkeypatch: pytest.MonkeyPatch, tmp_path: Path
) -> None:
    clock = [1000.0]
    monkeypatch.setattr(chat.time, "time", lambda: clock[0])
    monkeypatch.setattr(chat.time, "monotonic", lambda: clock[0])
    monkeypatch.setattr(chat.time, "sleep", lambda delay: clock.__setitem__(0, clock[0] + delay))
    first = chat._SlackRateLimit(tmp_path)
    second = chat._SlackRateLimit(tmp_path)
    first.observe(
        httpx.Response(200, headers={"x-ratelimit-remaining": "0", "x-ratelimit-reset-after": "90"})
    )
    second.observe(
        httpx.Response(200, headers={"x-ratelimit-remaining": "0", "x-ratelimit-reset-after": "5"})
    )
    with pytest.raises(RuntimeError, match="wait at least 25 seconds"):
        second.wait_before_request()


@pytest.mark.parametrize("blocked_request", ["history", "replies"])
def test_long_reset_stops_before_next_request_and_rolls_back_cache(
    monkeypatch: pytest.MonkeyPatch, tmp_path: Path, blocked_request: str
) -> None:
    monkeypatch.setenv("SLACK_TEST_TOKEN", "test")
    clock = [100.0]
    monkeypatch.setattr(chat.time, "monotonic", lambda: clock[0])
    monkeypatch.setattr(chat.time, "time", lambda: clock[0])
    sleeps: list[float] = []

    def sleep(delay: float) -> None:
        sleeps.append(delay)
        clock[0] += delay

    monkeypatch.setattr(chat.time, "sleep", sleep)
    calls: list[str] = []
    refreshing = False

    def handler(request: httpx.Request) -> httpx.Response:
        calls.append(request.url.path)
        if not refreshing:
            return httpx.Response(
                200, json={"ok": True, "messages": [{"ts": "1.0", "text": "old"}]}
            )
        if request.url.path.endswith("/conversations.history"):
            message = {"ts": "2.0", "text": "new", "reply_count": int(blocked_request == "replies")}
            payload = {
                "ok": True,
                "messages": [message],
                "response_metadata": {"next_cursor": "next"},
            }
            return httpx.Response(
                200,
                headers={"x-ratelimit-remaining": "0", "x-ratelimit-reset-after": "90"},
                json=payload,
            )
        raise AssertionError("a second request must not be issued")

    cache = tmp_path / "cache"
    transport = httpx.MockTransport(handler)
    list(chat.fetch_slack(["C1"], "work", "SLACK_TEST_TOKEN", cache_dir=cache, transport=transport))
    with sqlite3.connect(cache / "slack.sqlite3") as connection:
        connection.execute("UPDATE slack_channels SET last_full='2000-01-01T00:00:00+00:00'")
        channels = connection.execute("SELECT * FROM slack_channels").fetchall()
        threads = connection.execute("SELECT * FROM slack_threads").fetchall()
    refreshing = True
    calls.clear()
    with pytest.raises(RuntimeError, match="reset exceeds"):
        list(
            chat.fetch_slack(
                ["C1"], "work", "SLACK_TEST_TOKEN", cache_dir=cache, transport=transport
            )
        )
    assert len(calls) == 1
    assert sleeps == [60.0]
    with pytest.raises(RuntimeError, match="wait at least 30 seconds"):
        list(
            chat.fetch_slack(
                ["C1"], "work", "SLACK_TEST_TOKEN", cache_dir=cache, transport=transport
            )
        )
    assert len(calls) == 1
    with sqlite3.connect(cache / "slack.sqlite3") as connection:
        assert connection.execute("SELECT * FROM slack_channels").fetchall() == channels
        assert connection.execute("SELECT * FROM slack_threads").fetchall() == threads


def test_short_reset_waits_before_next_page(monkeypatch: pytest.MonkeyPatch) -> None:
    monkeypatch.setenv("SLACK_TEST_TOKEN", "test")
    clock = [100.0]
    monkeypatch.setattr(chat.time, "monotonic", lambda: clock[0])
    sleeps: list[float] = []

    def sleep(delay: float) -> None:
        sleeps.append(delay)
        clock[0] += delay

    monkeypatch.setattr(chat.time, "sleep", sleep)
    calls = 0

    def handler(request: httpx.Request) -> httpx.Response:
        nonlocal calls
        calls += 1
        if calls == 1:
            return httpx.Response(
                200,
                headers={"x-ratelimit-remaining": "0", "x-ratelimit-reset-after": "0.75"},
                json={"ok": True, "messages": [], "response_metadata": {"next_cursor": "next"}},
            )
        assert sleeps == [0.75]
        return httpx.Response(200, json={"ok": True, "messages": []})

    assert (
        list(
            chat.fetch_slack(
                ["C1"], "work", "SLACK_TEST_TOKEN", transport=httpx.MockTransport(handler)
            )
        )
        == []
    )
    assert calls == 2


def test_long_reset_during_replies_does_not_emit_partial_thread(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    monkeypatch.setenv("SLACK_TEST_TOKEN", "test")
    clock = [100.0]
    monkeypatch.setattr(chat.time, "monotonic", lambda: clock[0])
    monkeypatch.setattr(chat.time, "sleep", lambda delay: clock.__setitem__(0, clock[0] + delay))
    calls: list[str] = []

    def handler(request: httpx.Request) -> httpx.Response:
        calls.append(request.url.path)
        if request.url.path.endswith("/conversations.history"):
            return httpx.Response(
                200,
                json={"ok": True, "messages": [{"ts": "1.0", "text": "parent", "reply_count": 1}]},
            )
        return httpx.Response(
            200,
            headers={"x-ratelimit-remaining": "0", "x-ratelimit-reset-after": "90"},
            json={
                "ok": True,
                "messages": [{"ts": "1.0", "text": "parent"}],
                "response_metadata": {"next_cursor": "next"},
            },
        )

    emitted = []
    with pytest.raises(RuntimeError, match="wait at least 30 seconds"):
        for document in chat.fetch_slack(
            ["C1"], "work", "SLACK_TEST_TOKEN", transport=httpx.MockTransport(handler)
        ):
            emitted.append(document)
    assert emitted == []
    assert len(calls) == 2


@pytest.mark.parametrize("full", [True, False])
@pytest.mark.parametrize(
    "reply_parent", ["", " \t\n", None, 123, "__missing__", "stale history text"]
)
@pytest.mark.parametrize("reply_text", ["", "reply survives"])
def test_conflicting_thread_preserves_cached_parent(
    monkeypatch: pytest.MonkeyPatch,
    tmp_path: Path,
    full: bool,
    reply_parent: object,
    reply_text: str,
) -> None:
    monkeypatch.setenv("SLACK_TEST_TOKEN", "test")
    state = {"refresh": False}

    def handler(request: httpx.Request) -> httpx.Response:
        if request.url.path.endswith("/conversations.history"):
            messages = [
                {"ts": "10.0", "text": "original", "reply_count": 0 if state["refresh"] else 1}
            ]
        else:
            reply: dict[str, object] = {"ts": "10.0"}
            if not state["refresh"] or reply_parent != "__missing__":
                reply["text"] = "original" if not state["refresh"] else reply_parent
            messages = [reply, {"ts": "11.0", "text": reply_text}]
        return httpx.Response(200, json={"ok": True, "messages": messages}, request=request)

    cache = tmp_path / "cache"
    transport = httpx.MockTransport(handler)
    initial = list(
        chat.fetch_slack(["C1"], "work", "SLACK_TEST_TOKEN", cache_dir=cache, transport=transport)
    )
    assert "original" in initial[0].content
    with sqlite3.connect(cache / "slack.sqlite3") as connection:
        connection.execute(
            "UPDATE slack_channels SET latest_ts=?, last_full=?",
            ("1.0", "2000-01-01T00:00:00+00:00" if full else "2999-01-01T00:00:00+00:00"),
        )
        before = connection.execute("SELECT parent_ts,body FROM slack_threads").fetchall()
    state["refresh"] = True
    emitted = []
    with pytest.raises(RuntimeError, match="Slack thread"):
        for document in chat.fetch_slack(
            ["C1"], "work", "SLACK_TEST_TOKEN", cache_dir=cache, transport=transport
        ):
            emitted.append(document)
    assert emitted == []
    with sqlite3.connect(cache / "slack.sqlite3") as connection:
        assert connection.execute("SELECT parent_ts,body FROM slack_threads").fetchall() == before


@pytest.mark.parametrize(
    "history_text,reply_text,expected",
    [
        ("", "", None),
        ("parent", "parent", "parent"),
    ],
)
def test_agreeing_thread_views_allow_empty_and_normal_messages(
    history_text: str, reply_text: str, expected: str | None
) -> None:
    parent = {"ts": "1.0", "text": history_text, "reply_count": 1}

    def handler(request: httpx.Request) -> httpx.Response:
        return httpx.Response(
            200,
            json={
                "ok": True,
                "messages": [{"ts": "1.0", "text": reply_text}, {"ts": "2.0", "text": ""}],
            },
            request=request,
        )

    with httpx.Client(
        base_url="https://slack.test", transport=httpx.MockTransport(handler)
    ) as client:
        thread = chat._slack_thread_messages(client, "C1", parent, strict=True)
    document = chat._slack_document_from_thread("C1", "work", parent, thread)
    assert (document is None) == (expected is None)
    if expected is not None:
        assert document is not None and expected in document.content


def test_agreeing_empty_thread_removes_cached_parent(
    monkeypatch: pytest.MonkeyPatch, tmp_path: Path
) -> None:
    monkeypatch.setenv("SLACK_TEST_TOKEN", "test")
    state = {"empty": False}

    def handler(request: httpx.Request) -> httpx.Response:
        text = "" if state["empty"] else "original"
        parent = {"ts": "10.0", "text": text, "reply_count": 1}
        messages = [parent]
        if request.url.path.endswith("/conversations.replies"):
            messages.append({"ts": "11.0", "text": "", "reply_count": 0})
        return httpx.Response(200, json={"ok": True, "messages": messages}, request=request)

    cache = tmp_path / "cache"
    transport = httpx.MockTransport(handler)
    assert (
        len(
            list(
                chat.fetch_slack(
                    ["C1"], "work", "SLACK_TEST_TOKEN", cache_dir=cache, transport=transport
                )
            )
        )
        == 1
    )
    with sqlite3.connect(cache / "slack.sqlite3") as connection:
        connection.execute("UPDATE slack_channels SET last_full='2000-01-01T00:00:00+00:00'")
    state["empty"] = True
    assert (
        list(
            chat.fetch_slack(
                ["C1"], "work", "SLACK_TEST_TOKEN", cache_dir=cache, transport=transport
            )
        )
        == []
    )
    with sqlite3.connect(cache / "slack.sqlite3") as connection:
        assert connection.execute("SELECT parent_ts FROM slack_threads").fetchall() == []


def test_bounded_fetch_rejects_whitespace_parent_mismatch(monkeypatch: pytest.MonkeyPatch) -> None:
    monkeypatch.setenv("SLACK_TEST_TOKEN", "test")

    def handler(request: httpx.Request) -> httpx.Response:
        if request.url.path.endswith("/conversations.history"):
            messages = [{"ts": "10.0", "text": "original", "reply_count": 1}]
        else:
            messages = [{"ts": "10.0", "text": " \t"}, {"ts": "11.0", "text": "reply"}]
        return httpx.Response(200, json={"ok": True, "messages": messages}, request=request)

    with pytest.raises(RuntimeError, match="conflicts"):
        list(
            chat.fetch_slack(
                ["C1"],
                "work",
                "SLACK_TEST_TOKEN",
                max_documents=1,
                transport=httpx.MockTransport(handler),
            )
        )


def test_empty_terminal_thread_page_fails_without_pruning_cached_parent(
    monkeypatch: pytest.MonkeyPatch, tmp_path: Path
) -> None:
    monkeypatch.setenv("SLACK_TEST_TOKEN", "test")
    calls = 0

    def handler(request: httpx.Request) -> httpx.Response:
        nonlocal calls
        if request.url.path.endswith("/conversations.history"):
            calls += 1
            messages = [{"ts": "1.0", "text": "original", "reply_count": 0 if calls == 1 else 1}]
        else:
            messages = []
        return httpx.Response(200, json={"ok": True, "messages": messages}, request=request)

    cache = tmp_path / "cache"
    transport = httpx.MockTransport(handler)
    assert (
        len(
            list(
                chat.fetch_slack(
                    ["C1"], "work", "SLACK_TEST_TOKEN", cache_dir=cache, transport=transport
                )
            )
        )
        == 1
    )
    with sqlite3.connect(cache / "slack.sqlite3") as connection:
        connection.execute("UPDATE slack_channels SET last_full='2000-01-01T00:00:00+00:00'")
    with pytest.raises(RuntimeError, match="Slack thread"):
        list(
            chat.fetch_slack(
                ["C1"], "work", "SLACK_TEST_TOKEN", cache_dir=cache, transport=transport
            )
        )
    with sqlite3.connect(cache / "slack.sqlite3") as connection:
        assert connection.execute("SELECT parent_ts FROM slack_threads").fetchall() == [("1.0",)]


@pytest.mark.parametrize("endpoint", ["history", "replies"])
def test_has_more_without_cursor_fails_snapshot(
    monkeypatch: pytest.MonkeyPatch, endpoint: str
) -> None:
    monkeypatch.setenv("SLACK_TEST_TOKEN", "test")

    def handler(request: httpx.Request) -> httpx.Response:
        history = request.url.path.endswith("/conversations.history")
        payload = {
            "ok": True,
            "messages": [
                {"ts": "1.0", "text": "parent", "reply_count": 0 if endpoint == "history" else 1}
            ],
        }
        if (endpoint == "history" and history) or (endpoint == "replies" and not history):
            payload["has_more"] = True
        return httpx.Response(200, json=payload, request=request)

    with pytest.raises(RuntimeError, match="cursor"):
        list(
            chat.fetch_slack(
                ["C1"], "work", "SLACK_TEST_TOKEN", transport=httpx.MockTransport(handler)
            )
        )


def test_slack_fetches_every_thread_page() -> None:
    cursors: list[str | None] = []

    def handler(request: httpx.Request) -> httpx.Response:
        cursor = request.url.params.get("cursor")
        cursors.append(cursor)
        messages = (
            [{"ts": "1.0", "user": "U1", "text": "Question"}]
            if not cursor
            else [{"ts": "2.0", "user": "U2", "text": "Answer"}]
        )
        return httpx.Response(
            200,
            json={
                "ok": True,
                "messages": messages,
                "response_metadata": {"next_cursor": "next" if not cursor else ""},
            },
            request=request,
        )

    with httpx.Client(
        base_url="https://slack.test", transport=httpx.MockTransport(handler)
    ) as client:
        parent = {"ts": "1.0", "user": "U1", "text": "Question", "reply_count": 1}
        thread = chat._slack_thread_messages(client, "C1", parent)
    assert [message["text"] for message in thread] == ["Question", "Answer"]
    assert cursors == [None, "next"]


@pytest.mark.parametrize(
    "messages,reply_count",
    [([{"ts": "2.0"}, {"ts": "3.0"}], 1), ([{"ts": "1.0"}, {"ts": "2.0"}], 2)],
)
def test_slack_rejects_thread_missing_parent_or_reported_replies(
    messages: list[dict[str, str]], reply_count: int
) -> None:
    def handler(request: httpx.Request) -> httpx.Response:
        return httpx.Response(200, json={"ok": True, "messages": messages}, request=request)

    with (
        httpx.Client(
            base_url="https://slack.test", transport=httpx.MockTransport(handler)
        ) as client,
        pytest.raises(RuntimeError, match="Slack thread response is incomplete"),
    ):
        chat._slack_thread_messages(client, "C1", {"ts": "1.0", "reply_count": reply_count})


def test_slack_rejects_repeated_thread_cursor() -> None:
    def handler(request: httpx.Request) -> httpx.Response:
        return httpx.Response(
            200,
            json={"ok": True, "messages": [], "response_metadata": {"next_cursor": "stuck"}},
            request=request,
        )

    with (
        httpx.Client(
            base_url="https://slack.test", transport=httpx.MockTransport(handler)
        ) as client,
        pytest.raises(RuntimeError, match="cursor"),
    ):
        chat._slack_thread_messages(client, "C1", {"ts": "1.0", "reply_count": 1})


def test_slack_thread_page_failure_aborts_fetch(monkeypatch: pytest.MonkeyPatch) -> None:
    monkeypatch.setenv("SLACK_TEST_TOKEN", "test")

    def handler(request: httpx.Request) -> httpx.Response:
        if request.url.path.endswith("/conversations.history"):
            payload = {
                "ok": True,
                "messages": [{"ts": "1.0", "text": "Question", "reply_count": 1}],
            }
        elif not request.url.params.get("cursor"):
            payload = {
                "ok": True,
                "messages": [{"ts": "1.0", "text": "Question"}],
                "response_metadata": {"next_cursor": "next"},
            }
        else:
            payload = {"ok": False, "error": "provider_error"}
        return httpx.Response(200, json=payload, request=request)

    with pytest.raises(RuntimeError, match="Slack API error"):
        list(
            chat.fetch_slack(
                ["C1"], "work", token_env="SLACK_TEST_TOKEN", transport=httpx.MockTransport(handler)
            )
        )


def test_slack_rejects_oversized_thread(monkeypatch: pytest.MonkeyPatch) -> None:
    monkeypatch.setattr(chat, "MAX_SLACK_THREAD_MESSAGES", 1)

    def handler(request: httpx.Request) -> httpx.Response:
        return httpx.Response(
            200, json={"ok": True, "messages": [{"ts": "1"}, {"ts": "2"}]}, request=request
        )

    with (
        httpx.Client(
            base_url="https://slack.test", transport=httpx.MockTransport(handler)
        ) as client,
        pytest.raises(RuntimeError, match="message limit"),
    ):
        chat._slack_thread_messages(client, "C1", {"ts": "1.0", "reply_count": 1})


def test_slack_bounds_empty_thread_pages(monkeypatch: pytest.MonkeyPatch) -> None:
    monkeypatch.setattr(chat, "MAX_SLACK_THREAD_PAGES", 2)
    calls = 0

    def handler(request: httpx.Request) -> httpx.Response:
        nonlocal calls
        calls += 1
        return httpx.Response(
            200,
            json={"ok": True, "messages": [], "response_metadata": {"next_cursor": str(calls)}},
            request=request,
        )

    with (
        httpx.Client(
            base_url="https://slack.test", transport=httpx.MockTransport(handler)
        ) as client,
        pytest.raises(RuntimeError, match="page limit"),
    ):
        chat._slack_thread_messages(client, "C1", {"ts": "1.0", "reply_count": 1})


def test_slack_cached_history_follows_cursor_after_empty_page(
    monkeypatch: pytest.MonkeyPatch, tmp_path: Path
) -> None:
    monkeypatch.setenv("SLACK_TEST_TOKEN", "test")

    def handler(request: httpx.Request) -> httpx.Response:
        cursor = request.url.params.get("cursor")
        return httpx.Response(
            200,
            json={
                "ok": True,
                "messages": [] if not cursor else [{"ts": "2.0", "text": "later page"}],
                "response_metadata": {"next_cursor": "next" if not cursor else ""},
            },
            request=request,
        )

    documents = list(
        chat.fetch_slack(
            ["C1"],
            "work",
            token_env="SLACK_TEST_TOKEN",
            cache_dir=tmp_path / "cache",
            transport=httpx.MockTransport(handler),
        )
    )
    assert [document.source_id for document in documents] == ["C1:2.0"]


def test_slack_repeated_history_cursor_fails(
    monkeypatch: pytest.MonkeyPatch, tmp_path: Path
) -> None:
    monkeypatch.setenv("SLACK_TEST_TOKEN", "test")

    def handler(request: httpx.Request) -> httpx.Response:
        return httpx.Response(
            200,
            json={"ok": True, "messages": [], "response_metadata": {"next_cursor": "stuck"}},
            request=request,
        )

    with pytest.raises(RuntimeError, match="cursor"):
        list(
            chat.fetch_slack(
                ["C1"],
                "work",
                token_env="SLACK_TEST_TOKEN",
                cache_dir=tmp_path / "cache",
                transport=httpx.MockTransport(handler),
            )
        )


def test_slack_history_rejects_missing_message_page(monkeypatch: pytest.MonkeyPatch) -> None:
    monkeypatch.setenv("SLACK_TEST_TOKEN", "test")

    def handler(request: httpx.Request) -> httpx.Response:
        return httpx.Response(200, json={"ok": True}, request=request)

    with pytest.raises(RuntimeError, match="invalid message page"):
        list(
            chat.fetch_slack(
                ["C1"], "work", token_env="SLACK_TEST_TOKEN", transport=httpx.MockTransport(handler)
            )
        )


@pytest.mark.parametrize("malformed", [None, {"ts": "invalid", "text": "broken"}])
def test_slack_cached_refresh_rejects_malformed_history(
    monkeypatch: pytest.MonkeyPatch, tmp_path: Path, malformed: object
) -> None:
    monkeypatch.setenv("SLACK_TEST_TOKEN", "test")
    calls = 0

    def handler(request: httpx.Request) -> httpx.Response:
        nonlocal calls
        calls += 1
        messages = (
            [{"ts": "1.0", "text": "original"}]
            if calls == 1
            else [{"ts": "2.0", "text": "new"}, malformed]
        )
        return httpx.Response(200, json={"ok": True, "messages": messages}, request=request)

    cache = tmp_path / "cache"
    transport = httpx.MockTransport(handler)
    assert (
        len(
            list(
                chat.fetch_slack(
                    ["C1"], "work", "SLACK_TEST_TOKEN", cache_dir=cache, transport=transport
                )
            )
        )
        == 1
    )
    with sqlite3.connect(cache / "slack.sqlite3") as connection:
        connection.execute("UPDATE slack_channels SET last_full='2000-01-01T00:00:00+00:00'")
    with pytest.raises(RuntimeError, match="Slack"):
        list(
            chat.fetch_slack(
                ["C1"], "work", "SLACK_TEST_TOKEN", cache_dir=cache, transport=transport
            )
        )
    with sqlite3.connect(cache / "slack.sqlite3") as connection:
        assert connection.execute("SELECT parent_ts FROM slack_threads").fetchall() == [("1.0",)]


def test_corrupt_slack_cache_fails_then_rebuilds(
    monkeypatch: pytest.MonkeyPatch, tmp_path: Path
) -> None:
    monkeypatch.setenv("SLACK_TEST_TOKEN", "test")
    calls = 0

    def handler(request: httpx.Request) -> httpx.Response:
        nonlocal calls
        calls += 1
        messages = [] if calls == 2 else [{"ts": "1.0", "text": "original"}]
        return httpx.Response(200, json={"ok": True, "messages": messages}, request=request)

    cache = tmp_path / "cache"
    transport = httpx.MockTransport(handler)

    def fetch():
        return list(
            chat.fetch_slack(
                ["C1"], "work", "SLACK_TEST_TOKEN", cache_dir=cache, transport=transport
            )
        )

    assert len(fetch()) == 1
    with sqlite3.connect(cache / "slack.sqlite3") as connection:
        connection.execute("UPDATE slack_threads SET body='not-json'")
    with pytest.raises(RuntimeError, match="Slack cache"):
        fetch()
    assert [document.source_id for document in fetch()] == ["C1:1.0"]


@pytest.mark.parametrize(
    "invalid", [-1, "-1", "-0", "+1", "1_0", " 1", "\u0661", True, False, 0.5, 1.0, None, "1.5"]
)
def test_invalid_reply_count_preserves_cached_thread_and_fails_bounded(
    monkeypatch: pytest.MonkeyPatch, tmp_path: Path, invalid: object
) -> None:
    monkeypatch.setenv("SLACK_TEST_TOKEN", "test")
    state = {"refresh": False}

    def handler(request: httpx.Request) -> httpx.Response:
        if request.url.path.endswith("/conversations.history"):
            messages = [
                {"ts": "10.0", "text": "parent", "reply_count": invalid if state["refresh"] else 1}
            ]
        else:
            messages = [{"ts": "10.0", "text": "parent"}, {"ts": "11.0", "text": "reply"}]
        return httpx.Response(200, json={"ok": True, "messages": messages}, request=request)

    cache = tmp_path / "cache"
    transport = httpx.MockTransport(handler)
    initial = list(
        chat.fetch_slack(["C1"], "work", "SLACK_TEST_TOKEN", cache_dir=cache, transport=transport)
    )
    assert "reply" in initial[0].content
    with sqlite3.connect(cache / "slack.sqlite3") as connection:
        connection.execute("UPDATE slack_channels SET last_full='2000-01-01T00:00:00+00:00'")
        before = connection.execute("SELECT parent_ts,body FROM slack_threads").fetchall()
    state["refresh"] = True
    with pytest.raises(RuntimeError, match="invalid reply count"):
        list(
            chat.fetch_slack(
                ["C1"], "work", "SLACK_TEST_TOKEN", cache_dir=cache, transport=transport
            )
        )
    with sqlite3.connect(cache / "slack.sqlite3") as connection:
        assert connection.execute("SELECT parent_ts,body FROM slack_threads").fetchall() == before
    for limit in (None, 1):
        with pytest.raises(RuntimeError, match="invalid reply count"):
            list(
                chat.fetch_slack(
                    ["C1"], "work", "SLACK_TEST_TOKEN", max_documents=limit, transport=transport
                )
            )


@pytest.mark.parametrize("reply_count", [None, 0, "0", 1, "1"])
def test_valid_or_missing_reply_count_remains_supported(reply_count: object) -> None:
    parent = {"ts": "10.0", "text": "parent"}
    if reply_count is not None:
        parent["reply_count"] = reply_count
    calls: list[str] = []

    def handler(request: httpx.Request) -> httpx.Response:
        calls.append(request.url.path)
        return httpx.Response(
            200,
            json={
                "ok": True,
                "messages": [{"ts": "10.0", "text": "parent"}, {"ts": "11.0", "text": "reply"}],
            },
            request=request,
        )

    with httpx.Client(
        base_url="https://slack.test", transport=httpx.MockTransport(handler)
    ) as client:
        thread = chat._slack_thread_messages(client, "C1", parent, strict=True)
    has_replies = reply_count in (1, "1")
    assert len(thread) == (2 if has_replies else 1)
    assert bool(calls) == has_replies


@pytest.mark.parametrize("count", ["missing", 0])
@pytest.mark.parametrize("outcome", ["retained", "deleted", "page_error", "missing_parent"])
def test_zero_or_missing_count_rechecks_cached_thread(
    monkeypatch: pytest.MonkeyPatch, tmp_path: Path, count: object, outcome: str
) -> None:
    monkeypatch.setenv("SLACK_TEST_TOKEN", "synthetic")
    state = {"refresh": False}
    calls: list[str] = []

    def handler(request: httpx.Request) -> httpx.Response:
        if request.url.path.endswith("/conversations.history"):
            parent: dict[str, object] = {"ts": "10.0", "text": "parent"}
            if not state["refresh"]:
                parent["reply_count"] = 1
            elif count != "missing":
                parent["reply_count"] = count
            return httpx.Response(200, json={"ok": True, "messages": [parent]}, request=request)
        cursor = request.url.params.get("cursor", "")
        calls.append(cursor)
        if state["refresh"] and cursor and outcome == "page_error":
            return httpx.Response(200, json={"ok": False, "error": "synthetic"}, request=request)
        if cursor:
            messages = [{"ts": "11.0", "text": "reply"}]
            payload: dict[str, object] = {"ok": True, "messages": messages}
        elif state["refresh"] and outcome == "deleted":
            payload = {"ok": True, "messages": [{"ts": "10.0", "text": "parent"}]}
        elif state["refresh"] and outcome == "missing_parent":
            payload = {"ok": True, "messages": []}
        else:
            payload = {
                "ok": True,
                "messages": [{"ts": "10.0", "text": "parent"}],
                "response_metadata": {"next_cursor": "page2"},
            }
        return httpx.Response(200, json=payload, request=request)

    cache = tmp_path / "cache"
    transport = httpx.MockTransport(handler)
    initial = list(
        chat.fetch_slack(["C1"], "work", "SLACK_TEST_TOKEN", cache_dir=cache, transport=transport)
    )
    assert "reply" in initial[0].content
    with sqlite3.connect(cache / "slack.sqlite3") as connection:
        connection.execute("UPDATE slack_channels SET last_full='2000-01-01T00:00:00+00:00'")
        before = connection.execute("SELECT parent_ts,body FROM slack_threads").fetchall()
    calls.clear()
    state["refresh"] = True
    if outcome in ("page_error", "missing_parent"):
        with pytest.raises(RuntimeError):
            list(
                chat.fetch_slack(
                    ["C1"], "work", "SLACK_TEST_TOKEN", cache_dir=cache, transport=transport
                )
            )
        with sqlite3.connect(cache / "slack.sqlite3") as connection:
            assert (
                connection.execute("SELECT parent_ts,body FROM slack_threads").fetchall() == before
            )
    else:
        result = list(
            chat.fetch_slack(
                ["C1"], "work", "SLACK_TEST_TOKEN", cache_dir=cache, transport=transport
            )
        )
        assert ("reply" in result[0].content) == (outcome == "retained")
    assert calls == ([""] if outcome in ("deleted", "missing_parent") else ["", "page2"])


@pytest.mark.parametrize("limit", [None, 1])
def test_thread_marker_requests_replies_without_count(
    monkeypatch: pytest.MonkeyPatch, limit: int | None
) -> None:
    monkeypatch.setenv("SLACK_TEST_TOKEN", "synthetic")
    calls: list[str] = []

    def handler(request: httpx.Request) -> httpx.Response:
        calls.append(request.url.path)
        if request.url.path.endswith("/conversations.history"):
            messages = [{"ts": "10.0", "thread_ts": "10.0", "text": "parent"}]
        else:
            messages = [{"ts": "10.0", "text": "parent"}, {"ts": "11.0", "text": "reply"}]
        return httpx.Response(200, json={"ok": True, "messages": messages}, request=request)

    documents = list(
        chat.fetch_slack(
            ["C1"],
            "work",
            "SLACK_TEST_TOKEN",
            max_documents=limit,
            transport=httpx.MockTransport(handler),
        )
    )
    assert "reply" in documents[0].content
    assert calls == ["/api/conversations.history", "/api/conversations.replies"]


@pytest.mark.parametrize(
    "prior_evidence", ["positive", "malformed", "marker", "bad_shape", "thread_parent_positive"]
)
@pytest.mark.parametrize("current_count", ["missing", 0])
@pytest.mark.parametrize("outcome", ["retained", "deleted", "error"])
def test_incomplete_prior_thread_rechecks_before_replacement(
    monkeypatch: pytest.MonkeyPatch,
    tmp_path: Path,
    prior_evidence: str,
    current_count: object,
    outcome: str,
) -> None:
    monkeypatch.setenv("SLACK_TEST_TOKEN", "synthetic")
    state = {"refresh": False}
    calls: list[str] = []

    def handler(request: httpx.Request) -> httpx.Response:
        if request.url.path.endswith("/conversations.history"):
            parent: dict[str, object] = {"ts": "10.0", "text": "parent"}
            if not state["refresh"]:
                parent["reply_count"] = 1
            elif current_count != "missing":
                parent["reply_count"] = current_count
            return httpx.Response(200, json={"ok": True, "messages": [parent]}, request=request)
        calls.append(request.url.path)
        if state["refresh"] and outcome == "error":
            return httpx.Response(200, json={"ok": False, "error": "synthetic"}, request=request)
        messages = [{"ts": "10.0", "text": "parent"}]
        if not state["refresh"] or outcome == "retained":
            messages.append({"ts": "11.0", "text": "reply"})
        return httpx.Response(200, json={"ok": True, "messages": messages}, request=request)

    cache = tmp_path / "cache"
    transport = httpx.MockTransport(handler)
    documents = list(
        chat.fetch_slack(["C1"], "work", "SLACK_TEST_TOKEN", cache_dir=cache, transport=transport)
    )
    assert "reply" in documents[0].content
    with sqlite3.connect(cache / "slack.sqlite3") as connection:
        body = json.loads(connection.execute("SELECT body FROM slack_threads").fetchone()[0])
        body["thread"] = body["thread"][:1]
        if prior_evidence == "malformed":
            body["parent"]["reply_count"] = -1
        elif prior_evidence == "marker":
            body["parent"].pop("reply_count")
            body["parent"]["thread_ts"] = "10.0"
        elif prior_evidence == "bad_shape":
            body["thread"] = None
        elif prior_evidence == "thread_parent_positive":
            body["parent"].pop("reply_count")
            body["thread"][0]["reply_count"] = 1
        connection.execute("UPDATE slack_threads SET body=?", (json.dumps(body),))
        connection.execute("UPDATE slack_channels SET last_full='2000-01-01T00:00:00+00:00'")
        before = connection.execute("SELECT parent_ts,body FROM slack_threads").fetchall()
    calls.clear()
    state["refresh"] = True
    if outcome == "error":
        with pytest.raises(RuntimeError):
            list(
                chat.fetch_slack(
                    ["C1"], "work", "SLACK_TEST_TOKEN", cache_dir=cache, transport=transport
                )
            )
        with sqlite3.connect(cache / "slack.sqlite3") as connection:
            assert (
                connection.execute("SELECT parent_ts,body FROM slack_threads").fetchall() == before
            )
    else:
        docs = list(
            chat.fetch_slack(
                ["C1"], "work", "SLACK_TEST_TOKEN", cache_dir=cache, transport=transport
            )
        )
        assert ("reply" in docs[0].content) == (outcome == "retained")
    assert calls == ["/api/conversations.replies"]


def test_slack_retries_a_dropped_connection_then_fails_closed(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    sleeps: list[float] = []
    monkeypatch.setattr(chat.time, "sleep", sleeps.append)
    failures: list[Exception] = [
        httpx.ReadTimeout("slow"),
        httpx.RemoteProtocolError("server disconnected"),
    ]

    def handler(request: httpx.Request) -> httpx.Response:
        if failures:
            raise failures.pop(0)
        return httpx.Response(200, json={"ok": True}, request=request)

    with httpx.Client(transport=httpx.MockTransport(handler)) as client:
        response = chat._get_with_backoff(client, "https://api.test/history", params={})
        assert response.status_code == 200
        assert sleeps == [1.0, 2.0]

        failures.extend([httpx.ConnectError("down")] * 2)
        with pytest.raises(httpx.ConnectError):
            chat._get_with_backoff(client, "https://api.test/history", params={}, max_attempts=2)
        # Configuration errors are not transient and are never retried.
        failures.append(httpx.UnsupportedProtocol("bad scheme"))
        with pytest.raises(httpx.UnsupportedProtocol):
            chat._get_with_backoff(client, "https://api.test/history", params={})
    assert sleeps == [1.0, 2.0, 1.0]


def test_slack_thread_keeps_one_copy_of_a_parent_repeated_on_each_page() -> None:
    parent = {"ts": "1.0", "user": "U1", "text": "Question", "reply_count": 2}

    def handler(request: httpx.Request) -> httpx.Response:
        cursor = request.url.params.get("cursor")
        reply = {"ts": "3.0" if cursor else "2.0", "user": "U2", "text": f"Answer {cursor}"}
        return httpx.Response(
            200,
            json={
                "ok": True,
                "messages": [dict(parent), reply],
                "response_metadata": {"next_cursor": "" if cursor else "next"},
            },
            request=request,
        )

    with httpx.Client(
        base_url="https://slack.test", transport=httpx.MockTransport(handler)
    ) as client:
        thread = chat._slack_thread_messages(client, "C1", parent, strict=True)
    document = chat._slack_document_from_thread("C1", "work", parent, thread)

    assert [message["ts"] for message in thread] == ["1.0", "2.0", "3.0"]
    assert document is not None
    assert document.content.count("Question") == 1
    assert document.metadata["message_count"] == 3


def test_rate_limit_reads_persisted_deadline_once_per_run(
    monkeypatch: pytest.MonkeyPatch, tmp_path: Path
) -> None:
    clock = [1000.0]
    monkeypatch.setattr(chat.time, "time", lambda: clock[0])
    monkeypatch.setattr(chat.time, "monotonic", lambda: clock[0])
    monkeypatch.setattr(chat.time, "sleep", lambda delay: clock.__setitem__(0, clock[0] + delay))
    chat._SlackRateLimit(tmp_path).record_delay(30)
    opened: list[str] = []
    original = chat._slack_database

    def counting(cache_dir: Path, name: str):
        opened.append(name)
        return original(cache_dir, name)

    monkeypatch.setattr(chat, "_slack_database", counting)
    limit = chat._SlackRateLimit(tmp_path)
    for _ in range(5):
        limit.wait_before_request()

    # The persisted deadline is honoured once, then requests use memory only.
    assert clock[0] == 1030.0
    assert opened == ["slack-rate-limit.sqlite3"]
    limit.record_delay(10)
    assert opened == ["slack-rate-limit.sqlite3"] * 2
    limit.wait_before_request()
    assert clock[0] == 1040.0
    assert opened == ["slack-rate-limit.sqlite3"] * 2
