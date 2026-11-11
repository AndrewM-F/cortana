from __future__ import annotations

import os
import signal
import socket
import sys
import threading
from contextlib import ExitStack
from typing import Any

import pytest

from cortana.connectors import _apple_notes_supervisor as supervisor

pytestmark = pytest.mark.skipif(os.name != "posix", reason="requires POSIX pipes and sockets")


class _CleanupRequested(Exception):
    pass


class _FakeProcess:
    def __init__(self, results: list[int | None]) -> None:
        self.results = iter(results)

    def poll(self) -> int | None:
        return next(self.results)


def _raise_cleanup() -> None:
    raise _CleanupRequested


def test_send_encodes_one_json_line() -> None:
    with ExitStack() as stack:
        sender, receiver = socket.socketpair()
        stack.enter_context(sender)
        stack.enter_context(receiver)
        supervisor._send(sender, {"returncode": 7})
        assert receiver.recv(128) == b'{"returncode": 7}\n'


def test_kill_group_uses_the_calling_process_group(monkeypatch: pytest.MonkeyPatch) -> None:
    calls: list[tuple[int, int]] = []
    monkeypatch.setattr(supervisor.os, "getpgrp", lambda: 1234)
    monkeypatch.setattr(supervisor.os, "killpg", lambda group, sig: calls.append((group, sig)))
    supervisor._kill_group()
    assert calls == [(1234, signal.SIGKILL)]


@pytest.mark.parametrize("exit_source", ["parent", "supervisor"])
def test_watchdog_requests_group_cleanup_on_control_eof(
    exit_source: str, monkeypatch: pytest.MonkeyPatch
) -> None:
    monkeypatch.setattr(supervisor, "_kill_group", _raise_cleanup)
    parent, child = socket.socketpair()
    supervisor_read, supervisor_write = os.pipe()
    ready_read, ready_write = os.pipe()
    child_fd = child.detach()
    outcome: list[BaseException] = []

    def run_watchdog() -> None:
        try:
            supervisor._watchdog_main(supervisor_read, child_fd, ready_write)
        except BaseException as error:
            outcome.append(error)

    thread = threading.Thread(target=run_watchdog)
    thread.start()
    try:
        assert os.read(ready_read, 1) == b"R"
        if exit_source == "parent":
            parent.sendall(b"K")
        else:
            os.close(supervisor_write)
            supervisor_write = -1
        thread.join(timeout=2)
        assert not thread.is_alive()
        assert len(outcome) == 1 and isinstance(outcome[0], _CleanupRequested)
    finally:
        parent.close()
        if supervisor_write >= 0:
            os.close(supervisor_write)
        thread.join(timeout=2)
        os.close(supervisor_read)
        os.close(ready_read)


def test_wait_for_exporter_returns_direct_child_status() -> None:
    with ExitStack() as stack:
        result, result_peer = socket.socketpair()
        cleanup, cleanup_peer = socket.socketpair()
        for endpoint in (result, result_peer, cleanup, cleanup_peer):
            stack.enter_context(endpoint)
        direct = _FakeProcess([None, 9])
        watchdog = _FakeProcess([None])
        result_peer.sendall(b"ignored-parent-data")
        assert supervisor._wait_for_exporter(direct, result, cleanup, watchdog) == 9  # type: ignore[arg-type]


@pytest.mark.parametrize("channel", ["result", "cleanup"])
def test_wait_for_exporter_cleans_group_on_parent_exit_or_request(
    channel: str, monkeypatch: pytest.MonkeyPatch
) -> None:
    monkeypatch.setattr(supervisor, "_kill_group", _raise_cleanup)
    result, result_peer = socket.socketpair()
    cleanup, cleanup_peer = socket.socketpair()
    try:
        if channel == "result":
            result_peer.close()
        else:
            cleanup_peer.sendall(b"K")
        with pytest.raises(_CleanupRequested):
            supervisor._wait_for_exporter(
                _FakeProcess([None]),  # type: ignore[arg-type]
                result,
                cleanup,
                _FakeProcess([None]),  # type: ignore[arg-type]
            )
    finally:
        result.close()
        result_peer.close()
        cleanup.close()
        cleanup_peer.close()


