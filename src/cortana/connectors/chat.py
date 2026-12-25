from __future__ import annotations

import datetime as dt
import json
import math
import os
import socket
import sqlite3
import struct
import sys
import threading
import time
from collections.abc import Callable, Iterable
from contextlib import closing
from decimal import Decimal
from pathlib import Path
from typing import Any, BinaryIO, Protocol, cast

import httpx

from . import _cache_dir, _token_path
from .http import json_payload, retry_after_seconds
from .model import Document

MAX_SLACK_THREAD_MESSAGES = 10_000
MAX_SLACK_THREAD_PAGES = 1_000
MAX_SLACK_HISTORY_PAGES = 10_000
# Failures where the request may never have reached Slack, or the reply was
# lost; these reads are safe to repeat. Configuration errors are not retried.
_TRANSIENT_TRANSPORT_ERRORS = (
    httpx.TimeoutException,
    httpx.NetworkError,
    httpx.RemoteProtocolError,
)


def fetch_slack(
    channel_ids: list[str],
    project: str,
    token_env: str = "SLACK_BOT_TOKEN",
    max_documents: int | None = None,
    cache_dir: Path | None = None,
    *,
    transport: httpx.BaseTransport | None = None,
    base_url: str = "https://slack.com/api",
) -> Iterable[Document]:
    token = _required_env(token_env)
    headers = {"Authorization": f"Bearer {token}"}
    with httpx.Client(
        base_url=base_url,
        headers=headers,
        timeout=30,
        follow_redirects=False,
        transport=transport,
    ) as client:
        # A bounded run is intentionally read-only with respect to the
        # persistent cursor cache. A partial snapshot must not advance a
        # cursor past records that were never enumerated.
        if cache_dir is not None and max_documents is None:
            yield from _fetch_slack_cached(client, channel_ids, project, cache_dir)
        else:
            yield from _fetch_slack_uncached(
                client,
                channel_ids,
                project,
                max_documents=max_documents,
                rate_limit=_SlackRateLimit(cache_dir),
            )


def _fetch_slack_uncached(
    client: httpx.Client,
    channel_ids: list[str],
    project: str,
    max_documents: int | None = None,
    rate_limit: _SlackRateLimit | None = None,
) -> Iterable[Document]:
    emitted = 0
    if rate_limit is None:
        rate_limit = _SlackRateLimit()
    for channel_id in channel_ids:
        cursor = ""
        seen_cursors: set[str] = set()
        for _ in range(MAX_SLACK_HISTORY_PAGES):
            response = _get_with_backoff(
                client,
                "/conversations.history",
                params={
                    "channel": channel_id,
                    "limit": min(200, max_documents or 200),
                    "cursor": cursor,
                },
                rate_limit=rate_limit,
            )
            payload = _slack_payload(response)
            for parent in _slack_messages(payload, strict=max_documents is None):
                thread = _slack_thread_messages(
                    client, channel_id, parent, strict=max_documents is None, rate_limit=rate_limit
                )
                document = _slack_document_from_thread(channel_id, project, parent, thread)
                if document is None:
                    continue
                yield document
                emitted += 1
                if max_documents is not None and emitted >= max_documents:
                    return
            cursor = _slack_next_cursor(payload, seen_cursors)
            if not cursor:
                break
        else:
            raise RuntimeError("Slack history exceeds the page limit")


def _slack_reply_count(parent: dict[str, Any]) -> int:
    value = parent.get("reply_count", 0)
    try:
        if isinstance(value, bool) or not isinstance(value, (int, str)):
            raise ValueError
        if isinstance(value, str) and (not value.isascii() or not value.isdigit()):
            raise ValueError
        count = int(value)
        if count < 0:
            raise ValueError
        return count
    except ValueError:
        raise RuntimeError("Slack message has an invalid reply count") from None


def _slack_thread_messages(
    client: httpx.Client,
    channel_id: str,
    parent: dict[str, Any],
    *,
    strict: bool = False,
    cached_replies: bool = False,
    rate_limit: _SlackRateLimit | None = None,
) -> list[dict[str, Any]]:
    if _slack_timestamp(parent.get("ts")) is None:
        if strict:
            raise RuntimeError("Slack message has an invalid timestamp")
        return []
    thread = [parent]
    reply_count = _slack_reply_count(parent)
    has_replies = reply_count > 0 or cached_replies or parent.get("thread_ts") == parent.get("ts")
    if has_replies:
        if rate_limit is None:
            rate_limit = _SlackRateLimit()
        thread = []
        first_by_ts: dict[str, dict[str, Any]] = {}
        cursor = ""
        seen_cursors: set[str] = set()
        for _ in range(MAX_SLACK_THREAD_PAGES):
            params: dict[str, Any] = {"channel": channel_id, "ts": parent["ts"], "limit": 200}
            if cursor:
                params["cursor"] = cursor
            replies = _get_with_backoff(
                client, "/conversations.replies", params=params, rate_limit=rate_limit
            )
            payload = _slack_payload(replies)
            for message in _slack_messages(payload, strict=strict):
                # The replies API can return the thread parent again at the top
                # of a later page. An identical repeat is the same message and
                # would otherwise appear once per page in the document; a
                # differing copy is kept so the conflict checks below see it.
                key = message.get("ts")
                if isinstance(key, str):
                    if first_by_ts.get(key) == message:
                        continue
                    first_by_ts.setdefault(key, message)
                thread.append(message)
            if len(thread) > MAX_SLACK_THREAD_MESSAGES:
                raise RuntimeError("Slack thread exceeds the message limit")
            cursor = _slack_next_cursor(payload, seen_cursors)
            if not cursor:
                break
        else:
            raise RuntimeError("Slack thread exceeds the page limit")
        valid_timestamps = {
            str(message.get("ts"))
            for message in thread
            if _slack_timestamp(message.get("ts")) is not None
        }
        if str(parent["ts"]) not in valid_timestamps or len(valid_timestamps) < reply_count + 1:
            raise RuntimeError("Slack thread response is incomplete")
        if strict and any(
            "text" in message and not isinstance(message["text"], str)
            for message in [parent, *thread]
        ):
            raise RuntimeError("Slack thread contains invalid message text")
        if (
            isinstance(parent.get("text"), str)
            and parent["text"].strip()
            and any(
                str(message.get("ts")) == str(parent["ts"])
                and (
                    not isinstance(message.get("text"), str)
                    or not message["text"].strip()
                    or message["text"] != parent["text"]
                )
                for message in thread
            )
        ):
            raise RuntimeError("Slack thread response conflicts with history parent")
    if strict and any(_slack_timestamp(message.get("ts")) is None for message in thread):
        raise RuntimeError("Slack thread has an invalid message timestamp")
    return [
        message
        for message in thread
        if isinstance(message, dict) and _slack_timestamp(message.get("ts")) is not None
    ]


