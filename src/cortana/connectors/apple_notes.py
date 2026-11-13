from __future__ import annotations

import contextlib
import datetime as dt
import json
import os
import selectors
import socket
import subprocess
import sys
import time
from collections.abc import Iterable
from typing import Any
from urllib.parse import quote

from .model import Document

SCRIPT = r"""
const Notes = Application("Notes");
const rows = [];
const maxDocuments = undefined;
const includeFolders = [];
const excludeFolders = [];
outer:
for (const account of Notes.accounts()) {
  if (maxDocuments !== undefined && rows.length >= maxDocuments) {
    break outer;
  }
  for (const folder of account.folders()) {
    const folderName = folder.name();
    const included = includeFolders.length === 0 || includeFolders.indexOf(folderName) !== -1;
    const excluded = excludeFolders.indexOf(folderName) !== -1;
    if (!included || excluded) {
      continue;
    }
    if (maxDocuments !== undefined && rows.length >= maxDocuments) {
      break outer;
    }
    for (const note of folder.notes()) {
      if (maxDocuments !== undefined && rows.length >= maxDocuments) {
        break outer;
      }
      const row = {
        id: note.id(),
        name: note.name(),
        body: note.plaintext(),
        modified: note.modificationDate().toISOString(),
        account: account.name(),
        folder: folderName
      };
      // Match Python str.strip(), including its ASCII separators and excluding BOM.
      // Preserve invalid bodies so Python reports them instead of hiding bad data.
      if (maxDocuments !== undefined && typeof row.body === "string" &&
          /^[\u0009-\u000d\u001c-\u0020\u0085\u00a0\u1680\u2000-\u200a\u2028\u2029\u202f\u205f\u3000]*$/.test(row.body)) {
        continue;
      }
      rows.push(row);
    }
  }
}
JSON.stringify(rows);
"""
MAX_EXPORT_BYTES = 64 * 1024 * 1024
MAX_STDERR_BYTES = 64 * 1024
SUPERVISOR_CLEANUP_TIMEOUT = 5
OSASCRIPT = "/usr/bin/osascript"
PYTHON = sys.executable


def _build_script(
    max_documents: int | None,
    folders: Iterable[str] | None = None,
    exclude_folders: Iterable[str] | None = None,
) -> str:
    script = SCRIPT
    if max_documents is not None:
        script = script.replace(
            "const maxDocuments = undefined;", f"const maxDocuments = {max_documents};"
        )
    script = script.replace(
        "const includeFolders = [];",
        f"const includeFolders = {json.dumps(list(folders or []), ensure_ascii=False)};",
    )
    return script.replace(
        "const excludeFolders = [];",
        f"const excludeFolders = {json.dumps(list(exclude_folders or []), ensure_ascii=False)};",
    )


def _wait_for_socket_close(control: socket.socket, deadline: float) -> bool:
    with selectors.DefaultSelector() as selector:
        selector.register(control, selectors.EVENT_READ)
        while selector.get_map():
            remaining = deadline - time.monotonic()
            if remaining <= 0:
                return False
            events = selector.select(remaining)
            if not events:
                return False
            for key, _events in events:
                try:
                    data = control.recv(4096)
                except ConnectionResetError:
                    # Linux reports a peer that closed with unread data as a reset
                    # rather than end-of-file; either way the peer is gone.
                    data = b""
                if not data:
                    selector.unregister(key.fileobj)
    return True


def _wait_for_pipe_eof(streams: list[Any], deadline: float) -> bool:
    with selectors.DefaultSelector() as selector:
        for stream in streams:
            selector.register(stream, selectors.EVENT_READ)
        while selector.get_map():
            remaining = deadline - time.monotonic()
            if remaining <= 0:
                return False
            events = selector.select(remaining)
            if not events:
                return False
            for key, _events in events:
                if not os.read(key.fd, 65536):
                    selector.unregister(key.fileobj)
    return True


