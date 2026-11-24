from __future__ import annotations

import contextlib
import errno
import gc
import os
import sqlite3
import subprocess
import sys
import tempfile
from collections.abc import Callable
from pathlib import Path
from typing import Any

import pytest

from cortana.connectors import _secure_fs as secure_fs
from cortana.connectors import buzz
from cortana.connectors.__main__ import main
from cortana.connectors.model import Document


def empty_persona_database(path: Path) -> None:
    with contextlib.closing(sqlite3.connect(path)) as connection, connection:
        connection.execute(
            "CREATE TABLE persona_events (kind, pubkey, d_tag, content, created_at, raw_event)"
        )


def make_fifo_or_skip(path: Path) -> None:
    if not hasattr(os, "mkfifo"):
        pytest.skip("named pipes are unavailable")
    try:
        os.mkfifo(path)
    except OSError as error:
        if error.errno in {errno.ENOSYS, errno.ENOTSUP, errno.EOPNOTSUPP, errno.EPERM}:
            pytest.skip(f"named pipes are unavailable: {error}")
        raise


# --- Replacement races ------------------------------------------------------
#
# Each test swaps a path at the instant before the matching ``os.open`` call.
# That call is the only moment an implementation can bind a name to a file, so
# the seam stays valid for any open strategy that goes through ``os.open``,
# whether it is relative to a directory descriptor or by path. An
# implementation that read a path some other way would not trip the seam, so
# every test also asserts that the injection actually ran.


def inject_before_open(
    monkeypatch: pytest.MonkeyPatch, name: str, action: Callable[[], None], *, times: int = 1
) -> list[int]:
    """Run ``action`` just before ``os.open`` binds the entry called ``name``."""
    real_open = os.open
    fired: list[int] = []

    def wrapper(path: Any, *args: Any, **kwargs: Any) -> int:
        source = "cortana-buzz-" not in os.fsdecode(path)
        if source and Path(os.fsdecode(path)).name == name and len(fired) < times:
            fired.append(1)
            action()
        return real_open(path, *args, **kwargs)

    monkeypatch.setattr(os, "open", wrapper)
    return fired


def symlink_or_skip(link: Path, target: Path) -> None:
    try:
        link.symlink_to(target, target_is_directory=target.is_dir())
    except (NotImplementedError, OSError) as error:
        pytest.skip(f"symlinks are unavailable: {error}")


def make_tree(tmp_path: Path, log_text: str = "in-root") -> tuple[Path, Path, Path]:
    root = tmp_path / "buzz"
    logs = root / "agents" / "logs"
    logs.mkdir(parents=True)
    empty_persona_database(logs.parent / "retention.db")
    (logs / "agent.log").write_text(log_text, encoding="utf-8")
    return root, logs.parent, logs


def persona_database(path: Path, content: str) -> None:
    path.unlink(missing_ok=True)
    connection = sqlite3.connect(path)
    try:
        with connection:
            connection.execute(
                "CREATE TABLE persona_events (kind, pubkey, d_tag, content, created_at, raw_event)"
            )
            connection.execute(
                "INSERT INTO persona_events VALUES (?, ?, ?, ?, ?, ?)",
                (30078, "pub", "profile", content, 1700000000, "{}"),
            )
    finally:
        connection.close()


@pytest.mark.parametrize("max_documents", [None, 10])
def test_log_symlink_replacement_before_open_is_rejected(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, max_documents: int | None
) -> None:
    root, _agents, logs = make_tree(tmp_path)
    path = logs / "agent.log"
    outside = tmp_path / "outside.log"
    outside.write_text("synthetic-outside-fixture", encoding="utf-8")

    def replace() -> None:
        path.unlink()
        symlink_or_skip(path, outside)

    fired = inject_before_open(monkeypatch, "agent.log", replace)
    with pytest.raises(RuntimeError, match="Buzz log must not be a symlink"):
        list(buzz.fetch(root, max_documents=max_documents))
    assert fired