def test_wait_for_exporter_cleans_group_if_watchdog_exits(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    monkeypatch.setattr(supervisor, "_kill_group", _raise_cleanup)
    with ExitStack() as stack:
        result, result_peer = socket.socketpair()
        cleanup, cleanup_peer = socket.socketpair()
        for endpoint in (result, result_peer, cleanup, cleanup_peer):
            stack.enter_context(endpoint)
        with pytest.raises(_CleanupRequested):
            supervisor._wait_for_exporter(
                _FakeProcess([None]),  # type: ignore[arg-type]
                result,
                cleanup,
                _FakeProcess([-9]),  # type: ignore[arg-type]
            )


def test_wait_for_cleanup_cleans_group_on_request_or_dead_watchdog(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    monkeypatch.setattr(supervisor, "_kill_group", _raise_cleanup)
    result, result_peer = socket.socketpair()
    cleanup, cleanup_peer = socket.socketpair()
    try:
        cleanup_peer.sendall(b"K")
        with pytest.raises(_CleanupRequested):
            supervisor._wait_for_cleanup(
                result,
                cleanup,
                _FakeProcess([None]),  # type: ignore[arg-type]
            )
    finally:
        result.close()
        result_peer.close()
        cleanup.close()
        cleanup_peer.close()

    with ExitStack() as stack:
        result, result_peer = socket.socketpair()
        cleanup, cleanup_peer = socket.socketpair()
        for endpoint in (result, result_peer, cleanup, cleanup_peer):
            stack.enter_context(endpoint)
        with pytest.raises(_CleanupRequested):
            supervisor._wait_for_cleanup(
                result,
                cleanup,
                _FakeProcess([-9]),  # type: ignore[arg-type]
            )


def test_start_watchdog_ready_handshake_and_oserror_detail(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    original_popen = supervisor.subprocess.Popen
    created: list[object] = []

    class FakeWatchdog:
        pass

    def ready_watchdog(command: list[str], **_kwargs: Any) -> FakeWatchdog:
        os.write(int(command[-1]), b"R")
        process = FakeWatchdog()
        created.append(process)
        return process  # type: ignore[return-value]

    control_fd = os.open(os.devnull, os.O_RDONLY)
    monkeypatch.setattr(supervisor.subprocess, "Popen", ready_watchdog)
    try:
        watchdog, write_fd = supervisor._start_watchdog(control_fd)
        assert watchdog is created[0]
        os.close(write_fd)
    finally:
        monkeypatch.setattr(supervisor.subprocess, "Popen", original_popen)

    assert supervisor._oserror_details(FileNotFoundError(2, "missing", "notes")) == {
        "errno": 2,
        "strerror": "missing",
        "filename": "notes",
    }


def test_main_serializes_watchdog_startup_failure(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    result, result_peer = socket.socketpair()
    cleanup, cleanup_peer = socket.socketpair()
    watchdog, watchdog_peer = socket.socketpair()
    result_fd, cleanup_fd, watchdog_fd = (
        result_peer.detach(),
        cleanup_peer.detach(),
        watchdog_peer.detach(),
    )
    cleanup.sendall(b"K")
    monkeypatch.setattr(
        sys,
        "argv",
        ["_apple_notes_supervisor", str(result_fd), str(cleanup_fd), str(watchdog_fd), "--"],
    )

    def fail_start(control_fd: int) -> Any:
        original_close(control_fd)
        raise RuntimeError("watchdog not ready")

    monkeypatch.setattr(
        supervisor,
        "_start_watchdog",
        fail_start,
    )
    monkeypatch.setattr(supervisor, "_kill_group", _raise_cleanup)
    original_close = os.close

    def safe_close(fd: int) -> None:
        if fd not in (1, 2):
            original_close(fd)

    monkeypatch.setattr(supervisor.os, "close", safe_close)
    try:
        with pytest.raises(_CleanupRequested):
            supervisor.main()
        assert result.recv(128) == b'{"failure": "watchdog not ready"}\n'
    finally:
        result.close()
        cleanup.close()
        watchdog.close()


def test_main_reports_direct_exporter_status(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    result, result_peer = socket.socketpair()
    cleanup, cleanup_peer = socket.socketpair()
    watchdog, watchdog_peer = socket.socketpair()
    descriptors = (result_peer.detach(), cleanup_peer.detach(), watchdog_peer.detach())
    monkeypatch.setattr(
        sys,
        "argv",
        ["_apple_notes_supervisor", *(str(fd) for fd in descriptors), "--", "fake-exporter"],
    )
    write_fd = os.open(os.devnull, os.O_WRONLY)

    def start_watchdog(control_fd: int) -> tuple[_FakeProcess, int]:
        os.close(control_fd)
        return _FakeProcess([None]), write_fd  # type: ignore[return-value]

    monkeypatch.setattr(supervisor, "_start_watchdog", start_watchdog)
    monkeypatch.setattr(supervisor.subprocess, "Popen", lambda _args: _FakeProcess([0]))
    monkeypatch.setattr(supervisor, "_wait_for_exporter", lambda *_args: 17)
    monkeypatch.setattr(
        supervisor,
        "_wait_for_cleanup",
        lambda *_args: (_ for _ in ()).throw(_CleanupRequested()),
    )
    original_close = os.close

    def safe_close(fd: int) -> None:
        if fd not in (1, 2):
            original_close(fd)

    monkeypatch.setattr(supervisor.os, "close", safe_close)
    try:
        with pytest.raises(_CleanupRequested):
            supervisor.main()
        assert result.recv(128) == b'{"returncode": 17}\n'
    finally:
        result.close()
        cleanup.close()
        watchdog.close()


def test_main_serializes_watchdog_oserror(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    result, result_peer = socket.socketpair()
    cleanup, cleanup_peer = socket.socketpair()
    watchdog, watchdog_peer = socket.socketpair()
    result_fd, cleanup_fd, watchdog_fd = (
        result_peer.detach(),
        cleanup_peer.detach(),
        watchdog_peer.detach(),
    )
    cleanup.sendall(b"K")
    monkeypatch.setattr(
        sys,
        "argv",
        ["_apple_notes_supervisor", str(result_fd), str(cleanup_fd), str(watchdog_fd), "--"],
    )
    original_close = os.close

    def fail_start(control_fd: int) -> Any:
        original_close(control_fd)
        raise OSError(2, "python unavailable", "python")

    monkeypatch.setattr(supervisor, "_start_watchdog", fail_start)
    monkeypatch.setattr(supervisor, "_kill_group", _raise_cleanup)

    def safe_close(fd: int) -> None:
        if fd not in (1, 2):
            original_close(fd)

    monkeypatch.setattr(supervisor.os, "close", safe_close)
    try:
        with pytest.raises(_CleanupRequested):
            supervisor.main()
        assert result.recv(256) == (
            b'{"error": {"errno": 2, "strerror": "python unavailable", "filename": "python"}}\n'
        )
    finally:
        result.close()
        cleanup.close()
        watchdog.close()