def _run_export(args: list[str], timeout: int) -> subprocess.CompletedProcess[str]:
    """Drain bounded pipes and clean up the exporter's entire process group."""
    if os.name != "posix":
        raise RuntimeError("Apple Notes export requires POSIX process groups")

    parent_control, child_control = socket.socketpair()
    parent_supervisor_control, supervisor_control = socket.socketpair()
    parent_watchdog_control, watchdog_control = socket.socketpair()
    try:
        process = subprocess.Popen(
            [
                PYTHON,
                "-m",
                "cortana.connectors._apple_notes_supervisor",
                str(child_control.fileno()),
                str(supervisor_control.fileno()),
                str(watchdog_control.fileno()),
                "--",
                *args,
            ],
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            start_new_session=True,
            pass_fds=(
                child_control.fileno(),
                supervisor_control.fileno(),
                watchdog_control.fileno(),
            ),
        )
    except BaseException:
        parent_control.close()
        child_control.close()
        parent_supervisor_control.close()
        supervisor_control.close()
        parent_watchdog_control.close()
        watchdog_control.close()
        raise
    child_control.close()
    supervisor_control.close()
    watchdog_control.close()
    assert process.stdout is not None and process.stderr is not None
    stdout = bytearray()
    stderr = bytearray()
    control = bytearray()
    deadline = time.monotonic() + timeout
    export_returncode: int | None = None
    supervisor_control_eof = False
    stdout_eof = False
    stderr_eof = False
    try:
        with selectors.DefaultSelector() as selector:
            selector.register(process.stdout, selectors.EVENT_READ, stdout)
            selector.register(process.stderr, selectors.EVENT_READ, stderr)
            selector.register(parent_control, selectors.EVENT_READ, control)
            while selector.get_map():
                remaining = deadline - time.monotonic()
                if remaining <= 0:
                    raise subprocess.TimeoutExpired(args, timeout)
                for key, _events in selector.select(remaining):
                    target = key.data
                    if key.fileobj is parent_control:
                        chunk = parent_control.recv(4096)
                        if not chunk:
                            selector.unregister(key.fileobj)
                            supervisor_control_eof = True
                            if not control:
                                raise RuntimeError(
                                    "Apple Notes export supervisor exited without a result"
                                )
                            continue
                        control.extend(chunk)
                        if len(control) > 4096:
                            raise RuntimeError(
                                "Apple Notes export supervisor returned invalid data"
                            )
                        if b"\n" in control:
                            try:
                                message = json.loads(bytes(control).split(b"\n", 1)[0])
                            except ValueError as error:
                                raise RuntimeError(
                                    "Apple Notes export supervisor returned invalid data"
                                ) from error
                            if not isinstance(message, dict):
                                raise RuntimeError(
                                    "Apple Notes export supervisor returned invalid data"
                                )
                            if "returncode" in message and isinstance(message["returncode"], int):
                                export_returncode = message["returncode"]
                            elif "error" in message and isinstance(message["error"], dict):
                                detail = message["error"]
                                raise OSError(
                                    detail.get("errno"),
                                    detail.get("strerror", "Apple Notes exporter could not start"),
                                    detail.get("filename"),
                                )
                            elif "failure" in message and isinstance(message["failure"], str):
                                raise RuntimeError(message["failure"])
                            else:
                                raise RuntimeError(
                                    "Apple Notes export supervisor returned invalid data"
                                )
                            selector.unregister(key.fileobj)
                        continue
                    limit = MAX_EXPORT_BYTES if target is stdout else MAX_STDERR_BYTES
                    read_size = min(65536, limit - len(target) + 1) if target is stdout else 65536
                    chunk = os.read(key.fd, read_size)
                    if not chunk:
                        selector.unregister(key.fileobj)
                        if target is stdout:
                            stdout_eof = True
                        else:
                            stderr_eof = True
                        continue
                    if target is stdout and len(target) + len(chunk) > limit:
                        raise RuntimeError(
                            f"Apple Notes export exceeds the {MAX_EXPORT_BYTES} byte safety limit; "
                            "narrow the source before retrying"
                        )
                    target.extend(chunk[: max(0, limit - len(target))])
        if export_returncode is None:
            raise RuntimeError("Apple Notes export supervisor returned no exporter result")
        # Decode the buffer in place; ``bytes(stdout)`` would hold a third
        # export-sized copy at the moment of peak memory.
        text = stdout.decode("utf-8")
        stdout.clear()
        error_text = bytes(stderr).decode("utf-8", errors="replace")
        if export_returncode:
            raise subprocess.CalledProcessError(
                export_returncode, args, output=text, stderr=error_text
            )
        return subprocess.CompletedProcess(args, export_returncode, text, error_text)
    finally:
        # Ask both live group anchors to clean their own group. A live agent
        # signals from inside the group, so this process never uses a stale PGID.
        with contextlib.suppress(OSError):
            parent_supervisor_control.sendall(b"K")
        with contextlib.suppress(OSError):
            parent_watchdog_control.sendall(b"K")
        cleanup_deadline = time.monotonic() + SUPERVISOR_CLEANUP_TIMEOUT
        original_error = sys.exc_info()[1]
        supervisor_exited = False
        try:
            process.wait(timeout=max(0, cleanup_deadline - time.monotonic()))
            supervisor_exited = True
        except subprocess.TimeoutExpired:
            pass
        except ChildProcessError:
            # A host SIGCHLD handler may have reaped the private supervisor.
            # Group cleanup is performed by the supervisor/watchdog, not here.
            process.returncode = -1
            supervisor_exited = True
        result_control_closed = _wait_for_socket_close(parent_control, cleanup_deadline)
        supervisor_cleanup_closed = _wait_for_socket_close(
            parent_supervisor_control, cleanup_deadline
        )
        watchdog_cleanup_closed = _wait_for_socket_close(parent_watchdog_control, cleanup_deadline)
        supervisor_exited = supervisor_exited or supervisor_control_eof or result_control_closed
        streams_exited = _wait_for_pipe_eof(
            [
                stream
                for stream, eof in ((process.stdout, stdout_eof), (process.stderr, stderr_eof))
                if not eof
            ],
            cleanup_deadline,
        )
        process.stdout.close()
        process.stderr.close()
        parent_control.close()
        parent_supervisor_control.close()
        parent_watchdog_control.close()
        if not (
            supervisor_exited
            and supervisor_cleanup_closed
            and watchdog_cleanup_closed
            and streams_exited
            and _wait_for_process_group_gone(process.pid, cleanup_deadline)
        ):
            reason = f" after {type(original_error).__name__}" if original_error else ""
            raise RuntimeError(
                "Apple Notes process-group cleanup did not finish within "
                f"{SUPERVISOR_CLEANUP_TIMEOUT} seconds{reason}; no stale process identifier was signaled"
            ) from original_error


