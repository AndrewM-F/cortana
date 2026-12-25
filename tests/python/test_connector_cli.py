from __future__ import annotations

import json
import os
import sqlite3
import subprocess
import sys
from pathlib import Path

import pytest

from cortana import __version__
from cortana.connectors import __main__ as connector_cli
from cortana.connectors.__main__ import main
from cortana.connectors.model import Document


def test_connector_cli_emits_buzz_jsonl(tmp_path: Path, capsys: pytest.CaptureFixture[str]) -> None:
    logs = tmp_path / "agents" / "logs"
    logs.mkdir(parents=True)
    with sqlite3.connect(logs.parent / "retention.db") as connection:
        connection.execute(
            "CREATE TABLE persona_events (kind, pubkey, d_tag, content, created_at, raw_event)"
        )
    (logs / "agent.log").write_text("event", encoding="utf-8")

    assert main(["--project", "agents", "buzz", "--root", str(tmp_path)]) == 0

    captured = capsys.readouterr()
    assert json.loads(captured.out)["project"] == "agents"
    assert "emitted=1" in captured.err


def test_connector_cli_applies_bounded_document_cap(
    monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str]
) -> None:
    documents = [
        Document(source="buzz", source_id=str(index), title="Event", content="body")
        for index in range(3)
    ]
    monkeypatch.setattr(connector_cli, "fetch_buzz", lambda *_args: documents)

    assert connector_cli.main(["--max-documents", "2", "buzz"]) == 0

    captured = capsys.readouterr()
    assert len(captured.out.splitlines()) == 2
    assert "emitted=2" in captured.err


def test_connector_cli_preserves_drive_cap_in_either_argument_position(
    tmp_path: Path,
) -> None:
    before = connector_cli.parser().parse_args(
        ["--max-documents", "7", "google-drive", "--token", str(tmp_path / "token.json")]
    )
    after = connector_cli.parser().parse_args(
        ["google-drive", "--token", str(tmp_path / "token.json"), "--max-documents", "9"]
    )

    assert before.max_documents == 7
    assert after.max_documents == 9


def test_connector_cli_rejects_non_positive_document_cap() -> None:
    with pytest.raises(RuntimeError, match="greater than zero"):
        connector_cli.main(["--max-documents", "0", "buzz"])


def test_connector_cli_reports_version(capsys: pytest.CaptureFixture[str]) -> None:
    assert connector_cli.main(["--version"]) == 0
    output = capsys.readouterr()
    assert output.out.strip() == __version__
    assert output.err == ""


def test_connector_cli_dispatches_chat_sources(monkeypatch: pytest.MonkeyPatch) -> None:
    expected = [Document(source="test", source_id="1", title="One", content="Body")]
    monkeypatch.setattr(connector_cli, "fetch_slack", lambda *_args, **_kwargs: expected)
    monkeypatch.setattr(connector_cli, "fetch_discord", lambda *_args, **_kwargs: expected)

    slack_args = connector_cli.parser().parse_args(
        ["--project", "work", "slack", "--channel", "C1"]
    )
    discord_args = connector_cli.parser().parse_args(
        [
            "--project",
            "work",
            "discord",
            "--channel",
            "D1",
            "--token",
            "/tmp/discord-token.json",
            "--oauth-client",
            "/tmp/discord-client.json",
        ]
    )
    assert list(connector_cli._documents(slack_args)) == expected
    assert list(connector_cli._documents(discord_args)) == expected


def test_connector_cli_requires_existing_google_token(tmp_path: Path) -> None:
    args = connector_cli.parser().parse_args(
        ["google-drive", "--token", str(tmp_path / "missing.json")]
    )
    with pytest.raises(RuntimeError, match="does not exist"):
        connector_cli._documents(args)


def test_connector_cli_requires_connector_when_not_reporting_version() -> None:
    with pytest.raises(RuntimeError, match="connector command is required"):
        connector_cli.main([])


def test_connector_entrypoint_reports_expected_failures(
    monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str]
) -> None:
    def fail(_argv: list[str] | None = None) -> int:
        raise RuntimeError("expected failure")

    monkeypatch.setattr(connector_cli, "main", fail)

    assert connector_cli.entrypoint() == 1
    assert capsys.readouterr().err == "connector error: expected failure\n"


def test_certify_choices_match_builtin_manifests() -> None:
    from cortana.connectors.certification import BUILTIN_MANIFESTS

    assert tuple(sorted(BUILTIN_MANIFESTS)) == connector_cli.CERTIFIABLE_CONNECTORS


