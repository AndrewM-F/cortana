from __future__ import annotations

from pathlib import Path
from typing import Any

import httpx
from conftest import response, write_token

from cortana.connectors import google
from cortana.connectors.google import drive_permission_acl, fetch_drive

RESTRICTED = ("google-drive:restricted",)


def test_permissions_map_to_labels_and_fail_closed() -> None:
    item = {
        "permissions": [
            {"type": "user", "role": "owner", "emailAddress": "Alice@Example.test"},
            {"type": "group", "role": "reader", "emailAddress": "eng@example.test"},
            {"type": "domain", "role": "commenter", "domain": "Example.test"},
            {"type": "anyone", "role": "reader"},
            {
                "type": "user",
                "role": "reader",
                "emailAddress": "gone@example.test",
                "deleted": True,
            },
            {"type": "user", "role": "unknown", "emailAddress": "odd@example.test"},
            {"type": "user", "role": "reader"},
            "not an object",
        ]
    }
    assert drive_permission_acl(item) == (
        "google-drive:anyone",
        "google-drive:domain:example.test",
        "google-drive:group:eng@example.test",
        "google-drive:user:alice@example.test",
    )
    # No readable sharing never means public.
    assert drive_permission_acl({}) == RESTRICTED
    assert drive_permission_acl({"permissions": None}) == RESTRICTED
    assert drive_permission_acl({"permissions": []}) == RESTRICTED
    assert drive_permission_acl({"permissions": [{"type": "user", "role": "reader"}]}) == RESTRICTED


def _file(file_id: str, modified: str = "2026-07-29T12:00:00Z", **extra: Any) -> dict[str, Any]:
    return {
        "id": file_id,
        "name": file_id,
        "mimeType": "text/plain",
        "modifiedTime": modified,
        **extra,
    }


def test_drive_sync_records_sharing_and_applies_changes_within_one_sync(tmp_path: Path) -> None:
    token = tmp_path / "token.json"
    write_token(token, '{"token":"access","refresh_token":"refresh","client_id":"client"}')
    cache = tmp_path / "cache"
    permission_reads: list[str] = []
    listing_fields: list[str] = []
    change_fields: list[str] = []

    def handler(request: httpx.Request) -> httpx.Response:
        path = request.url.path
        if path == "/drive/v3/changes/startPageToken":
            return response({"startPageToken": "100"}, request=request)
        if path == "/drive/v3/files":
            listing_fields.append(request.url.params["fields"])
            return response(
                {
                    "files": [
                        _file(
                            "shared",
                            permissions=[
                                {
                                    "type": "user",
                                    "role": "owner",
                                    "emailAddress": "bob@example.test",
                                },
                                {
                                    "type": "user",
                                    "role": "reader",
                                    "emailAddress": "alice@example.test",
                                },
                            ],
                        ),
                        _file(
                            "restricted",
                            permissions=[
                                {
                                    "type": "user",
                                    "role": "owner",
                                    "emailAddress": "bob@example.test",
                                }
                            ],
                        ),
                        # A shared-drive file: sharing is read per file.
                        _file("team-drive"),
                        # Sharing cannot be read: hidden, not public.
                        _file("unreadable"),
                    ]
                },
                request=request,
            )
        if path.endswith("/permissions"):
            file_id = path.split("/")[-2]
            permission_reads.append(file_id)
            if file_id == "unreadable":
                return response({"error": {"code": 403}}, status=403, request=request)
            if request.url.params.get("pageToken") is None:
                return response(
                    {
                        "permissions": [
                            {
                                "type": "group",
                                "role": "organizer",
                                "emailAddress": "eng@example.test",
                            }
                        ],
                        "nextPageToken": "p2",
                    },
                    request=request,
                )
            return response(
                {"permissions": [{"type": "domain", "role": "reader", "domain": "example.test"}]},
                request=request,
            )
        if path == "/drive/v3/changes":
            change_fields.append(request.url.params["fields"])
            return response(
                {
                    "changes": [
                        {
                            "fileId": "shared",
                            "file": _file(
                                "shared",
                                "2026-07-29T13:00:00Z",
                                permissions=[
                                    {
                                        "type": "user",
                                        "role": "owner",
                                        "emailAddress": "bob@example.test",
                                    }
                                ],
                            ),
                        }
                    ],
                    "newStartPageToken": "120",
                },
                request=request,
            )
        return httpx.Response(200, text=f"body-{path.rsplit('/', 1)[-1]}", request=request)

    client = httpx.Client(transport=httpx.MockTransport(handler))
    first = {
        document.source_id: document.acl
        for document in fetch_drive(
            token, "work", client=client, cache_dir=cache, permission_acl=True
        )
    }
    assert first == {
        "restricted": ("google-drive:user:bob@example.test",),
        "shared": ("google-drive:user:alice@example.test", "google-drive:user:bob@example.test"),
        "team-drive": ("google-drive:domain:example.test", "google-drive:group:eng@example.test"),
        "unreadable": RESTRICTED,
    }
    assert sorted(permission_reads) == ["team-drive", "team-drive", "unreadable"]
    assert all("permissions(type,role,emailAddress,domain,deleted)" in f for f in listing_fields)

    # Alice is removed from "shared": the next sync's change applies it.
    second = {
        document.source_id: document.acl
        for document in fetch_drive(
            token, "work", client=client, cache_dir=cache, permission_acl=True
        )
    }
    assert second["shared"] == ("google-drive:user:bob@example.test",)
    assert second["team-drive"] == first["team-drive"], "cached sharing is kept"
    assert len(listing_fields) == 1, "the second sync used the changes feed"
    assert all("permissions(type,role,emailAddress,domain,deleted)" in f for f in change_fields)


