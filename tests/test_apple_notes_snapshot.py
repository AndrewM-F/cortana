from __future__ import annotations

import json
import subprocess

import pytest

from cortana.connectors import apple_notes


@pytest.mark.parametrize(
    "row",
    [
        None,
        {},
        {"id": "one", "modified": "2026-01-01T00:00:00Z"},
        {"id": "one", "body": 123, "modified": "2026-01-01T00:00:00Z"},
        {"id": "one", "body": "text", "modified": "invalid"},
        {"body": "text", "modified": "2026-01-01T00:00:00Z"},
    ],
)
def test_malformed_note_fails_snapshot(monkeypatch: pytest.MonkeyPatch, row: object) -> None:
    result = subprocess.CompletedProcess(args=[], returncode=0, stdout=json.dumps([row]), stderr="")
    monkeypatch.setattr(apple_notes, "_run_export", lambda *_args, **_kwargs: result)
    with pytest.raises(RuntimeError, match="Apple Notes"):
        list(apple_notes.fetch())


def test_malformed_note_after_valid_note_aborts_export(monkeypatch: pytest.MonkeyPatch) -> None:
    rows = [
        {"id": "one", "body": "text", "modified": "2026-01-01T00:00:00Z"},
        {"id": "two", "body": "text", "modified": "invalid"},
    ]
    result = subprocess.CompletedProcess(args=[], returncode=0, stdout=json.dumps(rows), stderr="")
    monkeypatch.setattr(apple_notes, "_run_export", lambda *_args, **_kwargs: result)
    documents = iter(apple_notes.fetch())
    assert next(documents).source_id == "one"
    with pytest.raises(RuntimeError, match="Apple Notes"):
        next(documents)
