"""Cross-language characterization of GitHub identities and sync reconciliation.

Set CORTANA_IDENTITY_TEST_BINARY to use a freshly built Cortana binary; otherwise build it
with Cargo when the Rust toolchain is available.
"""

from __future__ import annotations

import base64
import dataclasses
import hashlib
import io
import json
import os
import shutil
import sqlite3
import subprocess
import sys
from pathlib import Path

import httpx
import pytest

from cortana.connectors import github
from cortana.connectors.model import Document, emit

pytestmark = pytest.mark.integration


@pytest.fixture(scope="session")
def binary() -> Path:
    value = os.environ.get("CORTANA_IDENTITY_TEST_BINARY")
    if not value:
        cargo = shutil.which("cargo")
        if not cargo:
            pytest.skip("Cargo is unavailable and CORTANA_IDENTITY_TEST_BINARY is not set")
        root = Path(__file__).resolve().parents[1]
        subprocess.run([cargo, "build", "--locked", "--bin", "cortana"], cwd=root, check=True)
        metadata = subprocess.run(
            [cargo, "metadata", "--locked", "--no-deps", "--format-version", "1"],
            cwd=root,
            capture_output=True,
            text=True,
            check=True,
        )
        executable = "cortana.exe" if os.name == "nt" else "cortana"
        value = str(Path(json.loads(metadata.stdout)["target_directory"]) / "debug" / executable)
    path = Path(value)
    if not path.is_file():
        pytest.fail(f"CORTANA_IDENTITY_TEST_BINARY does not exist: {path}")
    return path


def blob_sha(raw: bytes) -> str:
    return hashlib.sha1(f"blob {len(raw)}\0".encode() + raw, usedforsecurity=False).hexdigest()


def github_document(path: str, content: str) -> Document:
    sha = blob_sha(content.encode())

    def handler(request: httpx.Request) -> httpx.Response:
        if request.url.path == "/repos/acme/project":
            payload = {"default_branch": "main", "pushed_at": "2026-08-01T12:00:00Z"}
        elif request.url.path == "/repos/acme/project/git/trees/main":
            payload = {
                "truncated": False,
                "tree": [{"type": "blob", "path": path, "sha": sha, "size": len(content.encode())}],
            }
        elif request.url.path == f"/repos/acme/project/git/blobs/{sha}":
            payload = {"encoding": "base64", "content": base64.b64encode(content.encode()).decode()}
        else:
            raise AssertionError(f"unexpected request: {request.url}")
        return httpx.Response(200, json=payload, request=request)

    with httpx.Client(
        base_url="https://api.github.com", transport=httpx.MockTransport(handler)
    ) as client:
        return next(
            iter(
                github.fetch(
                    ["acme/project"], "demo", token_env="GITHUB_IDENTITY_TEST_TOKEN", client=client
                )
            )
        )


def configure(tmp_path: Path) -> tuple[Path, Path, Path]:
    data = tmp_path / "data"
    config = tmp_path / "config.toml"
    snapshot = tmp_path / "snapshot.jsonl"
    script = "import pathlib,sys; sys.stdout.buffer.write(pathlib.Path(sys.argv[1]).read_bytes())"
    config.write_text(
        f"data_dir = {json.dumps(str(data))}\n[embedding]\ndimension = 1024\n"
        '[[sources]]\nname = "github-demo"\nkind = "external"\nproject = "demo"\n'
        f'command = [{json.dumps(sys.executable)}, "-c", {json.dumps(script)}, '
        f"{json.dumps(str(snapshot))}]\n",
        encoding="utf-8",
    )
    return data, config, snapshot


def sync(
    binary: Path,
    config: Path,
    snapshot: Path,
    document: Document | list[Document],
    *,
    partial: bool = False,
) -> str:
    output = io.StringIO()
    documents = document if isinstance(document, list) else [document]
    assert emit(documents, output) == len(documents)
    snapshot.write_text(output.getvalue(), encoding="utf-8")
    command = [str(binary), "--offline", "--config", str(config), "sync", "--source", "github-demo"]
    if partial:
        command.append("--no-reconcile")
    result = subprocess.run(command, capture_output=True, text=True, check=False)
    assert result.returncode == 0, result.stderr
    return result.stdout