def test_log_symlink_replacement_is_rejected_without_descriptor_relative_open(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    # Path-based fallback: the replacement lands after ``lstat`` and before the
    # open, so the opened file no longer matches what was checked.
    monkeypatch.setattr(secure_fs, "DESCRIPTOR_RELATIVE", False)
    root, _agents, logs = make_tree(tmp_path)
    path = logs / "agent.log"
    outside = tmp_path / "outside.log"
    outside.write_text("synthetic-outside-fixture", encoding="utf-8")

    def replace() -> None:
        path.unlink()
        symlink_or_skip(path, outside)

    fired = inject_before_open(monkeypatch, "agent.log", replace)
    documents: list[Document] = []
    with pytest.raises(RuntimeError, match=r"Buzz log changed while it was being opened|symlink"):
        documents = list(buzz.fetch(root, max_documents=10))
    assert fired
    assert all(document.content != "synthetic-outside-fixture" for document in documents)


FIFO_RACE_SCRIPT = """
import os
import sys
from pathlib import Path
from cortana.connectors import _secure_fs as secure_fs
from cortana.connectors import buzz

root, target, mode = Path(sys.argv[1]), Path(sys.argv[2]), sys.argv[3]
max_documents = None if mode == "none" else int(mode)
real_open = os.open
fired = []
def wrapper(path, *args, **kwargs):
    if Path(os.fsdecode(path)).name == target.name and not fired:
        fired.append(1)
        target.unlink()
        os.mkfifo(target)
        print("race-injected", flush=True)
    return real_open(path, *args, **kwargs)
os.open = wrapper
try:
    documents = list(buzz.fetch(root, max_documents=max_documents))
except RuntimeError as error:
    print("rejected:", error)
else:
    print("documents:", [document.source_id for document in documents])
"""


@pytest.mark.parametrize("target", ["agent.log", "retention.db"])
@pytest.mark.parametrize("max_documents", [None, 10])
def test_fifo_replacement_before_open_does_not_block(
    tmp_path: Path, max_documents: int | None, target: str
) -> None:
    fifo_probe = tmp_path / "fifo-probe"
    make_fifo_or_skip(fifo_probe)
    fifo_probe.unlink()
    root, agents, logs = make_tree(tmp_path)
    path = (logs if target.endswith(".log") else agents) / target
    cap = "none" if max_documents is None else str(max_documents)

    try:
        result = subprocess.run(
            [sys.executable, "-c", FIFO_RACE_SCRIPT, str(root), str(path), cap],
            capture_output=True,
            text=True,
            timeout=10,
            check=False,
        )
    except subprocess.TimeoutExpired:
        pytest.fail(f"Buzz blocked opening {target} after it was replaced by a FIFO")

    assert "race-injected" in result.stdout, result.stderr
    if target == "retention.db":
        assert "rejected: Buzz retention database must be a regular" in result.stdout
    elif max_documents is None:
        assert "rejected: Buzz log is unavailable or not a regular file" in result.stdout
    else:
        assert "documents: []" in result.stdout


@pytest.mark.skipif(not secure_fs.DESCRIPTOR_RELATIVE, reason="needs descriptor-relative opens")
@pytest.mark.parametrize("level", ["agents", "logs"])
def test_directory_replacement_after_open_cannot_redirect_reads(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, level: str
) -> None:
    root, agents, logs = make_tree(tmp_path)
    outside = tmp_path / "outside"
    (outside / "logs").mkdir(parents=True)
    persona_database(outside / "retention.db", "synthetic-outside-persona")
    (outside / "logs" / "agent.log").write_text("synthetic-outside-fixture", encoding="utf-8")
    victim = agents if level == "agents" else logs
    # ``agents`` is swapped before its first child is opened relative to it;
    # ``logs`` is swapped between the directory open and its first log open.
    trigger = "retention.db" if level == "agents" else "agent.log"

    def replace() -> None:
        victim.rename(victim.with_name(f"{victim.name}-original"))
        symlink_or_skip(victim, outside if level == "agents" else outside / "logs")

    fired = inject_before_open(monkeypatch, trigger, replace)
    documents = list(buzz.fetch(root))

    assert fired
    contents = [document.content for document in documents]
    assert contents == ["in-root"]


def is_source_wal(path: Any) -> bool:
    text = os.fsdecode(path)
    return Path(text).name == "retention.db-wal" and "cortana-buzz-" not in text


def test_database_renamed_between_main_and_wal_open_is_not_mixed(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    root, agents, _logs = make_tree(tmp_path)
    persona_database(agents / "retention.db", "original-persona")
    # A WAL left beside the original database belongs to it, not to a
    # replacement renamed over the main file.
    (agents / "retention.db-wal").write_bytes(b"x" * 64)
    replacement = tmp_path / "replacement-retention.db"
    persona_database(replacement, "replacement-persona")
    real_open = os.open
    wal_opens = 0
    replacement_refused = False

    def wrapper(path: Any, *args: Any, **kwargs: Any) -> int:
        nonlocal wal_opens, replacement_refused
        if is_source_wal(path):
            wal_opens += 1
            if wal_opens == 1:
                # The main file is already held; the WAL is opened next.
                try:
                    os.replace(replacement, agents / "retention.db")
                except PermissionError as error:
                    # On Windows an open CRT descriptor can prevent replacement.
                    if os.name != "nt" or getattr(error, "winerror", None) not in {5, 32}:
                        raise
                    replacement_refused = True
        return real_open(path, *args, **kwargs)

    monkeypatch.setattr(os, "open", wrapper)
    documents = list(buzz.fetch(root))

    personas = [d.content for d in documents if d.source_id.startswith("persona:")]
    if replacement_refused:
        # The OS rejected the swap: one snapshot of the original is safe.
        assert wal_opens == 2
        assert replacement.is_file()
        assert personas == ["original-persona"]
    else:
        # The mismatched first attempt is discarded and a stable one is used.
        assert wal_opens == 4
        assert not replacement.exists()
        assert personas == ["replacement-persona"]


def test_hot_rollback_journal_is_not_copied_as_a_snapshot(tmp_path: Path) -> None:
    root, agents, _logs = make_tree(tmp_path)
    persona_database(agents / "retention.db", "persona")
    journal = agents / "retention.db-journal"
    journal.write_bytes(bytes.fromhex("d9d505f920a163d7") + b"\0" * 504)
    with pytest.raises(RuntimeError, match="changed while it was being read"):
        list(buzz.fetch(root))
    # A persisted journal with a zeroed header is not an unfinished write.
    journal.write_bytes(b"\0" * 512)
    assert [d.content for d in buzz.fetch(root) if d.source_id.startswith("persona:")] == [
        "persona"
    ]


@pytest.mark.skipif(
    not Path("/proc/self/fd").is_dir() and not Path("/dev/fd").is_dir(), reason="no fd listing"
)
def test_rejected_wal_does_not_leak_descriptors(tmp_path: Path) -> None:
    root, agents, _logs = make_tree(tmp_path)
    symlink_or_skip(agents / "retention.db-wal", tmp_path)
    listing = Path("/proc/self/fd") if Path("/proc/self/fd").is_dir() else Path("/dev/fd")
    # Close descriptors left unreferenced by earlier setup so only fetch() is measured.
    gc.collect()
    before = len(list(listing.iterdir()))
    for _ in range(5):
        with pytest.raises(RuntimeError, match="retention database must be a regular"):
            list(buzz.fetch(root))
    gc.collect()
    assert len(list(listing.iterdir())) == before


@pytest.mark.parametrize("kind", ["missing", "file"])
def test_unavailable_root_reports_the_agents_directory(tmp_path: Path, kind: str) -> None:
    root = tmp_path / "buzz"
    if kind == "file":
        root.write_text("", encoding="utf-8")
    with pytest.raises(RuntimeError, match="Buzz agents directory is missing or not a directory"):
        list(buzz.fetch(root))


def test_regular_file_swapped_in_is_rejected_without_descriptor_relative_open(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    # Exercises the identity comparison the Windows fallback relies on: the
    # entry stays a regular file but is a different file from the one checked.
    monkeypatch.setattr(secure_fs, "DESCRIPTOR_RELATIVE", False)
    root, _agents, logs = make_tree(tmp_path)
    other = tmp_path / "other.log"
    other.write_text("synthetic-outside-fixture", encoding="utf-8")
    fired = inject_before_open(
        monkeypatch, "agent.log", lambda: os.replace(other, logs / "agent.log")
    )
    with pytest.raises(RuntimeError, match="Buzz log changed while it was being opened"):
        list(buzz.fetch(root, max_documents=10))
    assert fired


def test_database_symlink_replacement_before_open_is_rejected(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    root, agents, _logs = make_tree(tmp_path)
    outside = tmp_path / "external-retention.db"
    persona_database(outside, "synthetic-outside-persona")

    def replace() -> None:
        (agents / "retention.db").unlink()
        symlink_or_skip(agents / "retention.db", outside)

    fired = inject_before_open(monkeypatch, "retention.db", replace)
    with pytest.raises(RuntimeError, match="retention database must be a regular"):
        list(buzz.fetch(root))
    assert fired


def test_database_changing_during_copy_is_retried_then_rejected(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    root, agents, _logs = make_tree(tmp_path)
    persona_database(agents / "retention.db", "stable-persona")

    def touch() -> None:
        with (agents / "retention.db").open("ab") as stream:
            stream.write(b"\0")

    # The post-copy WAL probe is the second WAL probe of every attempt. The
    # probe is counted at the connector's open seam rather than ``os.open``:
    # with no WAL present, path-mode directories (macOS) find it absent with
    # ``lstat`` and never reach ``os.open``.
    wal_opens = 0
    real_probe = buzz._open_database_file

    def probe(agents_dir: Any, name: str, path: Path) -> int | None:
        nonlocal wal_opens
        if name == "retention.db-wal":
            wal_opens += 1
            if wal_opens % 2 == 0:
                touch()
        return real_probe(agents_dir, name, path)

    monkeypatch.setattr(buzz, "_open_database_file", probe)
    with pytest.raises(RuntimeError, match="changed while it was being read"):
        list(buzz.fetch(root))
    assert wal_opens == 2 * buzz._DATABASE_ATTEMPTS


def test_database_changing_once_during_copy_succeeds_on_retry(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    root, agents, _logs = make_tree(tmp_path)
    persona_database(agents / "retention.db", "stable-persona")
    # Counted at the connector's open seam; see the test above.
    wal_opens = 0
    real_probe = buzz._open_database_file

    def probe(agents_dir: Any, name: str, path: Path) -> int | None:
        nonlocal wal_opens
        if name == "retention.db-wal":
            wal_opens += 1
            if wal_opens == 2:
                with (agents / "retention.db").open("ab") as stream:
                    stream.write(b"\0")
        return real_probe(agents_dir, name, path)

    monkeypatch.setattr(buzz, "_open_database_file", probe)
    documents = list(buzz.fetch(root))
    assert [d.content for d in documents if d.source_id.startswith("persona:")] == [
        "stable-persona"
    ]
    assert wal_opens == 4


def test_wal_mode_database_includes_uncheckpointed_rows(tmp_path: Path) -> None:
    root, agents, _logs = make_tree(tmp_path)
    (agents / "retention.db").unlink()
    writer = sqlite3.connect(agents / "retention.db")
    try:
        writer.execute("PRAGMA journal_mode=WAL")
        writer.execute("PRAGMA wal_autocheckpoint=0")
        writer.execute(
            "CREATE TABLE persona_events (kind, pubkey, d_tag, content, created_at, raw_event)"
        )
        writer.execute(
            "INSERT INTO persona_events VALUES (30078, 'pub', 'profile', 'in-wal', 1700000000, '{}')"
        )
        writer.commit()
        assert (agents / "retention.db-wal").stat().st_size > 0
        documents = list(buzz.fetch(root))
    finally:
        writer.close()
    assert [d.content for d in documents if d.source_id.startswith("persona:")] == ["in-wal"]


def test_oversized_database_is_rejected(tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    root, agents, _logs = make_tree(tmp_path)
    monkeypatch.setattr(buzz, "MAX_DATABASE_BYTES", (agents / "retention.db").stat().st_size - 1)
    with pytest.raises(RuntimeError, match="retention database exceeds"):
        list(buzz.fetch(root))


def test_database_copy_is_removed_after_fetch(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    scratch = tmp_path / "scratch"
    scratch.mkdir()
    monkeypatch.setattr(tempfile, "tempdir", str(scratch))
    root, agents, _logs = make_tree(tmp_path)
    persona_database(agents / "retention.db", "persona")
    assert len(list(buzz.fetch(root))) == 2
    assert list(buzz.fetch(root, max_documents=1))
    with pytest.raises(RuntimeError, match="Buzz"):
        (agents / "logs").rename(agents / "logs-unavailable")
        list(buzz.fetch(root))
    assert list(scratch.iterdir()) == []


@pytest.mark.parametrize("descriptor_relative", [True, False])
def test_basic_fetch_behaves_the_same_on_both_backends(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, descriptor_relative: bool
) -> None:
    if descriptor_relative and not secure_fs.DESCRIPTOR_RELATIVE:
        pytest.skip("needs descriptor-relative opens")
    monkeypatch.setattr(secure_fs, "DESCRIPTOR_RELATIVE", descriptor_relative)
    root, agents, logs = make_tree(tmp_path)
    persona_database(agents / "retention.db", "persona")
    (logs / "nested.log").mkdir()
    with pytest.raises(RuntimeError, match="not a regular file"):
        list(buzz.fetch(root))
    documents = list(buzz.fetch(root, max_documents=10))
    assert [d.source_id for d in documents] == ["persona:30078:pub:profile", "log:agent.log"]
    (logs / "nested.log").rmdir()
    symlink_or_skip(logs / "linked.log", tmp_path)
    with pytest.raises(RuntimeError, match="log must not be a symlink"):
        list(buzz.fetch(root))


@pytest.mark.parametrize("missing", ["database", "logs"])
def test_full_snapshot_rejects_unavailable_component(tmp_path: Path, missing: str) -> None:
    agents = tmp_path / "agents"
    agents.mkdir()
    if missing != "database":
        empty_persona_database(agents / "retention.db")
    if missing != "logs":
        (agents / "logs").mkdir()
    with pytest.raises(RuntimeError, match=r"Buzz.*(database|logs)"):
        list(buzz.fetch(tmp_path))
    assert list(buzz.fetch(tmp_path, max_documents=1)) == []


def test_complete_empty_buzz_snapshot_is_valid(tmp_path: Path) -> None:
    agents = tmp_path / "agents"
    (agents / "logs").mkdir(parents=True)
    empty_persona_database(agents / "retention.db")
    assert list(buzz.fetch(tmp_path)) == []


@pytest.mark.parametrize("empty_kind", ["log", "persona"])
def test_bounded_cli_skips_empty_records_before_counting_documents(
    tmp_path: Path, capsys: pytest.CaptureFixture[str], empty_kind: str
) -> None:
    agents = tmp_path / "agents"
    logs = agents / "logs"
    logs.mkdir(parents=True)
    if empty_kind == "persona":
        empty_persona_database(agents / "retention.db")
        with sqlite3.connect(agents / "retention.db") as connection:
            connection.execute(
                "INSERT INTO persona_events VALUES (?, ?, ?, ?, ?, ?)",
                (30078, "pub", "empty", "  ", 1700000000, "{}"),
            )
    else:
        (logs / "00-empty.log").write_text("  \n", encoding="utf-8")
    (logs / "01-content.log").write_text("useful", encoding="utf-8")
    assert main(["--max-documents", "1", "buzz", "--root", str(tmp_path)]) == 0
    output = capsys.readouterr()
    assert '"source_id":"log:01-content.log"' in output.out
    assert '"content":"useful"' in output.out
    assert "emitted=1" in output.err


def test_full_fetch_preserves_empty_log_document(tmp_path: Path) -> None:
    agents = tmp_path / "agents"
    logs = agents / "logs"
    logs.mkdir(parents=True)
    empty_persona_database(agents / "retention.db")
    (logs / "empty.log").write_text("  ", encoding="utf-8")
    documents = list(buzz.fetch(tmp_path))
    assert [(document.source_id, document.content) for document in documents] == [
        ("log:empty.log", "  ")
    ]


def test_bounded_cli_still_reports_error_after_empty_log(
    tmp_path: Path, capsys: pytest.CaptureFixture[str], monkeypatch: pytest.MonkeyPatch
) -> None:
    logs = tmp_path / "agents" / "logs"
    logs.mkdir(parents=True)
    (logs / "00-empty.log").write_text(" ", encoding="utf-8")
    (logs / "01-large.log").write_text("123456", encoding="utf-8")
    monkeypatch.setattr(buzz, "MAX_LOG_BYTES", 5)
    with pytest.raises(RuntimeError, match="Buzz log exceeds"):
        main(["--max-documents", "1", "buzz", "--root", str(tmp_path)])
    assert capsys.readouterr().out == ""


@pytest.mark.parametrize("kind", ["directory", "fifo"])
def test_nonregular_log_fails_complete_snapshot_but_bounded_scan_skips_it(
    tmp_path: Path, kind: str
) -> None:
    logs = tmp_path / "agents" / "logs"
    logs.mkdir(parents=True)
    empty_persona_database(logs.parent / "retention.db")
    path = logs / "agent.log"
    if kind == "directory":
        path.mkdir()
    else:
        make_fifo_or_skip(path)
    (logs / "other.log").write_text("", encoding="utf-8")

    with pytest.raises(RuntimeError, match="Buzz log is unavailable or not a regular file"):
        list(buzz.fetch(tmp_path))
    documents = list(buzz.fetch(tmp_path, max_documents=10))
    assert documents == []


def test_unreadable_logs_do_not_look_empty(tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    agents = tmp_path / "agents"
    logs = agents / "logs"
    logs.mkdir(parents=True)
    empty_persona_database(agents / "retention.db")

    def fail_listing(*_args: object) -> list[str]:
        raise PermissionError("unavailable")

    monkeypatch.setattr(os, "listdir", fail_listing)
    with pytest.raises(PermissionError, match="unavailable"):
        list(buzz.fetch(tmp_path))


def test_missing_agents_directory_fails_snapshot(tmp_path: Path) -> None:
    with pytest.raises(RuntimeError, match="Buzz agents"):
        list(buzz.fetch(tmp_path))


@pytest.mark.parametrize("pubkey,created_at", [("", 1700000000), ("pub", "invalid")])
def test_invalid_persona_fails_snapshot(tmp_path: Path, pubkey: str, created_at: object) -> None:
    agents = tmp_path / "agents"
    agents.mkdir()
    (agents / "logs").mkdir()
    with sqlite3.connect(agents / "retention.db") as connection:
        connection.execute(
            "CREATE TABLE persona_events (kind, pubkey, d_tag, content, created_at, raw_event)"
        )
        connection.execute(
            "INSERT INTO persona_events VALUES (?, ?, ?, ?, ?, ?)",
            (30078, pubkey, "profile", "existing content", created_at, "{}"),
        )
    with pytest.raises(RuntimeError, match="Buzz persona"):
        list(buzz.fetch(tmp_path))


def test_buzz_database_path_with_uri_characters(tmp_path: Path) -> None:
    agents = tmp_path / ("Buzz #1%" if sys.platform == "win32" else "Buzz #1?") / "agents"
    agents.mkdir(parents=True)
    (agents / "logs").mkdir()
    with sqlite3.connect(agents / "retention.db") as connection:
        connection.execute(
            "CREATE TABLE persona_events (kind, pubkey, d_tag, content, created_at, raw_event)"
        )
        connection.execute(
            "INSERT INTO persona_events VALUES (?, ?, ?, ?, ?, ?)",
            (30078, "pub", "profile", "content", 1700000000, "{}"),
        )
    documents = list(buzz.fetch(agents.parent))
    assert [document.source_id for document in documents] == ["persona:30078:pub:profile"]
    assert not (tmp_path / "Buzz ").exists()