def _slack_text(value: Any) -> str:
    """The text as written: Slack escapes these three characters and no others."""
    text = str(value or "")
    return text.replace("&lt;", "<").replace("&gt;", ">").replace("&amp;", "&")


def _slack_document_from_thread(
    channel_id: str,
    project: str,
    parent: dict[str, Any],
    thread: list[dict[str, Any]],
) -> Document | None:
    parent_timestamp = _slack_timestamp(parent.get("ts"))
    if parent_timestamp is None:
        return None
    # A blank line between messages lets the indexer's bounded splitter cut a
    # long thread at a message boundary (it prefers "\n\n") instead of at a
    # fixed byte offset in the middle of someone's message.
    text = "\n\n".join(
        f"{message.get('user', 'unknown')}: {_slack_text(message.get('text', ''))}"
        for message in thread
        if message.get("text")
    )
    if not text:
        return None
    timestamps = [
        timestamp
        for message in thread
        if (timestamp := _slack_timestamp(message.get("ts"))) is not None
    ]
    updated = max(timestamps, default=parent_timestamp)
    return Document(
        source="slack",
        source_id=f"{channel_id}:{parent['ts']}",
        title=_title(_slack_text(parent.get("text", "")), f"Slack {channel_id}"),
        content=text,
        uri=f"slack://channel?team=&id={channel_id}&message={parent['ts']}",
        updated_at=dt.datetime.fromtimestamp(updated, dt.UTC),
        project=project,
        metadata={
            "channel_id": channel_id,
            "participants": sorted({m.get("user") for m in thread if m.get("user")}),
            "message_count": len(thread),
        },
    )