def rows(data: Path) -> list[tuple[str, str, str, str]]:
    with sqlite3.connect(data / "cortana.sqlite3") as connection:
        return connection.execute(
            "SELECT source_id, id, content, metadata_json FROM documents WHERE source='github-demo' ORDER BY source_id"
        ).fetchall()


@pytest.mark.parametrize("failure", ["duplicate", "blob_mismatch"])
def test_incomplete_github_snapshot_preserves_index(
    binary: Path, tmp_path: Path, monkeypatch: pytest.MonkeyPatch, failure: str
) -> None:
    monkeypatch.setenv("GITHUB_IDENTITY_TEST_TOKEN", "synthetic")
    data = tmp_path / "data"
    config = tmp_path / "config.toml"
    tree_file = tmp_path / "tree.json"
    script = tmp_path / "connector.py"
    script.write_text(
        """import json, pathlib, sys
import httpx
from cortana.connectors import github
from cortana.connectors.model import emit
tree = json.loads(pathlib.Path(sys.argv[1]).read_text())
def handler(request):
    if '/git/trees/' in request.url.path:
        payload = {'truncated': False, 'tree': tree}
    elif '/git/blobs/' in request.url.path:
        payload = {'encoding': 'base64', 'content': 'dGV4dA=='}
    else:
        payload = {'default_branch': 'main'}
    return httpx.Response(200, json=payload, request=request)
with httpx.Client(base_url='https://api.github.com', transport=httpx.MockTransport(handler)) as client:
    emit(github.fetch(['acme/project'], 'demo', token_env='GITHUB_IDENTITY_TEST_TOKEN', client=client), sys.stdout)
""",
        encoding="utf-8",
    )
    config.write_text(
        f"data_dir = {json.dumps(str(data))}\n[embedding]\ndimension = 1024\n"
        '[[sources]]\nname = "github-demo"\nkind = "external"\nproject = "demo"\n'
        f"command = [{json.dumps(sys.executable)}, {json.dumps(str(script))}, "
        f"{json.dumps(str(tree_file))}]\n",
        encoding="utf-8",
    )
    command = [str(binary), "--offline", "--config", str(config), "sync", "--source", "github-demo"]
    tree_file.write_text(
        json.dumps([{"type": "blob", "path": "one.py", "sha": blob_sha(b"text"), "size": 4}])
    )
    result = subprocess.run(command, capture_output=True, text=True, check=False)
    assert result.returncode == 0, result.stderr
    original = rows(data)
    assert [(row[0], row[2]) for row in original] == [
        (f"acme/project:one.py:{blob_sha(b'text')}", "text")
    ]
    bad_tree = (
        [
            {"type": "blob", "path": "one.py", "sha": blob_sha(b"text"), "size": 4},
            {"type": "blob", "path": "one.py", "sha": "other", "size": 4},
        ]
        if failure == "duplicate"
        else [{"type": "blob", "path": "one.py", "sha": blob_sha(b"safe"), "size": 4}]
    )
    tree_file.write_text(json.dumps(bad_tree))
    result = subprocess.run(command, capture_output=True, text=True, check=False)
    assert result.returncode != 0
    assert (
        "duplicate path" if failure == "duplicate" else "identity does not match"
    ) in result.stderr
    assert rows(data) == original