def test_permission_acl_is_off_by_default_and_rebinds_the_cache(tmp_path: Path) -> None:
    token = tmp_path / "token.json"
    write_token(token, '{"token":"access","refresh_token":"refresh","client_id":"client"}')
    cache = tmp_path / "cache"
    listings = 0

    def handler(request: httpx.Request) -> httpx.Response:
        nonlocal listings
        path = request.url.path
        if path == "/drive/v3/changes/startPageToken":
            return response({"startPageToken": "100"}, request=request)
        if path == "/drive/v3/changes":
            return response({"changes": [], "newStartPageToken": "100"}, request=request)
        if path == "/drive/v3/files":
            listings += 1
            assert ("permissions(" in request.url.params["fields"]) == (listings > 1)
            return response({"files": [_file("doc")]}, request=request)
        if path.endswith("/permissions"):
            return response(
                {"permissions": [{"type": "user", "role": "reader", "emailAddress": "a@x.test"}]},
                request=request,
            )
        return httpx.Response(200, text="body", request=request)

    client = httpx.Client(transport=httpx.MockTransport(handler))
    plain = list(fetch_drive(token, "work", client=client, cache_dir=cache))
    assert plain[0].acl == ()
    # Turning it on lists every file again instead of reusing records
    # cached without their sharing.
    scoped = list(fetch_drive(token, "work", client=client, cache_dir=cache, permission_acl=True))
    assert listings == 2
    assert scoped[0].acl == ("google-drive:user:a@x.test",)


def test_cli_passes_the_permission_flag(monkeypatch: Any, tmp_path: Path) -> None:
    from cortana.connectors import __main__ as cli

    captured: dict[str, Any] = {}

    def fake_fetch(*_args: Any, **kwargs: Any) -> list[Any]:
        captured.update(kwargs)
        return []

    monkeypatch.setattr(cli, "fetch_drive", fake_fetch, raising=False)
    token = tmp_path / "token.json"
    write_token(token, '{"token":"access"}')
    base = ["--project", "work", "--no-cache", "google-drive", "--token", str(token)]
    assert cli.main([*base, "--permission-acl"]) == 0
    assert captured["permission_acl"] is True
    assert cli.main(base) == 0
    assert captured["permission_acl"] is False


def test_revoked_sharing_applies_even_when_the_changed_file_cannot_be_downloaded(
    tmp_path: Path, monkeypatch: Any
) -> None:
    monkeypatch.setattr(google.time, "sleep", lambda _seconds: None)
    token = tmp_path / "token.json"
    write_token(token, '{"token":"access"}')
    owner = {"type": "user", "role": "owner", "emailAddress": "alice@example.test"}
    anyone = {"type": "anyone", "role": "reader"}
    revoked = False

    def handler(request: httpx.Request) -> httpx.Response:
        path = request.url.path
        if path.endswith("/startPageToken"):
            return response({"startPageToken": "1"}, request=request)
        if path.endswith("/changes"):
            changed = _file("plan", "2026-07-30T12:00:00Z", permissions=[owner])
            return response(
                {"changes": [{"fileId": "plan", "file": changed}], "newStartPageToken": "2"},
                request=request,
            )
        if path == "/drive/v3/files":
            return response({"files": [_file("plan", permissions=[owner, anyone])]})
        if revoked:
            return httpx.Response(503, request=request)
        return httpx.Response(200, text="the plan", request=request)

    with httpx.Client(transport=httpx.MockTransport(handler)) as client:

        def sync() -> list[Any]:
            return list(
                fetch_drive(token, "work", client=client, cache_dir=tmp_path, permission_acl=True)
            )

        assert "google-drive:anyone" in sync()[0].acl
        revoked = True
        (document,) = sync()
    assert document.content == "the plan"
    assert document.acl == ("google-drive:user:alice@example.test",)
    assert document.updated_at.day == 29, "the old text keeps the date it came from"