def _fetch_slack_cached(
    client: httpx.Client,
    channel_ids: list[str],
    project: str,
    cache_dir: Path,
) -> Iterable[Document]:
    """Refresh the per-channel cache, then emit the complete cached snapshot.

    Only unbounded runs use the cache, so there is no document cap here.
    """
    cache = _slack_cache(cache_dir)
    rate_limit = _SlackRateLimit(cache_dir)
    try:
        for channel_id in channel_ids:
            cache.execute("DELETE FROM slack_seen WHERE channel_id=?", (channel_id,))
            cache.execute("DELETE FROM slack_timestamp_spellings")
            for (cached_timestamp,) in cache.execute(
                "SELECT parent_ts FROM slack_threads WHERE channel_id=?", (channel_id,)
            ):
                _remember_slack_timestamp(cache, cached_timestamp)
            row = cache.execute(
                "SELECT latest_ts,last_full FROM slack_channels WHERE channel_id=?",
                (channel_id,),
            ).fetchone()
            full = row is None or _full_refresh_due(str(row[1]))
            latest_ts = None if row is None else str(row[0] or "")
            cached_cursor = _slack_order_timestamp(latest_ts) if latest_ts else None
            if not full and latest_ts and cached_cursor is None:
                # A damaged cursor must not turn into an unbounded or skipped
                # incremental query. Rebuild this channel snapshot instead.
                full = True
                latest_ts = None
            # Newest message timestamp enumerated so far. It is persisted only
            # after every page for the channel succeeds, so a partial snapshot
            # never advances the cursor past records never enumerated.
            newest_ts = latest_ts
            newest_cursor = cached_cursor
            cursor = ""
            seen_cursors: set[str] = set()
            for _ in range(MAX_SLACK_HISTORY_PAGES):
                params: dict[str, Any] = {"channel": channel_id, "limit": 200}
                if cursor:
                    params["cursor"] = cursor
                elif not full and cached_cursor is not None:
                    params["oldest"] = latest_ts
                response = _get_with_backoff(
                    client, "/conversations.history", params=params, rate_limit=rate_limit
                )
                payload = _slack_payload(response)
                messages = _slack_messages(payload, strict=True)
                for parent in messages:
                    _remember_slack_timestamp(cache, parent.get("ts"))
                    parent_timestamp = _slack_order_timestamp(parent.get("ts"))
                    if parent_timestamp is None:
                        raise RuntimeError("Slack message has an invalid timestamp")
                    seen = cache.execute(
                        "INSERT OR IGNORE INTO slack_seen(channel_id,parent_ts) VALUES(?,?)",
                        (channel_id, str(parent["ts"])),
                    )
                    if seen.rowcount != 1:
                        raise RuntimeError("Slack history contains a duplicate parent timestamp")
                    # Keep the incremental threshold fixed at the cached cursor
                    # so later pages can deliver messages older than the newest
                    # one seen on an earlier page.
                    if not full and cached_cursor is not None and parent_timestamp <= cached_cursor:
                        continue
                    parent_key = str(parent["ts"])
                    old_row = cache.execute(
                        "SELECT body FROM slack_threads WHERE channel_id=? AND parent_ts=?",
                        (channel_id, parent_key),
                    ).fetchone()
                    cached_replies = False
                    if old_row is not None:
                        try:
                            previous = json.loads(old_row[0])
                            prior_parent = previous["parent"]
                            prior_thread = previous["thread"]
                            if (
                                not isinstance(prior_parent, dict)
                                or str(prior_parent.get("ts")) != parent_key
                                or not isinstance(prior_thread, list)
                                or not prior_thread
                                or any(
                                    not isinstance(message, dict)
                                    or _slack_timestamp(message.get("ts")) is None
                                    for message in prior_thread
                                )
                                or not any(
                                    str(message.get("ts")) == parent_key for message in prior_thread
                                )
                            ):
                                raise ValueError
                            cached_replies = len(prior_thread) > 1 or any(
                                "thread_ts" in message or _slack_reply_count(message) > 0
                                for message in [prior_parent, *prior_thread]
                            )
                        except (
                            json.JSONDecodeError,
                            KeyError,
                            TypeError,
                            ValueError,
                            RuntimeError,
                        ):
                            # A damaged row cannot tell us whether it had replies.
                            # A complete replies read can repair it without guessing.
                            cached_replies = True
                    thread = _slack_thread_messages(
                        client,
                        channel_id,
                        parent,
                        strict=True,
                        cached_replies=cached_replies,
                        rate_limit=rate_limit,
                    )
                    document = _slack_document_from_thread(channel_id, project, parent, thread)
                    if document is None:
                        cache.execute(
                            "DELETE FROM slack_threads WHERE channel_id=? AND parent_ts=?",
                            (channel_id, parent_key),
                        )
                    else:
                        cache.execute(
                            "INSERT OR REPLACE INTO slack_threads(channel_id,parent_ts,body) "
                            "VALUES(?,?,?)",
                            (
                                channel_id,
                                parent_key,
                                json.dumps(
                                    {"parent": parent, "thread": thread},
                                    separators=(",", ":"),
                                ),
                            ),
                        )
                    if newest_cursor is None or parent_timestamp > newest_cursor:
                        newest_ts = str(parent["ts"])
                        newest_cursor = parent_timestamp
                cursor = _slack_next_cursor(payload, seen_cursors)
                if not cursor:
                    break
            else:
                raise RuntimeError("Slack history exceeds the page limit")
            if full:
                cache.execute(
                    "DELETE FROM slack_threads WHERE channel_id=? "
                    "AND parent_ts NOT IN (SELECT parent_ts FROM slack_seen WHERE channel_id=?)",
                    (channel_id, channel_id),
                )
            cache.execute(
                "INSERT OR REPLACE INTO slack_channels(channel_id,latest_ts,last_full) "
                "VALUES(?,?,?)",
                (
                    channel_id,
                    newest_ts,
                    dt.datetime.now(dt.UTC).isoformat() if full else str(row[1]),
                ),
            )
            cache.commit()
        # Every configured channel refreshed; drop channels removed from the
        # source config so their threads stop accumulating in the cache. The
        # cache directory is per source, so no other source owns these rows.
        _prune_unconfigured_channels(cache, ("slack_threads", "slack_channels"), channel_ids)
        cache.commit()

        rows = cache.execute(
            "SELECT channel_id,parent_ts,body FROM slack_threads ORDER BY CAST(parent_ts AS REAL)"
        )
        for channel_id, parent_ts, body in rows:
            if str(channel_id) not in channel_ids:
                continue
            try:
                payload = json.loads(str(body))
                parent = payload["parent"]
                thread = payload["thread"]
                if (
                    not isinstance(parent, dict)
                    or str(parent.get("ts")) != str(parent_ts)
                    or _slack_timestamp(parent.get("ts")) is None
                    or not isinstance(thread, list)
                    or any(
                        not isinstance(message, dict) or _slack_timestamp(message.get("ts")) is None
                        for message in thread
                    )
                ):
                    raise ValueError("invalid cached Slack thread")
                document = _slack_document_from_thread(str(channel_id), project, parent, thread)
                if document is None:
                    raise ValueError("empty cached Slack thread")
            except (json.JSONDecodeError, KeyError, TypeError, ValueError):
                cache.execute(
                    "UPDATE slack_channels SET last_full=? WHERE channel_id=?",
                    ("1970-01-01T00:00:00+00:00", channel_id),
                )
                cache.commit()
                raise RuntimeError("Slack cache is invalid; a full refresh is required") from None
            yield document
        cache.commit()
    finally:
        cache.close()


def _prune_unconfigured_channels(
    cache: sqlite3.Connection, tables: tuple[str, ...], channel_ids: list[str]
) -> None:
    """Delete cached rows of channels that are no longer configured.

    Callers run this only after every configured channel refreshed, inside
    the same transaction as that refresh.
    """
    configured = sorted(set(channel_ids))
    placeholders = ",".join("?" * len(configured))
    for table in tables:
        cache.execute(
            f"DELETE FROM {table} WHERE channel_id NOT IN ({placeholders})",
            configured,
        )


def _remember_slack_timestamp(cache: sqlite3.Connection, value: object) -> None:
    if not isinstance(value, str):
        raise RuntimeError("Slack timestamp identity must be a string")
    parts = value.split(".")
    if (
        len(parts) > 2
        or not parts[0]
        or any(not part.isascii() or not part.isdigit() for part in parts)
    ):
        raise RuntimeError("Slack timestamp identity is invalid")
    integer = parts[0].lstrip("0") or "0"
    fraction = parts[1].rstrip("0") if len(parts) == 2 else ""
    key = f"{integer}.{fraction}"
    row = cache.execute(
        "SELECT spelling FROM slack_timestamp_spellings WHERE numeric_key=?", (key,)
    ).fetchone()
    if row is not None and row[0] != value:
        raise RuntimeError("Slack timestamp identity has an ambiguous spelling")
    if row is None:
        cache.execute(
            "INSERT INTO slack_timestamp_spellings(numeric_key,spelling) VALUES(?,?)", (key, value)
        )


def _slack_order_timestamp(value: object) -> Decimal | None:
    if not isinstance(value, str):
        return None
    parts = value.split(".")
    if len(parts) > 2 or any(not part.isascii() or not part.isdigit() for part in parts):
        return None
    return Decimal(value)


def _slack_database(cache_dir: Path, name: str) -> sqlite3.Connection:
    return _cache_dir.open_private_database(cache_dir / name, "Slack", durable=True)


