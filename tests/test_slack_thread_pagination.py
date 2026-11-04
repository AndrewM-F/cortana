from __future__ import annotations

import sqlite3
from pathlib import Path

import httpx
import pytest

from cortana.connectors import chat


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
