from __future__ import annotations

import os
from pathlib import Path
from typing import Any, ClassVar

import httpx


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