def _slack_cache(cache_dir: Path) -> sqlite3.Connection:
    connection = _slack_database(cache_dir, "slack.sqlite3")
    connection.execute(
        "CREATE TABLE IF NOT EXISTS slack_threads("
        "channel_id TEXT NOT NULL,parent_ts TEXT NOT NULL,body TEXT NOT NULL,"
        "PRIMARY KEY(channel_id,parent_ts))"
    )
    connection.execute(
        "CREATE TABLE IF NOT EXISTS slack_channels("
        "channel_id TEXT PRIMARY KEY,latest_ts TEXT,last_full TEXT NOT NULL)"
    )
    connection.execute(
        "CREATE TEMP TABLE IF NOT EXISTS slack_seen("
        "channel_id TEXT NOT NULL,parent_ts TEXT NOT NULL,"
        "PRIMARY KEY(channel_id,parent_ts))"
    )
    connection.execute("DELETE FROM slack_seen")
    connection.execute(
        "CREATE TEMP TABLE IF NOT EXISTS slack_timestamp_spellings("
        "numeric_key TEXT PRIMARY KEY,spelling TEXT NOT NULL) WITHOUT ROWID"
    )
    return connection


def fetch_discord(
    channel_ids: list[str],
    project: str,
    token_path: Path,
    oauth_client_path: Path,
    cache_dir: Path | None = None,
    max_documents: int | None = None,
    rpc_factory: Callable[[str, str], _DiscordRpc] | None = None,
    retry_delay_seconds: float = 1.0,
) -> Iterable[Document]:
    client_id, client_secret = _read_discord_oauth_client(oauth_client_path)
    access_token = _read_discord_access_token(token_path, client_id, client_secret)
    factory = rpc_factory or _DiscordRpc.connect
    last_error: RuntimeError | None = None
    for attempt in range(2):
        try:
            rpc = factory(client_id, access_token)
            break
        except RuntimeError as error:
            last_error = error
            if attempt == 0:
                time.sleep(retry_delay_seconds)
    else:
        raise RuntimeError("Discord RPC authorization or discovery failed") from last_error
    try:
        # Bounded validation is read-only. A full run records the messages
        # currently available through Discord Desktop RPC without deleting
        # older rows: RPC has no paginated history endpoint, so a snapshot is
        # not proof that older cached messages disappeared.
        if cache_dir is not None and max_documents is None:
            yield from _fetch_discord_cached(rpc, channel_ids, project, cache_dir)
            return
        emitted = 0
        for channel_id in channel_ids:
            messages = _discord_page(rpc.get_channel(channel_id).get("messages"))
            for message in messages:
                document = _discord_document(message, channel_id, project)
                if document is not None:
                    yield document
                    emitted += 1
                    if max_documents is not None and emitted >= max_documents:
                        return
    finally:
        rpc.close()


def _fetch_discord_cached(
    client: _DiscordRpc,
    channel_ids: list[str],
    project: str,
    cache_dir: Path,
) -> Iterable[Document]:
    """Upsert the RPC snapshot, then emit the cached messages (unbounded runs only)."""
    cache = _discord_cache(cache_dir)
    try:
        for channel_id in channel_ids:
            messages = _discord_page(client.get_channel(channel_id).get("messages"), strict=True)
            if any(
                _parse_discord_timestamp(message.get("timestamp")) is None for message in messages
            ):
                raise RuntimeError("Discord message page contains an invalid timestamp")
            if any(not _discord_cacheable_content(message) for message in messages):
                raise RuntimeError("Discord message page contains invalid content or attachments")
            latest_id = None
            for message in messages:
                message_id = str(message["id"])
                changed = cache.execute(
                    "INSERT INTO discord_messages(id,channel_id,body) VALUES(?,?,?) "
                    "ON CONFLICT(id) DO UPDATE SET body=excluded.body "
                    "WHERE discord_messages.channel_id=excluded.channel_id",
                    (message_id, channel_id, json.dumps(message, separators=(",", ":"))),
                )
                if changed.rowcount != 1:
                    raise RuntimeError("Discord message id is already bound to another channel")
                if not latest_id or int(message_id) > int(latest_id):
                    latest_id = message_id
            cache.execute(
                "INSERT OR REPLACE INTO channels(channel_id,latest_id,last_full) VALUES(?,?,?)",
                (
                    channel_id,
                    latest_id,
                    dt.datetime.now(dt.UTC).isoformat(),
                ),
            )
        _prune_unconfigured_channels(cache, ("discord_messages", "channels"), channel_ids)
        # A later channel may reveal an ID collision or malformed page; no
        # earlier channel update should survive a failed full snapshot.
        cache.commit()

        rows = cache.execute(
            "SELECT rowid,id,channel_id,body FROM discord_messages ORDER BY CAST(id AS INTEGER)"
        )
        for rowid, message_id, channel_id, body in rows:
            if str(channel_id) not in channel_ids:
                continue
            try:
                cached_message = json.loads(str(body))
            except json.JSONDecodeError as error:
                raise RuntimeError(f"Discord cache row {rowid} contains invalid JSON") from error
            if (
                not isinstance(cached_message, dict)
                or not str(cached_message.get("id") or "").isdigit()
                or str(cached_message.get("id")) != str(message_id)
                or _parse_discord_timestamp(cached_message.get("timestamp")) is None
                or not _discord_cacheable_content(cached_message)
            ):
                raise RuntimeError(f"Discord cache row {rowid} is malformed")
            document = _discord_document(cached_message, str(channel_id), project)
            if document is not None:
                yield document
        cache.commit()
    finally:
        cache.close()


def _discord_cache(cache_dir: Path) -> sqlite3.Connection:
    connection = _cache_dir.open_private_database(cache_dir / "discord.sqlite3", "Discord")
    connection.execute(
        "CREATE TABLE IF NOT EXISTS discord_messages("
        "id TEXT PRIMARY KEY,channel_id TEXT NOT NULL,body TEXT NOT NULL)"
    )
    connection.execute(
        "CREATE TABLE IF NOT EXISTS channels("
        "channel_id TEXT PRIMARY KEY,latest_id TEXT,last_full TEXT NOT NULL)"
    )
    return connection


