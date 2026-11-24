from __future__ import annotations

import os
import subprocess
from pathlib import Path
from typing import Any, ClassVar

import httpx


def response(
    payload: Any, status: int = 200, request: httpx.Request | None = None
) -> httpx.Response:
    return httpx.Response(
        status, json=payload, request=request or httpx.Request("GET", "https://example.test")
    )


def assert_private_path(path: Path, mode: int) -> None:
    if os.name != "nt":
        assert path.stat().st_mode & 0o777 == mode
        return
    # Query access rules by SID because Get-Acl may display localized account names.
    result = subprocess.run(
        [
            "powershell.exe",
            "-NoProfile",
            "-NonInteractive",
            "-Command",
            r"""
            $ErrorActionPreference = 'Stop'
            Import-Module (Join-Path $PSHOME 'Modules\Microsoft.PowerShell.Security\Microsoft.PowerShell.Security.psd1') -ErrorAction Stop
            $acl = Get-Acl -LiteralPath $env:CORTANA_TEST_PRIVATE_PATH
            $current = [Security.Principal.WindowsIdentity]::GetCurrent().User.Value
            $rules = @($acl.GetAccessRules($true, $true, [Security.Principal.SecurityIdentifier]))
            $allowed = @($current, 'S-1-5-18')
            if ($rules.Count -ne 2 -or ($rules | Where-Object {
                $_.AccessControlType -ne 'Allow' -or $_.IdentityReference.Value -notin $allowed
            }) -or @($rules.IdentityReference.Value | Sort-Object -Unique).Count -ne 2) {
                throw 'Expected access rules for exactly the test owner and SYSTEM'
            }
            """,
        ],
        env={**os.environ, "CORTANA_TEST_PRIVATE_PATH": str(path)},
        capture_output=True,
        text=True,
        timeout=15,
    )
    assert result.returncode == 0, result.stderr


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
