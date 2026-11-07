"""Verify a failed Buzz export cannot reconcile existing documents."""

from __future__ import annotations

import errno
import json
import os
import sqlite3
import subprocess
import sys
from pathlib import Path

import pytest

pytestmark = pytest.mark.integration


def make_fifo_or_skip(path: Path) -> None:
    if not hasattr(os, "mkfifo"):
        pytest.skip("named pipes are unavailable")
    try:
        os.mkfifo(path)
    except OSError as error:
        if error.errno in {errno.ENOSYS, errno.ENOTSUP, errno.EOPNOTSUPP, errno.EPERM}:
            pytest.skip(f"named pipes are unavailable: {error}")
        raise


@pytest.mark.parametrize(
    "failure",
    [
        "missing_agents",
        "missing_database",
        "missing_logs",
        "bad_timestamp",
        "log_directory",
        "log_fifo",
    ],
)
def test_incomplete_buzz_snapshot_does_not_delete(tmp_path: Path, failure: str) -> None:
    binary = os.environ.get("CORTANA_IDENTITY_TEST_BINARY")
    if not binary:
        pytest.skip("CORTANA_IDENTITY_TEST_BINARY is not set")
    root = tmp_path / "buzz"
    agents = root / "agents"
    agents.mkdir(parents=True)
    logs = agents / "logs"
    logs.mkdir()
    (logs / "agent.log").write_text("log content", encoding="utf-8")
    database = agents / "retention.db"
    with sqlite3.connect(database) as connection:
        connection.execute(
            "CREATE TABLE persona_events (kind, pubkey, d_tag, content, created_at, raw_event)"
        )
        connection.execute(
            "INSERT INTO persona_events VALUES (?, ?, ?, ?, ?, ?)",
            (30078, "pub", "profile", "original", 1700000000, "{}"),
        )
    data, config = tmp_path / "data", tmp_path / "config.toml"
    config.write_text(
        f"data_dir = {json.dumps(str(data))}\n[embedding]\ndimension = 1024\n"
        '[[sources]]\nname = "buzz"\nkind = "external"\nproject = "demo"\n'
        f"command = [{json.dumps(sys.executable)}, '-m', 'cortana.connectors', '--project', 'demo', "
        f"'buzz', '--root', {json.dumps(str(root))}]\n",
        encoding="utf-8",
    )
    command = [binary, "--offline", "--config", str(config), "sync", "--source", "buzz"]
    result = subprocess.run(command, capture_output=True, text=True, check=False)
    assert result.returncode == 0, result.stderr
    if failure == "missing_agents":
        agents.rename(root / "temporarily-unavailable")
    elif failure == "missing_database":
        database.rename(agents / "retention-unavailable.db")
    elif failure == "missing_logs":
        logs.rename(agents / "logs-unavailable")
    elif failure == "bad_timestamp":
        with sqlite3.connect(database) as connection:
            connection.execute("UPDATE persona_events SET created_at = 'invalid'")
    else:
        (logs / "agent.log").rename(logs / "original.backup")
        if failure == "log_directory":
            (logs / "agent.log").mkdir()
        else:
            make_fifo_or_skip(logs / "agent.log")
    result = subprocess.run(command, capture_output=True, text=True, check=False)
    assert result.returncode != 0
    with sqlite3.connect(data / "cortana.sqlite3") as connection:
        rows = connection.execute(
            "SELECT source_id, content FROM documents WHERE source='buzz'"
        ).fetchall()
    assert set(rows) == {
        ("persona:30078:pub:profile", "original"),
        ("log:agent.log", "log content"),
    }