class _RpcConnection(Protocol):
    def sendall(self, data: bytes, /) -> None: ...

    def recv(self, size: int, /) -> bytes: ...

    def close(self) -> None: ...


_DISCORD_RPC_TIMEOUT_SECONDS = 30.0


class _DiscordPipe:
    """A Windows named pipe with the socket calls ``_DiscordRpc`` uses.

    A pipe opened as a file has no read deadline, so each read runs on a helper thread and the
    pipe is closed when Discord does not answer within the same 30 seconds a socket gets.
    """

    def __init__(self, handle: BinaryIO, timeout: float = _DISCORD_RPC_TIMEOUT_SECONDS):
        self._handle = handle
        self._timeout = timeout

    def sendall(self, data: bytes, /) -> None:
        self._handle.write(data)
        self._handle.flush()

    def recv(self, size: int, /) -> bytes:
        result: list[bytes] = []
        failure: list[BaseException] = []

        def read() -> None:
            try:
                result.append(self._handle.read(size) or b"")
            except BaseException as error:
                failure.append(error)

        reader = threading.Thread(target=read, name="discord-rpc-read", daemon=True)
        reader.start()
        reader.join(self._timeout)
        if reader.is_alive():
            self.close()
            raise TimeoutError("Discord RPC did not answer in time")
        if failure:
            raise failure[0]
        return result[0]

    def close(self) -> None:
        self._handle.close()


def _discord_uses_named_pipes() -> bool:
    """Discord Desktop serves RPC on named pipes on Windows and on Unix sockets elsewhere."""
    return os.name == "nt"


def _open_discord_ipc(path: str) -> _RpcConnection:
    if _discord_uses_named_pipes():
        return _DiscordPipe(open(path, "r+b", buffering=0))
    family = getattr(socket, "AF_UNIX", None)
    if family is None:
        raise RuntimeError(
            "Discord Desktop RPC is unavailable; this Python build lacks Unix sockets"
        )
    connection = socket.socket(family, socket.SOCK_STREAM)
    try:
        connection.settimeout(_DISCORD_RPC_TIMEOUT_SECONDS)
        connection.connect(path)
    except BaseException:
        connection.close()
        raise
    return connection


class _DiscordRpc:
    _OP_FRAME = 1
    _MAX_FRAME_BYTES = 4 * 1024 * 1024

    def __init__(self, connection: _RpcConnection):
        self._socket = connection

    @classmethod
    def connect(cls, client_id: str, access_token: str) -> _DiscordRpc:
        last_error: str | None = None
        paths = _discord_pipe_names() if _discord_uses_named_pipes() else _discord_socket_paths()
        for path in paths:
            if not _discord_uses_named_pipes() and getattr(socket, "AF_UNIX", None) is None:
                raise RuntimeError(
                    "Discord Desktop RPC is unavailable; this Python build lacks Unix sockets"
                )
            connection: _RpcConnection | None = None
            try:
                connection = _open_discord_ipc(path)
                rpc = cls(connection)
                rpc._send(0, {"v": 1, "client_id": client_id})
                ready = rpc._read()
                if ready.get("evt") != "READY":
                    raise RuntimeError("Discord RPC handshake failed")
                rpc._request("AUTHENTICATE", {"access_token": access_token})
                return rpc
            except (OSError, RuntimeError) as error:
                if connection is not None:
                    connection.close()
                last_error = str(error)
        detail = f": {last_error}" if last_error else ""
        raise RuntimeError(
            "Discord Desktop RPC is unavailable; start Discord and authorize Cortana" + detail
        )

    def get_channel(self, channel_id: str) -> dict[str, Any]:
        response = self._request("GET_CHANNEL", {"channel_id": channel_id})
        data = response.get("data")
        if not isinstance(data, dict):
            raise RuntimeError("Discord RPC returned invalid channel data")
        return cast(dict[str, Any], data)

    def close(self) -> None:
        self._socket.close()

    def _request(self, command: str, args: dict[str, Any]) -> dict[str, Any]:
        nonce = f"cortana-{os.urandom(12).hex()}"
        self._send(self._OP_FRAME, {"cmd": command, "args": args, "nonce": nonce})
        while True:
            response = self._read()
            if response.get("nonce") != nonce:
                continue
            if response.get("evt") == "ERROR":
                raise RuntimeError(f"Discord RPC {command} failed")
            return response

    def _send(self, opcode: int, payload: dict[str, Any]) -> None:
        body = json.dumps(payload, separators=(",", ":")).encode("utf-8")
        if len(body) > self._MAX_FRAME_BYTES:
            raise RuntimeError("Discord RPC request exceeded the safety limit")
        self._socket.sendall(struct.pack("<II", opcode, len(body)) + body)

    def _read(self) -> dict[str, Any]:
        header = _read_exact(self._socket, 8)
        opcode, length = struct.unpack("<II", header)
        if opcode != self._OP_FRAME:
            raise RuntimeError("Discord RPC returned an unsupported opcode")
        if length > self._MAX_FRAME_BYTES:
            raise RuntimeError("Discord RPC response exceeded the safety limit")
        try:
            value = json.loads(_read_exact(self._socket, length).decode("utf-8"))
        except (UnicodeDecodeError, json.JSONDecodeError) as error:
            raise RuntimeError("Discord RPC returned invalid JSON") from error
        if not isinstance(value, dict):
            raise RuntimeError("Discord RPC returned invalid JSON")
        return value


def _read_exact(connection: _RpcConnection, length: int) -> bytearray:
    body = bytearray()
    while len(body) < length:
        chunk = connection.recv(length - len(body))
        if not chunk:
            raise RuntimeError("Discord RPC connection closed unexpectedly")
        body.extend(chunk)
    # Callers decode or unpack the buffer directly; ``bytes(body)`` copied
    # every frame (up to 4 MiB) once more.
    return body


