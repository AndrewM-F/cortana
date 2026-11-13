from __future__ import annotations

import contextlib
import os
import shlex
import signal
import subprocess
import sys
import threading
import time
from pathlib import Path

import pytest

from cortana.connectors import _apple_notes_supervisor, apple_notes

pytestmark = pytest.mark.skipif(os.name != "posix", reason="requires POSIX executable and pipes")


def fake_osascript(tmp_path: Path, monkeypatch: pytest.MonkeyPatch, body: str) -> None:
    script = tmp_path / "fake-osascript"
    script.write_text(
        f'#!/bin/sh\nexec {shlex.quote(sys.executable)} -c {shlex.quote(body)} "$@"\n',
        encoding="utf-8",
    )
    script.chmod(0o700)
    monkeypatch.setattr(apple_notes, "OSASCRIPT", str(script))


def test_large_stdout_is_stopped_before_child_finishes(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    marker = tmp_path / "finished"
    fake_osascript(
        tmp_path,
        monkeypatch,
        "import os\nfrom pathlib import Path\n"
        f"os.write(1, b'x' * (5 * 1024 * 1024))\nPath({str(marker)!r}).touch()\n",
    )
    monkeypatch.setattr(apple_notes, "MAX_EXPORT_BYTES", 1024)
    with pytest.raises(RuntimeError, match="exceeds"):
        list(apple_notes.fetch(timeout=5))
    assert not marker.exists()


def test_stderr_is_drained_without_blocking_stdout(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    fake_osascript(
        tmp_path,
        monkeypatch,
        "import os\nos.write(2, b'e' * (256 * 1024))\nos.write(1, b'[]')\n",
    )
    monkeypatch.setattr(apple_notes, "MAX_STDERR_BYTES", 1024)
    assert list(apple_notes.fetch(timeout=5)) == []


def test_stdout_exact_byte_limit_is_allowed(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    fake_osascript(tmp_path, monkeypatch, "import os\nos.write(1, b'[]')\n")
    monkeypatch.setattr(apple_notes, "MAX_EXPORT_BYTES", 2)
    assert list(apple_notes.fetch(timeout=5)) == []


def test_fake_exporter_supports_interpreter_path_with_spaces(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    interpreter = tmp_path / "python with spaces"
    interpreter.symlink_to(sys.executable)
    monkeypatch.setattr(sys, "executable", str(interpreter))
    fake_osascript(tmp_path, monkeypatch, "import os\nos.write(1, b'[]')\n")
    assert list(apple_notes.fetch(timeout=5)) == []


def test_real_child_timeout_and_permission_failure_are_reported(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    fake_osascript(tmp_path, monkeypatch, "import time\ntime.sleep(5)\n")
    with pytest.raises(RuntimeError, match="timed out"):
        list(apple_notes.fetch(timeout=1))
    fake_osascript(
        tmp_path,
        monkeypatch,
        "import sys\nsys.stderr.write('Not authorized to send Apple events')\nsys.exit(1)\n",
    )
    with pytest.raises(RuntimeError, match="Automation access to Apple Notes was denied"):
        list(apple_notes.fetch(timeout=5))


def test_exporter_start_error_is_preserved(tmp_path: Path) -> None:
    missing_exporter = tmp_path / "missing-osascript"
    with pytest.raises(FileNotFoundError) as error:
        apple_notes._run_export([str(missing_exporter)], timeout=5)
    assert error.value.filename == str(missing_exporter)


@pytest.mark.parametrize(
    "mode", ["timeout", "overflow", "success", "supervisor-death", "cleanup-stall"]
)
def test_exporter_descendants_are_cleaned_after_every_outcome(
    mode: str, tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    fifo = tmp_path / "descendant.fifo"
    os.mkfifo(fifo)
    fifo_reader = os.open(fifo, os.O_RDONLY | os.O_NONBLOCK)
    ready = tmp_path / "descendant-ready"
    child_pid_file = tmp_path / "descendant-pid"
    exporter_pid_file = tmp_path / "exporter-pid"
    stop_child = tmp_path / "stop-descendant"
    release = tmp_path / "release-exporter"
    child_code = (
        "import os, time\n"
        f"open({str(child_pid_file)!r}, 'w').write(str(os.getpid()))\n"
        f"fifo = os.open({str(fifo)!r}, os.O_WRONLY)\n"
        "os.write(fifo, b'ready')\n"
        f"open({str(ready)!r}, 'w').close()\n"
        + ("os.close(1)\nos.close(2)\n" if mode == "success" else "")
        + f"while not os.path.exists({str(stop_child)!r}): time.sleep(0.01)\n"
    )
    exporter_code = (
        "import os, time\n"
        f"child = os.fork()\n"
        f"if child == 0:\n{''.join('    ' + line for line in child_code.splitlines(keepends=True))}"
        f"deadline = time.monotonic() + 3\n"
        f"while not os.path.exists({str(ready)!r}) and time.monotonic() < deadline: time.sleep(0.01)\n"
        f"open({str(exporter_pid_file)!r}, 'w').write(str(os.getpid()))\n"
        f"while not os.path.exists({str(release)!r}): time.sleep(0.01)\n"
        + ("os.write(1, b'x' * 2048)\n" if mode == "overflow" else "")
        + ("os.write(1, b'[]')\n" if mode == "success" else "")
    )
    fake_osascript(tmp_path, monkeypatch, exporter_code)
    monkeypatch.setattr(apple_notes, "MAX_EXPORT_BYTES", 1024)

    recorded_processes: list[subprocess.Popen[bytes]] = []
    original_popen = apple_notes.subprocess.Popen
    original_socketpair = apple_notes.socket.socketpair
    parent_controls: list[object] = []

    class ControlProxy:
        def __init__(self, endpoint: object, drop_cleanup: bool) -> None:
            self.endpoint = endpoint
            self.drop_cleanup = drop_cleanup

        def fileno(self) -> int:
            return self.endpoint.fileno()  # type: ignore[attr-defined]

        def recv(self, size: int) -> bytes:
            return self.endpoint.recv(size)  # type: ignore[attr-defined]

        def sendall(self, data: bytes) -> None:
            if not (self.drop_cleanup and data == b"K"):
                self.endpoint.sendall(data)  # type: ignore[attr-defined]

        def close(self) -> None:
            self.endpoint.close()  # type: ignore[attr-defined]

    def record_socketpair() -> tuple[ControlProxy, object]:
        parent, child = original_socketpair()
        proxy = ControlProxy(parent, drop_cleanup=mode == "cleanup-stall")
        parent_controls.append(proxy)
        return proxy, child

    def record_popen(*args: object, **kwargs: object) -> subprocess.Popen[bytes]:
        process = original_popen(*args, **kwargs)
        recorded_processes.append(process)
        return process

    monkeypatch.setattr(apple_notes.subprocess, "Popen", record_popen)
    monkeypatch.setattr(apple_notes.socket, "socketpair", record_socketpair)

    class ExportClock:
        """The real time module, with monotonic() shifted forward on demand.

        The timeout and cleanup-stall outcomes need the 5 s export deadline to
        pass. Shifting the exporter's clock past it just before release makes
        the deadline expire on the next wake-up instead of after 5 real
        seconds; every later deadline is measured on the same shifted clock.
        """

        offset = 0.0

        def __getattr__(self, name: str) -> object:
            return getattr(time, name)

        def monotonic(self) -> float:
            return time.monotonic() + self.offset

    export_clock = ExportClock()
    monkeypatch.setattr(apple_notes, "time", export_clock)

    eof_observed = False

    def fifo_reached_eof(timeout: float) -> bool:
        nonlocal eof_observed
        if eof_observed:
            return True
        deadline = time.monotonic() + timeout
        while time.monotonic() < deadline:
            import select

            readable, _, _ = select.select([fifo_reader], [], [], 0.05)
            if not readable:
                continue
            data = os.read(fifo_reader, 4096)
            if not data:
                eof_observed = True
                return True
        return False

    outcome: list[object] = []

    def run_export() -> None:
        try:
            timeout = 3600 if mode == "supervisor-death" else 5
            outcome.append(apple_notes._run_export([apple_notes.OSASCRIPT], timeout=timeout))
        except BaseException as error:
            outcome.append(error)

    runner = threading.Thread(target=run_export)
    runner.start()
    try:
        deadline = time.monotonic() + 3
        while time.monotonic() < deadline and not ready.exists():
            time.sleep(0.01)
        assert ready.exists(), "fixture descendant did not become ready"
        # The exporter records its pid only after it sees `ready`, so wait for it
        # (and the descendant's, which precedes `ready`) rather than racing it.
        while time.monotonic() < deadline and not (
            exporter_pid_file.exists() and exporter_pid_file.read_text().strip()
        ):
            time.sleep(0.01)
        assert exporter_pid_file.exists(), "fixture exporter did not record its pid"
        assert recorded_processes, "supervisor process was not recorded"
        supervisor_pid = recorded_processes[0].pid

        # The supervisor starts in its own session. Snapshot every process in
        # that private group, including the watchdog, before releasing the fake
        # exporter. The ps process runs in the test runner's unrelated group.
        ps = original_popen(
            ["ps", "-axo", "pid=,pgid="], stdout=subprocess.PIPE, stderr=subprocess.PIPE
        )
        ps_output, _ = ps.communicate(timeout=2)
        fixture_pids = {
            int(pid)
            for line in ps_output.decode().splitlines()
            if len(columns := line.split()) == 2
            for pid, pgid in [columns]
            if int(pgid) == supervisor_pid
        }
        exporter_pid = int(exporter_pid_file.read_text())
        child_pid = int(child_pid_file.read_text())
        assert {supervisor_pid, exporter_pid} <= fixture_pids
        assert child_pid in fixture_pids
        assert len(fixture_pids) >= 4, "watchdog was not present in the isolated group"

        if mode == "cleanup-stall":
            monkeypatch.setattr(apple_notes, "SUPERVISOR_CLEANUP_TIMEOUT", 0.2)
        if mode in {"timeout", "cleanup-stall"}:
            # The exporter exits on release and its supervisor reports the exit
            # code, which wakes the export loop to find the deadline passed
            # while the descendant still holds the output pipes.
            export_clock.offset = 3600.0
        release.touch()
        if mode == "timeout":
            runner.join(timeout=7)
            assert isinstance(outcome[0], subprocess.TimeoutExpired)
        elif mode == "overflow":
            runner.join(timeout=7)
            assert isinstance(outcome[0], RuntimeError)
            assert "exceeds" in str(outcome[0])
        elif mode == "success":
            runner.join(timeout=7)
            result = outcome[0]
            assert isinstance(result, subprocess.CompletedProcess)
            assert result.returncode == 0
            assert result.stdout == "[]"
        else:
            # The fake exporter still holds the output pipes, so the supervisor
            # is waiting for cleanup and cannot have been reaped by the runner.
            if mode == "supervisor-death":
                # This is the recorded direct-child Popen handle. The long export
                # timeout and FIFO-held descendant keep it live until this call;
                # the runner cannot wait/reap it before cleanup begins.
                recorded_processes[0].send_signal(signal.SIGKILL)
                runner.join(timeout=32)
                assert isinstance(outcome[0], RuntimeError)
                assert "supervisor exited" in str(outcome[0])
            else:
                runner.join(timeout=7)
                assert isinstance(outcome[0], RuntimeError)
                assert "cleanup did not finish" in str(outcome[0])
        assert not runner.is_alive(), "export runner did not finish"
        if mode == "cleanup-stall":
            # Closing the exact parent-owned socket endpoints wakes both live
            # agents, which then signal their own anchored group.
            for endpoint in parent_controls:
                with contextlib.suppress(OSError):
                    endpoint.close()  # type: ignore[attr-defined]
            recorded_processes[0].wait(timeout=3)

        assert fifo_reached_eof(timeout=2), "the recorded descendant still owns its FIFO"
        assert all(process.returncode is not None for process in recorded_processes)

        for pid in fixture_pids:
            deadline = time.monotonic() + 3
            while time.monotonic() < deadline:
                check = original_popen(
                    ["ps", "-o", "stat=", "-p", str(pid)],
                    stdout=subprocess.PIPE,
                    stderr=subprocess.PIPE,
                )
                status, _ = check.communicate(timeout=2)
                state = status.decode().strip()
                if not state or state.startswith("Z"):
                    break
                time.sleep(0.02)
            else:
                pytest.fail(f"fixture process {pid} remained live in state {state}")
    finally:
        # The fixture descendant polls this marker and exits without signaling a
        # recorded numeric PID. Touch it even when readiness assertions fail so
        # a late-starting child also observes its cleanup request.
        stop_child.touch()
        release.touch()
        for endpoint in parent_controls:
            with contextlib.suppress(OSError):
                endpoint.close()  # type: ignore[attr-defined]
        runner.join(timeout=7)
        if runner.is_alive() and not ready.exists():
            ready_deadline = time.monotonic() + 3
            while runner.is_alive() and not ready.exists() and time.monotonic() < ready_deadline:
                time.sleep(0.01)

        fifo_closed = False
        runner_finished = False
        try:
            fifo_closed = fifo_reached_eof(timeout=3)
        finally:
            runner.join(timeout=7)
            runner_finished = not runner.is_alive()
            os.close(fifo_reader)
        assert fifo_closed, "test fixture descendant did not close its FIFO"
        assert runner_finished, "export runner did not finish during fixture cleanup"


def test_export_cleanup_survives_host_auto_reaping_sigchld_handler(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    fake_osascript(tmp_path, monkeypatch, "import os\nos.write(1, b'[]')\n")
    previous = signal.getsignal(signal.SIGCHLD)
    signal.signal(signal.SIGCHLD, signal.SIG_IGN)
    try:
        result = apple_notes._run_export([apple_notes.OSASCRIPT], timeout=5)
    finally:
        signal.signal(signal.SIGCHLD, previous)
    assert result.returncode == 0
    assert result.stdout == "[]"


def test_watchdog_startup_failure_reaps_its_owned_child(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    control_fd = os.open(os.devnull, os.O_RDONLY)
    original_popen = _apple_notes_supervisor.subprocess.Popen
    children: list[subprocess.Popen[bytes]] = []

    def stalled_watchdog(*_args: object, **_kwargs: object) -> subprocess.Popen[bytes]:
        process = original_popen(
            [sys.executable, "-c", "import time; time.sleep(30)"],
            stdout=subprocess.DEVNULL,
            stderr=subprocess.DEVNULL,
        )
        children.append(process)
        return process

    monkeypatch.setattr(_apple_notes_supervisor.subprocess, "Popen", stalled_watchdog)
    monkeypatch.setattr(_apple_notes_supervisor, "WATCHDOG_START_TIMEOUT", 0.05)
    with pytest.raises(RuntimeError, match="watchdog did not become ready"):
        _apple_notes_supervisor._start_watchdog(control_fd)
    assert len(children) == 1
    assert children[0].returncode is not None


@pytest.mark.parametrize("states", [["Z"], ["Z+", "Z"], []])
def test_group_of_only_exited_members_counts_as_gone(
    states: list[str], monkeypatch: pytest.MonkeyPatch
) -> None:
    # macOS keeps killpg(pgid, 0) succeeding while orphaned members await
    # launchd's reaping; those zombies run no code and pin the PGID.
    monkeypatch.setattr(apple_notes.os, "killpg", lambda _pgid, _signal: None)
    monkeypatch.setattr(apple_notes, "_process_group_states", lambda _pgid, _deadline: states)
    assert apple_notes._wait_for_process_group_gone(4242, time.monotonic() + 1)


@pytest.mark.parametrize("states", [["S"], ["Z", "R+"], None])
def test_group_with_a_live_or_unknown_member_is_not_gone(
    states: list[str] | None, monkeypatch: pytest.MonkeyPatch
) -> None:
    monkeypatch.setattr(apple_notes.os, "killpg", lambda _pgid, _signal: None)
    monkeypatch.setattr(apple_notes, "_process_group_states", lambda _pgid, _deadline: states)
    assert not apple_notes._wait_for_process_group_gone(4242, time.monotonic() + 0.1)


def test_process_group_states_reads_a_real_zombie_group() -> None:
    child = subprocess.Popen([sys.executable, "-c", "pass"], start_new_session=True)
    deadline = time.monotonic() + 5
    while time.monotonic() < deadline:
        states = apple_notes._process_group_states(child.pid, deadline)
        if states == ["Z"] or (states and states[0].startswith("Z")):
            break
        time.sleep(0.02)
    try:
        assert states and all(state.startswith("Z") for state in states)
        assert apple_notes._wait_for_process_group_gone(child.pid, time.monotonic() + 1)
    finally:
        child.wait(timeout=5)
    assert apple_notes._process_group_states(child.pid, time.monotonic() + 5) == []


@pytest.mark.parametrize(
    ("states", "gone"), [([], True), (["Z"], True), (["S"], False), (None, False)]
)
def test_permission_denied_probe_checks_for_live_members(
    states: list[str] | None, gone: bool, monkeypatch: pytest.MonkeyPatch
) -> None:
    # macOS answered killpg(pgid, 0) with EPERM for an exited group that ps
    # showed as empty; a visible live member (another user's reuse) still fails.
    def deny(_pgid: int, _signal: int) -> None:
        raise PermissionError(1, "Operation not permitted")

    monkeypatch.setattr(apple_notes.os, "killpg", deny)
    monkeypatch.setattr(apple_notes, "_process_group_states", lambda _pgid, _deadline: states)
    assert apple_notes._wait_for_process_group_gone(4242, time.monotonic() + 1) is gone