def test_binary_replacement_is_removed_from_a_complete_text_snapshot(
    binary: Path, tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    monkeypatch.setenv("GITHUB_IDENTITY_TEST_TOKEN", "test-token")
    data, config, snapshot = configure(tmp_path)
    original = github_document("one.py", "original")
    sync(binary, config, snapshot, original)

    def handler(request: httpx.Request) -> httpx.Response:
        if request.url.path == "/repos/acme/project":
            payload = {"default_branch": "main"}
        elif request.url.path.endswith("/git/trees/main"):
            payload = {
                "truncated": False,
                "tree": [
                    {"type": "blob", "path": "one.py", "sha": blob_sha(b"\xff\x00"), "size": 2},
                    {"type": "blob", "path": "two.py", "sha": blob_sha(b"text"), "size": 4},
                ],
            }
        else:
            raw = b"\xff\x00" if request.url.path.endswith("/" + blob_sha(b"\xff\x00")) else b"text"
            payload = {"encoding": "base64", "content": base64.b64encode(raw).decode()}
        return httpx.Response(200, json=payload, request=request)

    with httpx.Client(
        base_url="https://api.github.com", transport=httpx.MockTransport(handler)
    ) as client:
        documents = list(
            github.fetch(
                ["acme/project"], "demo", token_env="GITHUB_IDENTITY_TEST_TOKEN", client=client
            )
        )
    assert len(documents) == 1
    assert "deleted=1" in sync(binary, config, snapshot, documents)
    assert [row[0] for row in rows(data)] == [f"acme/project:two.py:{blob_sha(b'text')}"]


@pytest.mark.parametrize("path,content", [("one.py", "changed"), ("renamed.py", "original")])
def test_github_changed_snapshot_keeps_old_identity_until_full_reconciliation(
    binary: Path, tmp_path: Path, monkeypatch: pytest.MonkeyPatch, path: str, content: str
) -> None:
    monkeypatch.setenv("GITHUB_IDENTITY_TEST_TOKEN", "test-token")
    data, config, snapshot = configure(tmp_path)
    original = github_document("one.py", "original")
    changed = github_document(path, content)
    sha = blob_sha(content.encode())
    assert original.source_id == f"acme/project:one.py:{blob_sha(b'original')}"
    assert changed.source_id == f"acme/project:{path}:{sha}"
    assert changed.metadata["blob_sha"] == sha
    sync(binary, config, snapshot, original)
    old_id = rows(data)[0][1]

    assert "deleted=0" in sync(binary, config, snapshot, changed, partial=True)
    partial = rows(data)
    assert {row[0] for row in partial} == {original.source_id, changed.source_id}
    assert len({row[1] for row in partial}) == 2
    assert "deleted=1" in sync(binary, config, snapshot, changed)
    final = rows(data)
    assert len(final) == 1 and final[0][0] == changed.source_id
    assert final[0][1] != old_id
    with sqlite3.connect(data / "cortana.sqlite3") as connection:
        assert (
            connection.execute(
                "SELECT COUNT(*) FROM chunks WHERE document_id = ?", (old_id,)
            ).fetchone()[0]
            == 0
        )


def test_naively_removing_sha_changes_existing_document_identity(
    binary: Path, tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    monkeypatch.setenv("GITHUB_IDENTITY_TEST_TOKEN", "test-token")
    data, config, snapshot = configure(tmp_path)
    original = github_document("one.py", "original")
    hypothetical = dataclasses.replace(original, source_id="acme/project:one.py")
    sync(binary, config, snapshot, original)
    old_id = rows(data)[0][1]
    sync(binary, config, snapshot, hypothetical, partial=True)
    assert {row[0] for row in rows(data)} == {original.source_id, hypothetical.source_id}
    assert "deleted=1" in sync(binary, config, snapshot, hypothetical)
    remaining = rows(data)
    assert len(remaining) == 1 and remaining[0][0] == hypothetical.source_id
    assert remaining[0][1] != old_id


def test_naive_identity_change_collapses_multiple_existing_versions(
    binary: Path, tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    monkeypatch.setenv("GITHUB_IDENTITY_TEST_TOKEN", "test-token")
    data, config, snapshot = configure(tmp_path)
    first = github_document("one.py", "original")
    second = github_document("one.py", "changed")
    sync(binary, config, snapshot, first)
    sync(binary, config, snapshot, second, partial=True)
    old_ids = {row[1] for row in rows(data)}
    assert len(old_ids) == 2

    hypothetical = dataclasses.replace(second, source_id="acme/project:one.py")
    assert "deleted=2" in sync(binary, config, snapshot, hypothetical)
    remaining = rows(data)
    assert len(remaining) == 1 and remaining[0][0] == hypothetical.source_id
    assert remaining[0][1] not in old_ids