# A native Discord install creates ``discord-ipc-N`` directly in the runtime or temporary
# directory. The Flatpak and Snap packages are sandboxed and create it in their own directory
# under ``XDG_RUNTIME_DIR`` instead. Same list as ``crates/core/src/discord_rpc.rs``.
_DISCORD_SANDBOXED_SOCKET_DIRS = ("app/com.discordapp.Discord", "snap.discord")


def _discord_socket_paths() -> list[str]:
    roots: list[str] = []
    for variable in ("XDG_RUNTIME_DIR", "TMPDIR", "TMP", "TEMP"):
        value = os.environ.get(variable, "").strip()
        if value and value not in roots:
            roots.append(value)
    if "/tmp" not in roots:
        roots.append("/tmp")
    # Native sockets first, then the sandboxed packages' directories.
    runtime = os.environ.get("XDG_RUNTIME_DIR", "").strip()
    if runtime:
        roots.extend(os.path.join(runtime, sub) for sub in _DISCORD_SANDBOXED_SOCKET_DIRS)
    return [os.path.join(root, f"discord-ipc-{index}") for root in roots for index in range(10)]


def _discord_pipe_names() -> list[str]:
    """The named pipes Discord Desktop listens on under Windows, in the order a client tries them.

    Same list as ``pipe_names`` in ``crates/core/src/discord_rpc.rs``.
    """
    return [rf"\\.\pipe\discord-ipc-{index}" for index in range(10)]


def _read_discord_oauth_client(path: Path) -> tuple[str, str]:
    """Return the validated client_id and the (possibly empty) client_secret."""
    data = _read_private_json(path, "Discord OAuth client")
    client_id = str(data.get("client_id") or "").strip()
    if (
        not client_id
        or len(client_id) > 2048
        or any(character.isspace() for character in client_id)
    ):
        raise RuntimeError("Discord OAuth client has an invalid client_id")
    return client_id, str(data.get("client_secret") or "").strip()


def _read_discord_access_token(path: Path, client_id: str, client_secret: str) -> str:
    data = _read_private_json(path, "Discord RPC token")
    token = str(data.get("access_token") or "").strip()
    if not token or len(token) > 16 * 1024 or any(character.isspace() for character in token):
        raise RuntimeError("Discord RPC token is invalid; authorize Discord again")
    if not _discord_token_expired(data):
        return token
    refresh_token = str(data.get("refresh_token") or "").strip()
    if (
        not refresh_token
        or len(refresh_token) > 16 * 1024
        or any(character.isspace() for character in refresh_token)
    ):
        raise RuntimeError("Discord authorization cannot be refreshed; authorize Discord again")
    form: dict[str, str] = {
        "client_id": client_id,
        "refresh_token": refresh_token,
        "grant_type": "refresh_token",
    }
    if client_secret:
        form["client_secret"] = client_secret
    try:
        with httpx.Client(timeout=30, follow_redirects=False) as http:
            response = http.post("https://discord.com/api/oauth2/token", data=form)
    except httpx.HTTPError as error:
        raise RuntimeError("Discord authorization refresh request failed") from error
    if response.status_code < 200 or response.status_code >= 300:
        raise RuntimeError(f"Discord token refresh failed with status {response.status_code}")
    if len(response.content) > 64 * 1024:
        raise RuntimeError("Discord token refresh response exceeds 64 KiB")
    try:
        refreshed = response.json()
    except (ValueError, json.JSONDecodeError) as error:
        raise RuntimeError("Discord token refresh response is invalid JSON") from error
    if not isinstance(refreshed, dict):
        raise RuntimeError("Discord token refresh response must be an object")
    next_access = str(refreshed.get("access_token") or "").strip()
    if (
        not next_access
        or len(next_access) > 16 * 1024
        or any(character.isspace() for character in next_access)
    ):
        raise RuntimeError("Discord token refresh returned an invalid access token")
    next_refresh = str(refreshed.get("refresh_token") or "").strip() or refresh_token
    if len(next_refresh) > 16 * 1024 or any(character.isspace() for character in next_refresh):
        raise RuntimeError("Discord token refresh returned an invalid refresh token")
    expires_in = refreshed.get("expires_in", 604800)
    try:
        expires_seconds = max(0, int(expires_in))
    except (TypeError, ValueError) as error:
        raise RuntimeError("Discord token refresh returned an invalid expiry") from error
    next_data = dict(data)
    next_data.update(
        {
            "access_token": next_access,
            "token_type": str(refreshed.get("token_type") or data.get("token_type") or "Bearer"),
            "refresh_token": next_refresh,
            "scope": refreshed.get("scope") or data.get("scope"),
            "expiry": (dt.datetime.now(dt.UTC) + dt.timedelta(seconds=expires_seconds)).isoformat(),
        }
    )
    _write_private_json(path, next_data, "Discord RPC token")
    return next_access


def _discord_token_expired(data: dict[str, Any]) -> bool:
    value = data.get("expiry")
    if not isinstance(value, str) or not value.strip():
        return True
    try:
        expiry = dt.datetime.fromisoformat(value.replace("Z", "+00:00"))
    except ValueError:
        return True
    if expiry.tzinfo is None:
        expiry = expiry.replace(tzinfo=dt.UTC)
    return expiry <= dt.datetime.now(dt.UTC) + dt.timedelta(seconds=60)


def _write_private_json(path: Path, data: dict[str, Any], label: str) -> None:
    if not path.is_absolute():
        raise RuntimeError(f"{label} path must be absolute")
    _cache_dir.reject_symlink_components(path, "Discord cache directory")
    parent = path.parent
    parent.mkdir(mode=0o700, parents=True, exist_ok=True)
    if os.name != "nt":
        parent.chmod(0o700)
    if path.is_symlink():
        raise RuntimeError(f"{label} must not be a symlink")
    try:
        _cache_dir.write_private_text(
            path, json.dumps(data, indent=2, sort_keys=True) + "\n", prefix=".cortana-discord-"
        )
    except OSError as error:
        raise RuntimeError(f"could not persist {label}") from error