def _wait_for_process_group_gone(process_group_id: int, deadline: float) -> bool:
    """Probe group existence without signaling a possibly reused PGID."""
    next_state_probe = time.monotonic()
    while True:
        try:
            os.killpg(process_group_id, 0)
        except ProcessLookupError:
            return True
        except PermissionError:
            # macOS can report EPERM for a group whose members have all exited.
            # Count it as gone only when no live member is visible; a live
            # member of another user means the PGID may have been reused.
            return _process_group_only_zombies(process_group_id, deadline)
        except OSError:
            return False
        # macOS (and Linux) still count exited, unreaped members: orphaned
        # descendants stay zombies until launchd/init reaps them. A zombie runs
        # no code and keeps the PGID reserved, so an all-zombie group is gone.
        if time.monotonic() >= next_state_probe:
            if _process_group_only_zombies(process_group_id, deadline):
                return True
            next_state_probe = time.monotonic() + 0.05
        remaining = deadline - time.monotonic()
        if remaining <= 0:
            return False
        time.sleep(min(0.01, remaining))


def _process_group_only_zombies(process_group_id: int, deadline: float) -> bool:
    states = _process_group_states(process_group_id, deadline)
    return states is not None and all(state.startswith("Z") for state in states)


def _process_group_states(process_group_id: int, deadline: float) -> list[str] | None:
    """Return the run state of every process in the group, or None if unknown."""
    proc = "/proc"
    if os.path.isdir(f"{proc}/self"):
        states = []
        for entry in os.listdir(proc):
            if not entry.isdigit():
                continue
            try:
                with open(f"{proc}/{entry}/stat", "rb") as handle:
                    fields = handle.read().rsplit(b")", 1)[1].split()
            except (OSError, IndexError):
                continue  # The process exited while the table was read.
            if len(fields) > 2 and int(fields[2]) == process_group_id:
                states.append(fields[0].decode("ascii", "replace"))
        return states
    remaining = deadline - time.monotonic()
    if remaining <= 0:
        return None
    try:
        listing = subprocess.run(
            ["/bin/ps", "-axo", "pgid=,stat="],
            stdin=subprocess.DEVNULL,
            capture_output=True,
            check=True,
            timeout=remaining,
        )
    except (OSError, subprocess.SubprocessError):
        return None
    states = []
    for line in listing.stdout.decode("ascii", "replace").splitlines():
        columns = line.split()
        if len(columns) == 2 and columns[0].isdigit() and int(columns[0]) == process_group_id:
            states.append(columns[1])
    return states


