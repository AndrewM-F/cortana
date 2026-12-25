from __future__ import annotations

import json
import os
import sqlite3
import subprocess
import sys
from pathlib import Path
from typing import Any, ClassVar

import httpx
import pytest
from conftest import FakeDiscordRpc, FakeSlackClient, assert_private_path, response, write_token

from cortana.connectors import chat
from cortana.connectors.google import _private_cache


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
    assert slack_documents[0].content == "U1: Launch?\n\nU2: Yes"
    assert slack_documents[0].metadata["participants"] == ["U1", "U2"]

    token = tmp_path / "discord-rpc-token.json"
    client = tmp_path / "discord-rpc-client.json"
    write_token(token, '{"access_token":"secret","expiry":"2099-01-01T00:00:00Z"}')
    write_token(client, '{"client_id":"client"}')
    monkeypatch.setattr(chat, "_DiscordRpc", FakeDiscordRpc)
    discord_documents = list(chat.fetch_discord(["D1"], "work", token, client, max_documents=1))
    assert "https://files.test/report.pdf" in discord_documents[0].content
    assert discord_documents[0].metadata["author_id"] == "u1"


def test_slack_thread_messages_are_separated_by_blank_lines() -> None:
    parent = {"ts": "1.0", "user": "U1", "text": "Plan:\nship it"}
    thread = [
        parent,
        {"ts": "1.1", "user": "U2", "text": "Agreed"},
        {"ts": "1.2", "text": "No author"},
        {"ts": "1.3", "user": "U3", "text": ""},
    ]
    document = chat._slack_document_from_thread("C1", "work", parent, thread)
    assert document is not None
    # The indexer splits long threads at blank lines, so each message must
    # end at one; a message's own line breaks stay as they are.
    assert document.content == "U1: Plan:\nship it\n\nU2: Agreed\n\nunknown: No author"
    assert document.metadata["message_count"] == 4