def _read_private_json(path: Path, label: str) -> dict[str, Any]:
    path = _token_path.validate_private_file_path(path, label, 64 * 1024)
    try:
        value = json.loads(path.read_text(encoding="utf-8"))
    except (OSError, UnicodeError, json.JSONDecodeError) as error:
        raise RuntimeError(f"{label} JSON is invalid") from error
    if not isinstance(value, dict):
        raise RuntimeError(f"{label} JSON must be an object")
    return value


def _full_refresh_due(last_full: str) -> bool:
    try:
        previous = dt.datetime.fromisoformat(last_full)
    except ValueError:
        return True
    return dt.datetime.now(dt.UTC) - previous.astimezone(dt.UTC) >= dt.timedelta(days=1)


def _discord_cacheable_content(message: dict[str, Any]) -> bool:
    attachments = message.get("attachments")
    return (
        isinstance(message.get("content"), str)
        and isinstance(attachments, list)
        and all(
            isinstance(item, dict)
            and isinstance(item.get("url"), str)
            and bool(item["url"].strip())
            for item in attachments
        )
    )


def _discord_document(message: dict[str, Any], channel_id: str, project: str) -> Document | None:
    message_id = str(message.get("id") or "").strip()
    if not message_id:
        return None
    content = str(message.get("content") or "").strip()
    attachments = "\n".join(
        str(item.get("url") or "")
        for item in message.get("attachments", [])
        if isinstance(item, dict) and item.get("url")
    )
    body = "\n".join(part for part in [content, attachments] if part)
    if not body:
        return None
    updated_at = _parse_discord_timestamp(message.get("timestamp"))
    if updated_at is None:
        return None
    author = message.get("author")
    username = author.get("username", "unknown") if isinstance(author, dict) else "unknown"
    author_id = author.get("id") if isinstance(author, dict) else None
    return Document(
        source="discord",
        source_id=message_id,
        title=_title(content, f"Discord {channel_id}"),
        content=f"{username}: {body}",
        uri=f"https://discord.com/channels/@me/{channel_id}/{message_id}",
        updated_at=updated_at,
        project=project,
        metadata={
            "channel_id": channel_id,
            "author_id": author_id,
        },
    )


def _discord_page(value: object, *, strict: bool = False) -> list[dict[str, Any]]:
    if not isinstance(value, list):
        raise RuntimeError("Discord message page must be a list")
    messages: list[dict[str, Any]] = []
    seen_ids: set[str] = set()
    for index, message in enumerate(value):
        if not isinstance(message, dict):
            if strict:
                raise RuntimeError(f"Discord message {index} must be an object")
            print(
                f"connector warning: skipping malformed Discord message {index}",
                file=sys.stderr,
            )
            continue
        message_id = str(message.get("id") or "").strip()
        if not message_id.isdigit():
            if strict:
                raise RuntimeError(f"Discord message {index} has an invalid id")
            print(
                f"connector warning: skipping Discord message {index} with invalid id",
                file=sys.stderr,
            )
            continue
        if strict and message_id in seen_ids:
            raise RuntimeError(f"Discord message page contains duplicate id at position {index}")
        seen_ids.add(message_id)
        message["id"] = message_id
        messages.append(message)
    if value and not messages:
        raise RuntimeError("Discord message page contained no usable records")
    return messages


def _parse_discord_timestamp(value: object) -> dt.datetime | None:
    if not isinstance(value, str) or not value.strip():
        return None
    try:
        parsed = dt.datetime.fromisoformat(value.replace("Z", "+00:00"))
    except ValueError:
        return None
    if parsed.tzinfo is None:
        return parsed.replace(tzinfo=dt.UTC)
    return parsed


def _required_env(name: str) -> str:
    value = os.environ.get(name, "").strip()
    if not value:
        raise RuntimeError(f"{name} is required")
    return value


def _slack_timestamp(value: object) -> float | None:
    if isinstance(value, bool) or not isinstance(value, (str, int, float)):
        return None
    try:
        timestamp = float(value)
    except (TypeError, ValueError):
        return None
    return timestamp if timestamp >= 0 else None


def _get_with_backoff(
    client: httpx.Client,
    url: str,
    *,
    params: dict[str, Any],
    max_attempts: int = 8,
    rate_limit: _SlackRateLimit | None = None,
) -> httpx.Response:
    if rate_limit is None:
        rate_limit = _SlackRateLimit()
    for attempt in range(max_attempts):
        rate_limit.wait_before_request()
        try:
            response = client.get(url, params=params)
        except _TRANSIENT_TRANSPORT_ERRORS:
            # A dropped connection or timeout on one page used to abort the
            # whole channel walk (and roll back every cached page before it).
            if attempt + 1 == max_attempts:
                raise
            time.sleep(min(float(2**attempt), 30.0))
            continue
        server_delay = None
        if response.status_code == 429:
            server_delay = _server_retry_after(response)
            if server_delay is not None and server_delay > 0:
                rate_limit.record_delay(server_delay)
        if response.status_code not in {429, 500, 502, 503, 504}:
            rate_limit.observe(response)
            return response
        if attempt + 1 == max_attempts:
            return response
        delay = _retry_after(response, attempt)
        if delay is None:
            return response
        # A recorded 429 deadline is honored at the start of the next
        # iteration. Other retryable responses use the ordinary backoff.
        if server_delay is None or server_delay <= 0:
            time.sleep(delay)
    raise AssertionError("retry loop must return")


def _retry_after(response: httpx.Response, attempt: int) -> float | None:
    """Return None when a server-directed wait exceeds the per-retry budget."""
    delay = _server_retry_after(response)
    if delay is not None:
        return max(delay, 0.0) if delay <= 60.0 else None
    return min(float(2**attempt), 30.0)


