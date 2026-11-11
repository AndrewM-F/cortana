from __future__ import annotations

import json
import subprocess

import pytest

from cortana.connectors import apple_notes


def test_apple_notes_normalizes_jxa_rows(monkeypatch: pytest.MonkeyPatch) -> None:
    completed = subprocess.CompletedProcess(
        args=[],
        returncode=0,
        stdout=json.dumps(
            [
                {
                    "id": "x-coredata://note/1",
                    "name": "Plan",
                    "body": "Ship Cortana",
                    "modified": "2026-07-29T10:00:00.000Z",
                    "account": "iCloud",
                    "folder": "Notes",
                },
                {
                    "id": "x-coredata://note/2",
                    "name": "Blank",
                    "body": " ",
                    "modified": "2026-07-29T10:00:00.000Z",
                },
            ]
        ),
        stderr="",
    )
    monkeypatch.setattr(apple_notes, "_run_export", lambda *_args, **_kwargs: completed)

    documents = list(apple_notes.fetch(project="personal"))

    assert len(documents) == 1
    assert documents[0].source_id == "x-coredata://note/1"
    assert documents[0].uri == "notes://showNote?identifier=x-coredata%3A%2F%2Fnote%2F1"
    assert documents[0].metadata == {"account": "iCloud", "folder": "Notes"}


def test_apple_notes_honors_document_cap(monkeypatch: pytest.MonkeyPatch) -> None:
    rows = [
        {
            "id": f"x-coredata://note/{index}",
            "name": f"Note {index}",
            "body": f"Body {index}",
            "modified": "2026-07-29T10:00:00.000Z",
        }
        for index in range(3)
    ]
    completed = subprocess.CompletedProcess(
        args=[], returncode=0, stdout=json.dumps(rows), stderr=""
    )
    monkeypatch.setattr(apple_notes, "_run_export", lambda *_args, **_kwargs: completed)

    documents = list(apple_notes.fetch(project="personal", max_documents=1))

    assert [document.source_id for document in documents] == ["x-coredata://note/0"]


def test_apple_notes_bounds_script_when_max_documents_is_set(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    captured: dict[str, list[str]] = {}

    def run(args: list[str], **_kwargs: object) -> subprocess.CompletedProcess[str]:
        captured["args"] = args
        return subprocess.CompletedProcess(args=[], returncode=0, stdout="[]", stderr="")

    monkeypatch.setattr(apple_notes, "_run_export", run)

    list(apple_notes.fetch(project="personal", max_documents=2))

    assert captured["args"][0] == apple_notes.OSASCRIPT
    script = captured["args"][4]
    assert "const maxDocuments = 2;" in script
    assert "break outer;" in script


def test_apple_notes_passes_exact_folder_filters_to_jxa(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    captured: dict[str, list[str]] = {}

    def run(args: list[str], **_kwargs: object) -> subprocess.CompletedProcess[str]:
        captured["args"] = args
        return subprocess.CompletedProcess(args=[], returncode=0, stdout="[]", stderr="")

    monkeypatch.setattr(apple_notes, "_run_export", run)

    list(
        apple_notes.fetch(
            project="work",
            folders=["Nifty League"],
            exclude_folders=["The Pink Binder"],
        )
    )

    script = captured["args"][4]
    assert 'const includeFolders = ["Nifty League"];' in script
    assert 'const excludeFolders = ["The Pink Binder"];' in script
    assert "folderName = folder.name()" in script


def test_apple_notes_uses_unbounded_script_when_not_capped(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    captured: dict[str, list[str]] = {}

    def run(args: list[str], **_kwargs: object) -> subprocess.CompletedProcess[str]:
        captured["args"] = args
        return subprocess.CompletedProcess(args=[], returncode=0, stdout="[]", stderr="")

    monkeypatch.setattr(apple_notes, "_run_export", run)

    list(apple_notes.fetch(project="personal"))

    script = captured["args"][4]
    assert "const maxDocuments = undefined;" in script


def test_apple_notes_reports_actionable_timeout(monkeypatch: pytest.MonkeyPatch) -> None:
    def timeout(*_args: object, **_kwargs: object) -> subprocess.CompletedProcess[str]:
        raise subprocess.TimeoutExpired(["osascript"], 120)

    monkeypatch.setattr(apple_notes, "_run_export", timeout)

    with pytest.raises(RuntimeError, match="grant Automation access"):
        list(apple_notes.fetch())


def test_apple_notes_reports_actionable_permission_denial(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    def denied(*_args: object, **_kwargs: object) -> subprocess.CompletedProcess[str]:
        raise subprocess.CalledProcessError(
            1,
            ["osascript"],
            stderr="Not authorized to send Apple events to Notes.",
        )

    monkeypatch.setattr(apple_notes, "_run_export", denied)

    with pytest.raises(RuntimeError, match="Automation access to Apple Notes was denied"):
        list(apple_notes.fetch())


def test_apple_notes_rejects_malformed_or_oversized_exports(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    malformed = subprocess.CompletedProcess(args=[], returncode=0, stdout="{}", stderr="")
    monkeypatch.setattr(apple_notes, "_run_export", lambda *_args, **_kwargs: malformed)
    with pytest.raises(RuntimeError, match="invalid export shape"):
        list(apple_notes.fetch())

    oversized = subprocess.CompletedProcess(
        args=[], returncode=0, stdout="x" * (apple_notes.MAX_EXPORT_BYTES + 1), stderr=""
    )
    monkeypatch.setattr(apple_notes, "_run_export", lambda *_args, **_kwargs: oversized)
    with pytest.raises(RuntimeError, match="safety limit"):
        list(apple_notes.fetch())
