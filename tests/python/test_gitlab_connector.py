from __future__ import annotations

import hashlib
from collections.abc import Callable
from typing import Any

import httpx
import pytest

from cortana.connectors import gitlab, gitlab_activity

COMMIT = "a" * 40


@pytest.fixture(autouse=True)
def _token(monkeypatch: pytest.MonkeyPatch) -> None:
    monkeypatch.setenv("GITLAB_TOKEN", "secret")


def _client(handler: Callable[[httpx.Request], httpx.Response]) -> httpx.Client:
    return httpx.Client(transport=httpx.MockTransport(handler))


def test_gitlab_skips_an_empty_project_that_names_a_default_branch() -> None:
    # GitLab reports the branch name an empty project will get.
    raw = b"hello\n"
    sha = hashlib.sha1(f"blob {len(raw)}\0".encode() + raw, usedforsecurity=False).hexdigest()
    routes: dict[str, Any] = {
        "/projects/acme%2Fnew": {"id": 1, "default_branch": "main", "empty_repo": True},
        "/projects/acme%2Fdocs": {"id": 2, "default_branch": "main", "empty_repo": False},
        "/projects/2/repository/branches/main": {"name": "main", "commit": {"id": COMMIT}},
        "/projects/2/repository/tree": [
            {"type": "blob", "path": "README.md", "mode": "100644", "id": sha}
        ],
    }

    def handler(request: httpx.Request) -> httpx.Response:
        path = request.url.raw_path.decode().partition("?")[0].removeprefix("/api/v4")
        if path == f"/projects/2/repository/blobs/{sha}/raw":
            return httpx.Response(200, content=raw)
        return httpx.Response(200, json=routes[path]) if path in routes else httpx.Response(404)

    documents = list(gitlab.fetch(["acme/new", "acme/docs"], "work", client=_client(handler)))
    assert [document.source_id for document in documents] == ["2:main:README.md"]


def test_gitlab_activity_survives_an_edit_while_it_reads(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    monkeypatch.setattr(gitlab_activity, "_PAGE_SIZE", 2)
    issues = {
        iid: {
            "iid": iid,
            "title": f"Issue {iid}",
            "state": "opened",
            "created_at": f"2026-01-0{iid}T00:00:00Z",
            "updated_at": f"2026-01-0{iid}T00:00:00Z",
        }
        for iid in range(1, 6)
    }
    edited = False

    def page(request: httpx.Request, rows: list[dict[str, Any]]) -> httpx.Response:
        # GitLab sorts by the requested field, newest first unless told otherwise.
        params = request.url.params
        rows = sorted(
            rows,
            key=lambda row: row[params.get("order_by", "created_at")],
            reverse=params.get("sort", "desc") == "desc",
        )
        number, size = int(params["page"]), int(params["per_page"])
        return httpx.Response(200, json=rows[(number - 1) * size : number * size])

    def handler(request: httpx.Request) -> httpx.Response:
        nonlocal edited
        path = request.url.path.removeprefix("/api/v4")
        if path == "/projects/7/issues":
            reply = page(request, list(issues.values()))
            if not edited:
                # Someone comments on the oldest issue during a long read.
                edited = True
                issues[1]["updated_at"] = "2026-02-01T00:00:00Z"
            return reply
        if path.startswith("/projects/7/"):
            return httpx.Response(200, json=[])
        return httpx.Response(200, json={"id": 7})

    documents = list(gitlab_activity.fetch(["acme/docs"], "work", client=_client(handler)))
    assert sorted(document.title for document in documents) == [
        f"Issue {iid}" for iid in range(1, 6)
    ]