def test_discord_connector_honors_document_cap(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    token = tmp_path / "discord-rpc-token.json"
    client = tmp_path / "discord-rpc-client.json"
    write_token(token, '{"access_token":"secret","expiry":"2099-01-01T00:00:00Z"}')
    write_token(client, '{"client_id":"client"}')
    messages = [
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
    monkeypatch.setattr(FakeDiscordRpc, "messages", messages)
    monkeypatch.setattr(chat, "_DiscordRpc", FakeDiscordRpc)
    cache = tmp_path / "cache"
    documents = list(
        chat.fetch_discord(["D1"], "work", token, client, cache_dir=cache, max_documents=1)
    )

    assert [document.source_id for document in documents] == ["100"]
    assert not (cache / "discord.sqlite3").exists()


def test_discord_bounded_validation_distinguishes_missing_and_empty_messages(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    token = tmp_path / "discord-rpc-token.json"
    client = tmp_path / "discord-rpc-client.json"
    write_token(token, '{"access_token":"fake-token","expiry":"2099-01-01T00:00:00Z"}')
    write_token(client, '{"client_id":"client"}')
    channel: dict[str, Any] = {"id": "D1"}
    monkeypatch.setattr(FakeDiscordRpc, "get_channel", lambda *_: channel)
    monkeypatch.setattr(chat, "_DiscordRpc", FakeDiscordRpc)

    with pytest.raises(RuntimeError, match="Discord message page must be a list"):
        list(chat.fetch_discord(["D1"], "work", token, client, max_documents=1))

    channel["messages"] = []
    assert list(chat.fetch_discord(["D1"], "work", token, client, max_documents=1)) == []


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
    assert_private_path(token, 0o600)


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
    messages = [
        {
            "id": "99",
            "content": "Status",
            "attachments": [],
            "timestamp": "2026-07-29T12:00:00Z",
            "author": {"id": "u1", "username": "Ada"},
        }
    ]
    monkeypatch.setattr(FakeDiscordRpc, "messages", messages)
    monkeypatch.setattr(chat, "_DiscordRpc", FakeDiscordRpc)
    cache = tmp_path / "cache"
    first = list(chat.fetch_discord(["D1"], "work", token, client, cache_dir=cache))
    messages = [
        *FakeDiscordRpc.messages,
        {
            "id": "100",
            "content": "Follow-up",
            "attachments": [],
            "timestamp": "2026-07-29T13:00:00Z",
            "author": {"id": "u2", "username": "Grace"},
        },
    ]
    monkeypatch.setattr(FakeDiscordRpc, "messages", messages)
    second = list(chat.fetch_discord(["D1"], "work", token, client, cache_dir=cache))

    assert [document.source_id for document in first] == ["99"]
    assert [document.source_id for document in second] == ["99", "100"]
    assert_private_path((cache / "discord.sqlite3"), 0o600)
    assert_private_path(cache, 0o700)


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
        assert_private_path(journal, 0o600)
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
    assert_private_path((cache / "slack.sqlite3"), 0o600)
    assert_private_path(cache, 0o700)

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


def test_slack_cache_prunes_channels_removed_from_the_source(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    monkeypatch.setenv("SLACK_TEST_TOKEN", "secret")
    real_client = httpx.Client

    def handler(request: httpx.Request) -> httpx.Response:
        if request.url.path.endswith("/conversations.history"):
            channel = request.url.params["channel"]
            messages = [{"ts": "10.0", "user": "U1", "text": f"Hello {channel}"}]
            return response(
                {"ok": True, "messages": messages, "response_metadata": {"next_cursor": ""}},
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
    first = list(chat.fetch_slack(["C1", "C2"], "work", "SLACK_TEST_TOKEN", cache_dir=cache))
    second = list(chat.fetch_slack(["C1"], "work", "SLACK_TEST_TOKEN", cache_dir=cache))

    assert sorted(document.source_id for document in first) == ["C1:10.0", "C2:10.0"]
    assert [document.source_id for document in second] == ["C1:10.0"]
    with sqlite3.connect(cache / "slack.sqlite3") as connection:
        assert connection.execute("SELECT DISTINCT channel_id FROM slack_threads").fetchall() == [
            ("C1",)
        ]
        assert connection.execute("SELECT channel_id FROM slack_channels").fetchall() == [("C1",)]


def test_slack_cache_keeps_removed_channels_when_a_refresh_fails(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    monkeypatch.setenv("SLACK_TEST_TOKEN", "secret")
    real_client = httpx.Client
    fail = False

    def handler(request: httpx.Request) -> httpx.Response:
        if fail:
            return response({"ok": False, "error": "channel_not_found"}, request=request)
        messages = [{"ts": "10.0", "user": "U1", "text": "Hello"}]
        return response(
            {"ok": True, "messages": messages, "response_metadata": {"next_cursor": ""}},
            request=request,
        )

    monkeypatch.setattr(
        chat.httpx,
        "Client",
        lambda **_kwargs: real_client(
            base_url="https://slack.test",
            transport=httpx.MockTransport(handler),
        ),
    )
    cache = tmp_path / "cache"
    list(chat.fetch_slack(["C1", "C2"], "work", "SLACK_TEST_TOKEN", cache_dir=cache))
    fail = True
    with pytest.raises(RuntimeError):
        list(chat.fetch_slack(["C1"], "work", "SLACK_TEST_TOKEN", cache_dir=cache))

    with sqlite3.connect(cache / "slack.sqlite3") as connection:
        assert connection.execute(
            "SELECT channel_id FROM slack_threads ORDER BY channel_id"
        ).fetchall() == [("C1",), ("C2",)]


def test_discord_cache_prunes_channels_removed_from_the_source(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    token = tmp_path / "discord-rpc-token.json"
    client = tmp_path / "discord-rpc-client.json"
    write_token(token, '{"access_token":"secret","expiry":"2099-01-01T00:00:00Z"}')
    write_token(client, '{"client_id":"client"}')
    monkeypatch.setattr(chat, "_DiscordRpc", FakeDiscordRpc)
    cache = tmp_path / "cache"
    message = {
        "id": "99",
        "content": "Status",
        "attachments": [],
        "timestamp": "2026-07-29T12:00:00Z",
        "author": {"id": "u1", "username": "Ada"},
    }
    monkeypatch.setattr(FakeDiscordRpc, "messages", [message])
    list(chat.fetch_discord(["D1"], "work", token, client, cache_dir=cache))
    monkeypatch.setattr(FakeDiscordRpc, "messages", [{**message, "id": "100"}])
    documents = list(chat.fetch_discord(["D2"], "work", token, client, cache_dir=cache))

    assert [document.source_id for document in documents] == ["100"]
    with sqlite3.connect(cache / "discord.sqlite3") as connection:
        assert connection.execute("SELECT id,channel_id FROM discord_messages").fetchall() == [
            ("100", "D2")
        ]
        assert connection.execute("SELECT channel_id FROM channels").fetchall() == [("D2",)]


def test_slack_text_is_unescaped_once() -> None:
    # Slack sends &, < and > as entities, and nothing else.
    parent = {"ts": "10.0", "user": "U1", "text": "if a &lt; b &amp;&amp; c -&gt; d"}
    reply = {"ts": "11.0", "user": "U2", "text": "type &amp;lt; and &copy;"}

    document = chat._slack_document_from_thread("C1", "work", parent, [parent, reply])

    assert document is not None
    assert document.title == "if a < b && c -> d"
    assert document.content == "U1: if a < b && c -> d\n\nU2: type &lt; and &copy;"
