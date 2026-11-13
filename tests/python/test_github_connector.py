from __future__ import annotations

import base64
import hashlib
import json
import os
import stat
import time
from pathlib import Path

import httpx
import pytest

from cortana.connectors import github


def _sha(raw: bytes) -> str:
    return hashlib.sha1(f"blob {len(raw)}\0".encode() + raw, usedforsecurity=False).hexdigest()


def _response(request: httpx.Request, payload: object, status: int = 200) -> httpx.Response:
    return httpx.Response(status, json=payload, request=request)


def _client(handler):
    return httpx.Client(
        base_url="https://api.github.com",
        transport=httpx.MockTransport(handler),
    )


def test_github_retry_after_http_dates_keep_existing_bounds(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    monkeypatch.setattr("cortana.connectors.http.time.time", lambda: 1445412480.0)
    request = httpx.Request("GET", "https://api.github.test")
    for header, expected in [
        ("30", 30.0),
        ("Wed, 21 Oct 2015 07:28:20 GMT", 20.0),
        ("Wed, 21 Oct 2015 07:30:00 GMT", None),
        ("Wed, 21 Oct 2015 07:27:59 GMT", 0.1),
        ("invalid", 0.5),
        ("nan", 0.5),
        ("9" * 400, None),
    ]:
        response = httpx.Response(429, headers={"retry-after": header}, request=request)
        assert github._retry_after(response, 0) == expected


@pytest.mark.parametrize("header", ["31", "Wed, 21 Oct 2015 07:30:00 GMT", "9" * 400])
def test_github_stops_when_server_retry_exceeds_budget(
    monkeypatch: pytest.MonkeyPatch, header: str
) -> None:
    calls = 0
    sleeps: list[float] = []

    def handler(request: httpx.Request) -> httpx.Response:
        nonlocal calls
        calls += 1
        return httpx.Response(429, headers={"retry-after": header}, request=request)

    monkeypatch.setattr("cortana.connectors.http.time.time", lambda: 1445412480.0)
    monkeypatch.setattr(github.time, "sleep", sleeps.append)
    with (
        _client(handler) as client,
        pytest.raises(RuntimeError, match=r"GitHub API request failed \(429: rate limited\)"),
    ):
        github._get_json(client, "/rate-limited", "test-token")
    assert calls == 1
    assert sleeps == []


def test_github_fetches_only_selected_text_blobs(monkeypatch: pytest.MonkeyPatch) -> None:
    monkeypatch.setenv("GITHUB_TEST_TOKEN", "secret")
    blob = base64.b64encode(b"print('hello')\n").decode()
    sha = _sha(b"print('hello')\n")

    def handler(request: httpx.Request) -> httpx.Response:
        if request.url.path == "/repos/acme/project":
            return _response(
                request,
                {"default_branch": "main", "pushed_at": "2026-08-01T12:00:00Z"},
            )
        if request.url.path.endswith("/git/trees/main"):
            return _response(
                request,
                {
                    "truncated": False,
                    "tree": [
                        {
                            "type": "blob",
                            "path": "src/main.py",
                            "sha": _sha(b"print('hello')\n"),
                            "size": len(b"print('hello')\n"),
                        },
                        {"type": "blob", "path": "target/generated.rs", "sha": "skip", "size": 10},
                        {"type": "tree", "path": "src", "sha": "tree"},
                    ],
                },
            )
        if request.url.path.endswith(f"/git/blobs/{sha}"):
            return _response(request, {"encoding": "base64", "content": blob})
        raise AssertionError(f"unexpected GitHub request: {request.url}")

    documents = list(
        github.fetch(
            ["acme/project"],
            "work",
            token_env="GITHUB_TEST_TOKEN",
            client=_client(handler),
        )
    )

    assert len(documents) == 1
    assert documents[0].source == "github"
    assert documents[0].source_id == f"acme/project:src/main.py:{sha}"
    assert documents[0].project == "work"
    assert documents[0].metadata["repository"] == "acme/project"
    assert documents[0].uri == "https://github.com/acme/project/blob/main/src/main.py"


def test_github_accepts_line_wrapped_base64() -> None:
    assert (
        github._decode_blob(
            {"encoding": "base64", "content": "dGV4\r\ndA==\n"},
            "acme/project",
            "file.py",
            4,
            _sha(b"text"),
        )
        == "text"
    )


@pytest.mark.parametrize("kind", ["blob", "tree", "commit"])
def test_github_rejects_duplicate_paths_across_entry_types(
    monkeypatch: pytest.MonkeyPatch, kind: str
) -> None:
    monkeypatch.setenv("GITHUB_TEST_TOKEN", "secret")

    def handler(request: httpx.Request) -> httpx.Response:
        if request.url.path == "/repos/acme/project":
            return _response(request, {"default_branch": "main"})
        if request.url.path.endswith("/git/trees/main"):
            return _response(
                request,
                {
                    "truncated": False,
                    "tree": [
                        {"type": "blob", "path": "file.py", "sha": _sha(b"text"), "size": 4},
                        {"type": kind, "path": "file.py", "sha": "two", "size": 4},
                    ],
                },
            )
        return _response(request, {"encoding": "base64", "content": "dGV4dA=="})

    with pytest.raises(RuntimeError, match="duplicate path"):
        list(
            github.fetch(
                ["acme/project"], "work", token_env="GITHUB_TEST_TOKEN", client=_client(handler)
            )
        )


def test_github_allows_same_path_in_different_repositories(monkeypatch: pytest.MonkeyPatch) -> None:
    monkeypatch.setenv("GITHUB_TEST_TOKEN", "secret")

    def handler(request: httpx.Request) -> httpx.Response:
        if "/git/trees/" in request.url.path:
            return _response(
                request,
                {
                    "truncated": False,
                    "tree": [
                        {"type": "blob", "path": "file.py", "sha": _sha(b"text"), "size": 4},
                    ],
                },
            )
        if "/git/blobs/" in request.url.path:
            return _response(request, {"encoding": "base64", "content": "dGV4dA=="})
        return _response(request, {"default_branch": "main"})

    documents = list(
        github.fetch(
            ["acme/one", "acme/two"], "work", token_env="GITHUB_TEST_TOKEN", client=_client(handler)
        )
    )
    assert [document.source_id for document in documents] == [
        f"acme/one:file.py:{_sha(b'text')}",
        f"acme/two:file.py:{_sha(b'text')}",
    ]


@pytest.mark.parametrize("binary", [b"\xff\xfe", b"text\x00binary"])
def test_github_skips_binary_files_and_continues_snapshot(
    monkeypatch: pytest.MonkeyPatch, binary: bytes
) -> None:
    monkeypatch.setenv("GITHUB_TEST_TOKEN", "secret")
    text_sha = _sha(b"usable text\n")
    blobs = {_sha(binary): binary, text_sha: b"usable text\n"}

    def handler(request: httpx.Request) -> httpx.Response:
        if request.url.path == "/repos/acme/project":
            return _response(request, {"default_branch": "main"})
        if request.url.path.endswith("/git/trees/main"):
            return _response(
                request,
                {
                    "truncated": False,
                    "tree": [
                        {
                            "type": "blob",
                            "path": f"{'binary' if content == binary else 'text'}.py",
                            "sha": sha,
                            "size": len(content),
                        }
                        for sha, content in blobs.items()
                    ],
                },
            )
        sha = request.url.path.rsplit("/", 1)[-1]
        return _response(
            request, {"encoding": "base64", "content": base64.b64encode(blobs[sha]).decode()}
        )

    documents = list(
        github.fetch(
            ["acme/project"], "work", token_env="GITHUB_TEST_TOKEN", client=_client(handler)
        )
    )
    assert [document.source_id for document in documents] == [f"acme/project:text.py:{text_sha}"]


@pytest.mark.parametrize("encoded", ["dGV4dA==!", "dGV4", "!!!!"])
def test_github_rejects_malformed_or_incomplete_blob_payloads(
    monkeypatch: pytest.MonkeyPatch, encoded: str
) -> None:
    monkeypatch.setenv("GITHUB_TEST_TOKEN", "secret")

    def handler(request: httpx.Request) -> httpx.Response:
        if request.url.path == "/repos/acme/project":
            return _response(request, {"default_branch": "main"})
        if request.url.path.endswith("/git/trees/main"):
            return _response(
                request,
                {
                    "truncated": False,
                    "tree": [{"type": "blob", "path": "file.py", "sha": _sha(b"text"), "size": 4}],
                },
            )
        return _response(request, {"encoding": "base64", "content": encoded})

    with pytest.raises(RuntimeError, match="GitHub blob"):
        list(
            github.fetch(
                ["acme/project"], "work", token_env="GITHUB_TEST_TOKEN", client=_client(handler)
            )
        )


@pytest.mark.parametrize(
    "entry",
    [
        None,
        {},
        {"type": "blob", "sha": "abc", "size": 1},
        {"type": "blob", "path": "one.py", "size": 1},
        {"type": "blob", "path": "one.py", "sha": "abc"},
    ],
)
def test_github_rejects_incomplete_tree_entries(
    monkeypatch: pytest.MonkeyPatch, entry: object
) -> None:
    monkeypatch.setenv("GITHUB_TEST_TOKEN", "secret")

    def handler(request: httpx.Request) -> httpx.Response:
        if request.url.path == "/repos/acme/project":
            return _response(request, {"default_branch": "main"})
        return _response(request, {"truncated": False, "tree": [entry]})

    with pytest.raises(RuntimeError, match="GitHub repository tree"):
        list(
            github.fetch(
                ["acme/project"], "work", token_env="GITHUB_TEST_TOKEN", client=_client(handler)
            )
        )


def test_github_reads_owner_only_access_token_file(tmp_path: Path) -> None:
    token_path = tmp_path / "github-token.json"
    token_path.write_text(json.dumps({"access_token": "secret", "token_type": "bearer"}))
    if os.name == "posix":
        token_path.chmod(stat.S_IRUSR | stat.S_IWUSR)

    def handler(request: httpx.Request) -> httpx.Response:
        assert request.headers["authorization"] == "Bearer secret"
        if request.url.path == "/repos/acme/project":
            return _response(request, {"default_branch": "main"})
        if request.url.path.endswith("/git/trees/main"):
            return _response(request, {"truncated": False, "tree": []})
        raise AssertionError(request.url)

    assert (
        list(github.fetch(["acme/project"], "work", token_path=token_path, client=_client(handler)))
        == []
    )


@pytest.mark.parametrize("token", ["secret\x7fvalue", "secret\u0085value"])
def test_github_rejects_control_characters_in_environment_token(
    monkeypatch: pytest.MonkeyPatch, token: str
) -> None:
    monkeypatch.setenv("GITHUB_TEST_TOKEN", token)

    with pytest.raises(RuntimeError, match="environment value is invalid"):
        github._access_token(None, "GITHUB_TEST_TOKEN")


def test_github_rejects_nul_in_access_token_file(tmp_path: Path) -> None:
    token_path = tmp_path / "github-token.json"
    token_path.write_text(json.dumps({"access_token": "secret\x00value"}))
    if os.name == "posix":
        token_path.chmod(stat.S_IRUSR | stat.S_IWUSR)

    with pytest.raises(RuntimeError, match="file contains an invalid access token"):
        github._access_token(token_path, "GITHUB_TEST_TOKEN")


def test_github_rejects_truncated_trees(monkeypatch: pytest.MonkeyPatch) -> None:
    monkeypatch.setenv("GITHUB_TEST_TOKEN", "secret")

    def handler(request: httpx.Request) -> httpx.Response:
        if request.url.path == "/repos/acme/project":
            return _response(request, {"default_branch": "main"})
        return _response(request, {"truncated": True, "tree": []})

    with pytest.raises(RuntimeError, match="tree is truncated"):
        list(
            github.fetch(
                ["acme/project"],
                "work",
                token_env="GITHUB_TEST_TOKEN",
                client=_client(handler),
            )
        )


@pytest.mark.parametrize("marker", [None, "missing", "false", 0, 1])
def test_github_requires_explicit_complete_tree_flag(
    monkeypatch: pytest.MonkeyPatch, marker: object
) -> None:
    monkeypatch.setenv("GITHUB_TEST_TOKEN", "secret")

    def handler(request: httpx.Request) -> httpx.Response:
        if request.url.path == "/repos/acme/project":
            return _response(request, {"default_branch": "main"})
        payload: dict[str, object] = {"tree": []}
        if marker != "missing":
            payload["truncated"] = marker
        return _response(request, payload)

    with pytest.raises(RuntimeError, match="tree"):
        list(
            github.fetch(
                ["acme/project"], "work", token_env="GITHUB_TEST_TOKEN", client=_client(handler)
            )
        )


def test_github_bounds_documents_before_fetching_later_repositories(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    monkeypatch.setenv("GITHUB_TEST_TOKEN", "secret")
    requests: list[str] = []
    blob = base64.b64encode(b"one\n").decode()
    sha = _sha(b"one\n")

    def handler(request: httpx.Request) -> httpx.Response:
        requests.append(request.url.path)
        if request.url.path.endswith("/git/trees/main"):
            return _response(
                request,
                {
                    "truncated": False,
                    "tree": [{"type": "blob", "path": "one.py", "sha": _sha(b"one\n"), "size": 4}],
                },
            )
        if request.url.path.endswith(f"/git/blobs/{sha}"):
            return _response(request, {"encoding": "base64", "content": blob})
        if request.url.path.startswith("/repos/"):
            return _response(request, {"default_branch": "main"})
        raise AssertionError(request.url)

    documents = list(
        github.fetch(
            ["acme/one", "acme/two"],
            "work",
            token_env="GITHUB_TEST_TOKEN",
            max_documents=1,
            client=_client(handler),
        )
    )

    assert len(documents) == 1
    assert not any(path == "/repos/acme/two" for path in requests)


@pytest.mark.parametrize("value", ["acme", "acme/project/path", "https://github.com/acme/project"])
def test_github_requires_owner_repository_identifier(
    monkeypatch: pytest.MonkeyPatch, value: str
) -> None:
    monkeypatch.setenv("GITHUB_TEST_TOKEN", "secret")
    with pytest.raises(RuntimeError, match="owner/name"):
        list(
            github.fetch(
                [value], "work", token_env="GITHUB_TEST_TOKEN", client=_client(lambda *_: None)
            )
        )


@pytest.mark.parametrize("raw", [b"", b"text", b"\x00\xff"])
def test_blob_identity_accepts_valid_content(raw: bytes) -> None:
    payload = {"encoding": "base64", "content": base64.b64encode(raw).decode()}
    result = github._decode_blob(payload, "acme/project", "file.py", len(raw), _sha(raw))
    assert result == (None if b"\x00" in raw else raw.decode())


@pytest.mark.parametrize("returned", [b"evil", b"\x00\xffxx", b"\xff\xfexx"])
def test_blob_identity_rejects_same_size_mismatch_before_binary_filter(returned: bytes) -> None:
    payload = {"encoding": "base64", "content": base64.b64encode(returned).decode()}
    with pytest.raises(RuntimeError, match="identity does not match"):
        github._decode_blob(payload, "acme/project", "file.py", 4, _sha(b"safe"))


@pytest.mark.parametrize("bad_sha", ["abc", "A" * 40, "g" * 40, "0" * 64])
def test_github_rejects_unsupported_blob_identifiers(
    monkeypatch: pytest.MonkeyPatch, bad_sha: str
) -> None:
    monkeypatch.setenv("GITHUB_TEST_TOKEN", "synthetic")

    def handler(request: httpx.Request) -> httpx.Response:
        if request.url.path.endswith("/git/trees/main"):
            return _response(
                request,
                {
                    "truncated": False,
                    "tree": [{"type": "blob", "path": "file.py", "sha": bad_sha, "size": 4}],
                },
            )
        assert "/git/blobs/" not in request.url.path
        return _response(request, {"default_branch": "main"})

    with pytest.raises(RuntimeError, match="invalid blob metadata"):
        list(
            github.fetch(
                ["acme/project"], "work", token_env="GITHUB_TEST_TOKEN", client=_client(handler)
            )
        )


def test_github_does_not_fetch_oversized_blob(monkeypatch: pytest.MonkeyPatch) -> None:
    monkeypatch.setenv("GITHUB_TEST_TOKEN", "synthetic")

    def handler(request: httpx.Request) -> httpx.Response:
        if request.url.path.endswith("/git/trees/main"):
            return _response(
                request,
                {
                    "truncated": False,
                    "tree": [
                        {
                            "type": "blob",
                            "path": "file.py",
                            "sha": "0" * 40,
                            "size": github.MAX_BLOB_BYTES + 1,
                        }
                    ],
                },
            )
        assert "/git/blobs/" not in request.url.path
        return _response(request, {"default_branch": "main"})

    assert (
        list(
            github.fetch(
                ["acme/project"], "work", token_env="GITHUB_TEST_TOKEN", client=_client(handler)
            )
        )
        == []
    )


def test_github_fetch_validates_known_git_blob_vector(monkeypatch: pytest.MonkeyPatch) -> None:
    monkeypatch.setenv("GITHUB_TEST_TOKEN", "synthetic")
    sha = "ce013625030ba8dba906f756967f9e9ca394464a"

    def handler(request: httpx.Request) -> httpx.Response:
        if request.url.path.endswith("/git/trees/main"):
            return _response(
                request,
                {
                    "truncated": False,
                    "tree": [{"type": "blob", "path": "hello.py", "sha": sha, "size": 6}],
                },
            )
        if request.url.path.endswith(f"/git/blobs/{sha}"):
            return _response(request, {"encoding": "base64", "content": "aGVsbG8K"})
        return _response(request, {"default_branch": "main"})

    docs = list(
        github.fetch(
            ["acme/project"], "work", token_env="GITHUB_TEST_TOKEN", client=_client(handler)
        )
    )
    assert [(doc.source_id, doc.content) for doc in docs] == [
        (f"acme/project:hello.py:{sha}", "hello\n")
    ]


@pytest.mark.parametrize("primary_limit", [True, False])
def test_github_retries_rate_limited_403(
    monkeypatch: pytest.MonkeyPatch, primary_limit: bool
) -> None:
    calls = 0
    sleeps: list[float] = []
    headers = (
        {"x-ratelimit-remaining": "0", "x-ratelimit-reset": str(int(time.time()) + 5)}
        if primary_limit
        else {"retry-after": "5"}
    )

    def handler(request: httpx.Request) -> httpx.Response:
        nonlocal calls
        calls += 1
        assert request.headers["authorization"] == "Bearer test-token"
        if calls == 1:
            return httpx.Response(403, headers=headers, json={}, request=request)
        return _response(request, {"ok": True})

    monkeypatch.setattr(github.time, "sleep", sleeps.append)
    with _client(handler) as client:
        assert github._get_json(client, "/limited", "test-token") == {"ok": True}
    assert calls == 2
    [delay] = sleeps
    assert 3.0 <= delay <= 5.0


def test_github_does_not_retry_permission_403_or_wait_out_long_reset(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    sleeps: list[float] = []
    monkeypatch.setattr(github.time, "sleep", sleeps.append)

    def forbidden(request: httpx.Request) -> httpx.Response:
        return httpx.Response(
            403, headers={"x-ratelimit-remaining": "4999"}, json={}, request=request
        )

    with (
        _client(forbidden) as client,
        pytest.raises(RuntimeError, match=r"GitHub API request failed \(403\)$"),
    ):
        github._get_json(client, "/private", "test-token")

    def exhausted(request: httpx.Request) -> httpx.Response:
        reset = str(int(time.time()) + 3600)
        headers = {"x-ratelimit-remaining": "0", "x-ratelimit-reset": reset}
        return httpx.Response(403, headers=headers, json={}, request=request)

    with (
        _client(exhausted) as client,
        pytest.raises(RuntimeError, match=r"GitHub API request failed \(403: rate limited\)"),
    ):
        github._get_json(client, "/limited", "test-token")
    assert sleeps == []