def test_local_connector_run_imports_only_its_own_module(tmp_path: Path) -> None:
    # Startup cost matters for every scheduled run: a local connector must not
    # import httpx or the other connector modules.
    logs = tmp_path / "agents" / "logs"
    logs.mkdir(parents=True)
    with sqlite3.connect(logs.parent / "retention.db") as connection:
        connection.execute(
            "CREATE TABLE persona_events (kind, pubkey, d_tag, content, created_at, raw_event)"
        )
    (logs / "agent.log").write_text("event", encoding="utf-8")
    script = (
        "import sys\n"
        "from cortana.connectors.__main__ import main\n"
        f"code = main(['buzz', '--root', {str(tmp_path)!r}])\n"
        "loaded = sorted(name for name in sys.modules if name == 'httpx' or "
        "name.startswith('cortana.connectors.'))\n"
        "print(','.join(loaded), file=sys.stderr)\n"
        "raise SystemExit(code)\n"
    )
    # Import the package under test, not whichever checkout is installed.
    source_root = str(Path(connector_cli.__file__).resolve().parents[2])
    env = {**os.environ, "PYTHONPATH": source_root}
    result = subprocess.run(
        [sys.executable, "-c", script], capture_output=True, text=True, check=True, env=env
    )
    loaded = set(result.stderr.strip().splitlines()[-1].split(","))
    assert "httpx" not in loaded
    assert "cortana.connectors.buzz" in loaded
    assert not loaded & {
        "cortana.connectors.chat",
        "cortana.connectors.certification",
        "cortana.connectors.github",
        "cortana.connectors.google",
    }
    assert json.loads(result.stdout)["source"] == "buzz"


def test_entrypoint_reports_http_errors_after_lazy_import(
    monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str]
) -> None:
    import httpx

    def fail(_argv: list[str] | None = None) -> int:
        raise httpx.ConnectError("offline")

    monkeypatch.setattr(connector_cli, "main", fail)

    assert connector_cli.entrypoint() == 1
    assert capsys.readouterr().err == "connector error: offline\n"


@pytest.mark.parametrize(
    "error",
    [json.JSONDecodeError("Expecting value", "", 0), KeyError("access_token"), ValueError("bad")],
)
def test_connector_entrypoint_reports_malformed_payload_errors(
    monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str], error: Exception
) -> None:
    def fail(_argv: list[str] | None = None) -> int:
        raise error

    monkeypatch.setattr(connector_cli, "main", fail)

    assert connector_cli.entrypoint() == 1
    assert capsys.readouterr().err.startswith("connector error: ")


def test_connector_output_is_utf8_whatever_the_locale(tmp_path: Path) -> None:
    # On Windows a redirected stdout uses the ANSI code page. The host reads
    # UTF-8, and one unpaired surrogate must not lose the other documents.
    logs = tmp_path / "agents" / "logs"
    logs.mkdir(parents=True)
    with sqlite3.connect(logs.parent / "retention.db") as connection:
        connection.execute(
            "CREATE TABLE persona_events (kind, pubkey, d_tag, content, created_at, raw_event)"
        )
        connection.execute(
            "INSERT INTO persona_events VALUES(1,'key','tag','persona',0,?)",
            ('{"note":"cut \\ud83d"}',),
        )
    (logs / "agent.log").write_text("Größe → 日本", encoding="utf-8")

    result = subprocess.run(
        [sys.executable, "-m", "cortana.connectors", "buzz", "--root", str(tmp_path)],
        env={**os.environ, "PYTHONIOENCODING": "cp1252"},
        capture_output=True,
        check=False,
    )

    assert result.returncode == 0, result.stderr
    documents = [json.loads(line) for line in result.stdout.decode("utf-8").splitlines()]
    assert [document["content"] for document in documents] == ["persona", "Größe → 日本"]


def test_query_may_start_with_a_dash(monkeypatch: pytest.MonkeyPatch, tmp_path: Path) -> None:
    token = tmp_path / "token.json"
    token.write_text("{}", encoding="utf-8")
    token.chmod(0o600)
    queries: list[str] = []

    def fetch(
        _token: Path, _project: str, query: str, *_args: object, **_kwargs: object
    ) -> list[Document]:
        queries.append(query)
        return []

    monkeypatch.setattr(connector_cli, "fetch_gmail", fetch, raising=False)
    # The host passes the option and its value as two arguments.
    argv = ["gmail", "--token", str(token), "--query", "-category:promotions"]
    assert connector_cli.main(argv) == 0
    assert queries == ["-category:promotions"]

    folders = ["apple-notes", "--exclude-folder", "-Old", "--folder", "Work"]
    monkeypatch.setattr(sys, "argv", ["connectors", *folders])
    seen: dict[str, object] = {}
    monkeypatch.setattr(
        connector_cli,
        "fetch_apple_notes",
        lambda *_args, **kwargs: seen.update(kwargs) or [],
        raising=False,
    )
    assert connector_cli.main() == 0
    assert (seen["exclude_folders"], seen["folders"]) == (["-Old"], ["Work"])

    with pytest.raises(SystemExit):
        connector_cli.main(["gmail", "--query", "--token", str(token)])