def fetch(
    project: str = "personal",
    timeout: int = 120,
    max_documents: int | None = None,
    folders: Iterable[str] | None = None,
    exclude_folders: Iterable[str] | None = None,
) -> Iterable[Document]:
    try:
        result = _run_export(
            [
                OSASCRIPT,
                "-l",
                "JavaScript",
                "-e",
                _build_script(max_documents, folders, exclude_folders),
            ],
            timeout=timeout,
        )
    except subprocess.TimeoutExpired as error:
        raise RuntimeError(
            "Apple Notes automation timed out; open Notes and grant Automation access to "
            "the invoking terminal or Cortana service"
        ) from error
    except subprocess.CalledProcessError as error:
        detail = str(error.stderr or "").lower()
        if any(
            marker in detail
            for marker in ("not authorized", "not permitted", "permission", "automation")
        ):
            raise RuntimeError(
                "Automation access to Apple Notes was denied; open System Settings > "
                "Privacy & Security > Automation and allow the invoking terminal or Cortana service"
            ) from error
        raise RuntimeError(
            "Apple Notes export failed; open Notes and verify Automation access for Cortana"
        ) from error
    export = result.stdout
    del result
    # _run_export already bounds stdout to MAX_EXPORT_BYTES while reading it.
    try:
        rows: Any = json.loads(export)
    except json.JSONDecodeError as error:
        raise RuntimeError("Apple Notes returned malformed JSON") from error
    # The parsed rows are all that is needed while documents are yielded.
    del export
    if not isinstance(rows, list):
        raise RuntimeError("Apple Notes returned an invalid export shape")
    emitted = 0
    for row in rows:
        if not isinstance(row, dict):
            raise RuntimeError("Apple Notes returned an invalid note record")
        body = row.get("body")
        if not isinstance(body, str):
            raise RuntimeError("Apple Notes returned a note with missing or invalid content")
        content = body.strip()
        if not content:
            continue
        note_id = row.get("id")
        source_id = note_id.strip() if isinstance(note_id, str) else ""
        modified = _parse_modified(row.get("modified"))
        if not source_id or modified is None:
            raise RuntimeError("Apple Notes returned a note with missing identity or timestamp")
        yield Document(
            source="apple-notes",
            source_id=source_id,
            title=str(row.get("name") or "Untitled note"),
            content=content,
            uri=f"notes://showNote?identifier={quote(source_id, safe='')}",
            updated_at=modified,
            project=project,
            metadata={"account": row.get("account"), "folder": row.get("folder")},
        )
        emitted += 1
        if max_documents is not None and emitted >= max_documents:
            return


def _parse_modified(value: object) -> dt.datetime | None:
    if not isinstance(value, str) or not value.strip():
        return None
    try:
        parsed = dt.datetime.fromisoformat(value.replace("Z", "+00:00"))
    except ValueError:
        return None
    if parsed.tzinfo is None:
        return parsed.replace(tzinfo=dt.UTC)
    return parsed
