from __future__ import annotations

import base64
import hashlib

import httpx
import pytest

from cortana.connectors import github


def test_github_fetch_requests_recursive_tree_for_nested_files(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    monkeypatch.setenv("GITHUB_TEST_TOKEN", "secret")

    sha = hashlib.sha1(b"blob 4\0code", usedforsecurity=False).hexdigest()

    def handler(request: httpx.Request) -> httpx.Response:
        if request.url.path == "/repos/acme/project":
            return httpx.Response(200, json={"default_branch": "main"}, request=request)
        if request.url.path == "/repos/acme/project/git/trees/main":
            tree = [{"type": "tree", "path": "src", "sha": "tree"}]
            if request.url.params.get("recursive") == "1":
                tree.append({"type": "blob", "path": "src/main.py", "sha": sha, "size": 4})
            return httpx.Response(200, json={"tree": tree, "truncated": False}, request=request)
        if request.url.path == f"/repos/acme/project/git/blobs/{sha}":
            return httpx.Response(
                200,
                json={"encoding": "base64", "content": base64.b64encode(b"code").decode()},
                request=request,
            )
        raise AssertionError(f"unexpected request: {request.url}")

    with httpx.Client(
        base_url="https://api.github.com", transport=httpx.MockTransport(handler)
    ) as client:
        documents = list(
            github.fetch(["acme/project"], "work", token_env="GITHUB_TEST_TOKEN", client=client)
        )

    assert [document.metadata["path"] for document in documents] == ["src/main.py"]
