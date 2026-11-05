"""Exercise failure handling through the real Cortana external-source runner."""

from __future__ import annotations

import json
import os
import sqlite3
import subprocess
import sys
from pathlib import Path

import pytest

pytestmark = pytest.mark.integration


def test_malformed_apple_notes_export_never_reconciles(tmp_path: Path) -> None:
    binary_value = os.environ.get("CORTANA_IDENTITY_TEST_BINARY")
    if not binary_value:
        pytest.skip("CORTANA_IDENTITY_TEST_BINARY is not set")
    binary = Path(binary_value)
    data, config, payload = tmp_path / "data", tmp_path / "config.toml", tmp_path / "notes.json"
    script = (
        "import pathlib,subprocess,sys; "
        "from cortana.connectors import apple_notes; "
        "from cortana.connectors.model import emit; "
        "p=pathlib.Path(sys.argv[1]); "
        "apple_notes.subprocess.run=lambda *a,**k: subprocess.CompletedProcess([],0,p.read_text(),''); "
        "emit(apple_notes.fetch(project='demo'),sys.stdout)"
    )
    config.write_text(
        f"data_dir = {json.dumps(str(data))}\n[embedding]\ndimension = 1024\n"
        '[[sources]]\nname = "notes"\nkind = "external"\nproject = "demo"\n'
        f"command = [{json.dumps(sys.executable)}, '-c', {json.dumps(script)}, "
        f"{json.dumps(str(payload))}]\n",
        encoding="utf-8",
    )
    valid = {"id": "one", "body": "original", "modified": "2026-01-01T00:00:00Z"}
    payload.write_text(json.dumps([valid]), encoding="utf-8")
    command = [str(binary), "--offline", "--config", str(config), "sync", "--source", "notes"]
    initial = subprocess.run(command, capture_output=True, text=True, check=False)
    assert initial.returncode == 0, initial.stderr
    payload.write_text(
        json.dumps(
            [
                {"id": "two", "body": "new", "modified": "2026-01-01T00:00:00Z"},
                {"id": "one", "body": "original", "modified": "invalid"},
            ]
        ),
        encoding="utf-8",
    )
    failed = subprocess.run(command, capture_output=True, text=True, check=False)
    assert failed.returncode != 0
    with sqlite3.connect(data / "cortana.sqlite3") as connection:
        rows = connection.execute(
            "SELECT source_id, content FROM documents WHERE source='notes'"
        ).fetchall()
    assert rows == [("one", "original")]
