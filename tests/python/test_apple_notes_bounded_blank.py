from __future__ import annotations

import json
import shutil
import subprocess

import pytest

from cortana.connectors import apple_notes

NODE = shutil.which("node")
pytestmark = pytest.mark.skipif(NODE is None, reason="Node is needed to exercise the export script")


def run_script(bodies: list[object], limit: int | None) -> str:
    # Emulate the JXA object accessors while running the real generated script.
    setup = """
const bodies = BODIES;
const notes = bodies.map((body, i) => ({
  id: () => String(i), name: () => 'note', plaintext: () => body,
  modificationDate: () => new Date('2026-01-01T00:00:00Z')
}));
const Application = () => ({ accounts: () => [{ name: () => 'account',
  folders: () => [{ name: () => 'folder', notes: () => notes }] }] });
""".replace("BODIES", json.dumps(bodies))
    result = subprocess.run(
        [
            str(NODE),
            "-e",
            setup + apple_notes._build_script(limit) + "\nconsole.log(JSON.stringify(rows));",
        ],
        check=True,
        capture_output=True,
        encoding="utf-8",
    )
    return result.stdout


def test_bounded_script_skips_python_whitespace_and_keeps_bom(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    whitespace = [chr(code) for code in range(0x110000) if chr(code).isspace()]
    stdout = run_script([*whitespace, "\ufeff", "later"], 1)
    monkeypatch.setattr(
        apple_notes,
        "_run_export",
        lambda *_args, **_kwargs: subprocess.CompletedProcess([], 0, stdout, ""),
    )
    docs = list(apple_notes.fetch(max_documents=1))
    assert [(doc.source_id, doc.content) for doc in docs] == [(str(len(whitespace)), "\ufeff")]


def test_full_export_retains_blank_rows_and_bounded_malformed_body_fails(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    bodies: list[object] = ["\x1c\x85", None, "later"]
    assert [row["body"] for row in json.loads(run_script(bodies, None))] == bodies
    stdout = run_script(bodies, 1)
    assert [row["body"] for row in json.loads(stdout)] == [None]
    monkeypatch.setattr(
        apple_notes,
        "_run_export",
        lambda *_args, **_kwargs: subprocess.CompletedProcess([], 0, stdout, ""),
    )
    with pytest.raises(RuntimeError, match="invalid content"):
        list(apple_notes.fetch(max_documents=1))