def _server_retry_after(response: httpx.Response) -> float | None:
    """Extract a valid server delay without applying the per-call wait budget."""
    delay = retry_after_seconds(response.headers.get("retry-after"))
    if delay is not None:
        return delay
    try:
        payload = json_payload(response)
        if isinstance(payload, dict) and payload.get("retry_after") is not None:
            raw = payload["retry_after"]
            if not isinstance(raw, bool) and isinstance(raw, (str, int, float)):
                # JSON numeric overflow becomes infinity before we inspect it.
                if isinstance(raw, float) and math.isinf(raw):
                    return sys.float_info.max if raw > 0 else -sys.float_info.max
                delay = retry_after_seconds(str(raw))
                if delay is not None:
                    return delay
    except (RuntimeError, TypeError, ValueError):
        pass
    return None


class _SlackRateLimit:
    """Gate future requests without throwing away the response that set the limit.

    With a cache directory the deadline is persisted so a later run honours it.
    The persisted value is read once, before the first request, and written
    only when a new deadline is recorded; every other request uses the
    in-memory deadline.
    """

    _DATABASE = "slack-rate-limit.sqlite3"

    def __init__(self, cache_dir: Path | None = None) -> None:
        self._deadline = 0.0
        self._budget_exceeded = False
        self._cache_dir = cache_dir
        self._loaded = cache_dir is None

    def _persistent(self) -> sqlite3.Connection:
        assert self._cache_dir is not None
        db = _slack_database(self._cache_dir, self._DATABASE)
        try:
            db.execute(
                "CREATE TABLE IF NOT EXISTS slack_rate_limit ("
                "id INTEGER PRIMARY KEY CHECK (id = 1), deadline REAL NOT NULL, "
                "budget_exceeded INTEGER NOT NULL)"
            )
        except Exception:
            db.close()
            raise
        return db

    def _merge(self, row: tuple[float, int] | None) -> None:
        """Adopt a persisted wall-clock deadline if it is later than the in-memory one."""
        if row is None:
            return
        deadline = time.monotonic() + (row[0] - time.time())
        if deadline > self._deadline:
            self._deadline = deadline
            self._budget_exceeded = bool(row[1])

    def _select(self, db: sqlite3.Connection) -> tuple[float, int] | None:
        return cast(
            "tuple[float, int] | None",
            db.execute(
                "SELECT deadline, budget_exceeded FROM slack_rate_limit WHERE id=1"
            ).fetchone(),
        )

    def observe(self, response: httpx.Response) -> None:
        if response.headers.get("x-ratelimit-remaining") != "0":
            return
        raw = response.headers.get("x-ratelimit-reset-after")
        if raw is None:
            return
        try:
            delay = float(raw)
        except ValueError:
            return
        # Literal NaN/Infinity are invalid hints. Preserve numeric overflow as
        # a long reset, as with Retry-After, rather than retrying too early.
        if (not math.isfinite(delay) and retry_after_seconds(raw) is None) or delay <= 0:
            return
        self.record_delay(delay)
        time.sleep(min(delay, 60.0))

    def record_delay(self, delay: float) -> None:
        deadline = time.monotonic() + delay
        if deadline > self._deadline:
            self._deadline = deadline
            self._budget_exceeded = delay > 60.0
        if self._cache_dir is not None:
            with closing(self._persistent()) as db, db:
                db.execute(
                    "INSERT INTO slack_rate_limit VALUES (1, ?, ?) "
                    "ON CONFLICT(id) DO UPDATE SET "
                    "budget_exceeded=CASE WHEN excluded.deadline > deadline "
                    "THEN excluded.budget_exceeded ELSE budget_exceeded END, "
                    "deadline=MAX(deadline, excluded.deadline)",
                    (time.time() + delay, delay > 60.0),
                )
                # Another process may have stored a later deadline.
                self._merge(self._select(db))
            self._loaded = True

    def wait_before_request(self) -> None:
        if not self._loaded:
            self._loaded = True
            assert self._cache_dir is not None
            if (self._cache_dir / self._DATABASE).exists():
                with closing(self._persistent()) as db:
                    self._merge(self._select(db))
        delay = self._deadline - time.monotonic()
        if self._budget_exceeded and delay > 0:
            remaining = str(math.ceil(delay)) if math.isfinite(delay) else "an unbounded number of"
            raise RuntimeError(
                "Slack rate limit reset exceeds the 60-second wait budget; "
                f"wait at least {remaining} seconds before retrying"
            )
        if delay > 0:
            time.sleep(delay)
        self._deadline = 0.0
        self._budget_exceeded = False


def _slack_payload(response: httpx.Response) -> dict[str, Any]:
    response.raise_for_status()
    raw_payload = json_payload(response)
    if not isinstance(raw_payload, dict):
        raise RuntimeError("Slack API returned an invalid response")
    payload: dict[str, Any] = raw_payload
    if not payload.get("ok"):
        raise RuntimeError(f"Slack API error: {payload.get('error', 'unknown')}")
    return payload


def _slack_next_cursor(payload: dict[str, Any], seen: set[str]) -> str:
    metadata = payload.get("response_metadata")
    if metadata is not None and not isinstance(metadata, dict):
        raise RuntimeError("Slack API returned invalid cursor metadata")
    cursor = metadata.get("next_cursor") if isinstance(metadata, dict) else None
    if cursor is None or cursor == "":
        if payload.get("has_more") is True:
            raise RuntimeError("Slack API indicated more results without a cursor")
        return ""
    if not isinstance(cursor, str) or cursor in seen:
        raise RuntimeError("Slack API returned an invalid or repeated cursor")
    seen.add(cursor)
    return cursor


def _slack_messages(payload: dict[str, Any], *, strict: bool = False) -> list[dict[str, Any]]:
    value = payload.get("messages")
    if not isinstance(value, list):
        raise RuntimeError("Slack API returned an invalid message page")
    messages = [message for message in value if isinstance(message, dict)]
    if strict and len(messages) != len(value):
        raise RuntimeError("Slack API message page contains malformed records")
    if value and not messages:
        raise RuntimeError("Slack API message page contained no usable records")
    if len(messages) != len(value):
        print("connector warning: skipping malformed Slack message records", file=sys.stderr)
    return messages


def _title(text: str, fallback: str) -> str:
    normalized = " ".join(text.split())
    return normalized[:100] or fallback
