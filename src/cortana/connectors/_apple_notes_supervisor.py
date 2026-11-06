"""Run Apple Notes export in a private, self-cleaning process group."""

from __future__ import annotations

import contextlib
import json
import os
import selectors
import signal
import socket
import subprocess
import sys

WATCHDOG_START_TIMEOUT = 2


def _send(control: socket.socket, message: dict[str, object]) -> None:
    control.sendall(json.dumps(message).encode("utf-8") + b"\n")


def _kill_group() -> None:
    # This call is made only by a live member of the group, which anchors the
    # PGID until the kernel applies the signal to that same group.
    os.killpg(os.getpgrp(), signal.SIGKILL)


def _start_watchdog(control_fd: int) -> tuple[subprocess.Popen[bytes], int]:
    open_descriptors = {control_fd}
    watchdog: subprocess.Popen[bytes] | None = None

    def close_descriptor(descriptor: int) -> None:
        if descriptor in open_descriptors:
            os.close(descriptor)
            open_descriptors.remove(descriptor)

    try:
        read_fd, write_fd = os.pipe()
        open_descriptors.update((read_fd, write_fd))
        ready_read_fd, ready_write_fd = os.pipe()
        open_descriptors.update((ready_read_fd, ready_write_fd))
        watchdog = subprocess.Popen(
            [
                sys.executable,
                "-m",
                "cortana.connectors._apple_notes_supervisor",
                "--watchdog",
                str(read_fd),
                str(control_fd),
                str(ready_write_fd),
            ],
            stdin=subprocess.DEVNULL,
            stdout=subprocess.DEVNULL,
            stderr=subprocess.DEVNULL,
            pass_fds=(read_fd, control_fd, ready_write_fd),
        )
        close_descriptor(read_fd)
        close_descriptor(ready_write_fd)
        with selectors.DefaultSelector() as selector:
            selector.register(ready_read_fd, selectors.EVENT_READ)
            if not selector.select(WATCHDOG_START_TIMEOUT) or os.read(ready_read_fd, 1) != b"R":
                raise RuntimeError("Apple Notes cleanup watchdog did not become ready")
    except BaseException:
        if watchdog is not None:
            # This process is the watchdog's only parent/reaper; kill and wait
            # through its Popen handle before releasing startup descriptors.
            with contextlib.suppress(ProcessLookupError):
                watchdog.kill()
            with contextlib.suppress(subprocess.TimeoutExpired):
                watchdog.wait(timeout=1)
        for descriptor in tuple(open_descriptors):
            close_descriptor(descriptor)
        raise
    assert watchdog is not None
    close_descriptor(ready_read_fd)
    close_descriptor(control_fd)
    open_descriptors.remove(write_fd)
    return watchdog, write_fd


def _watchdog_main(read_fd: int, control_fd: int, ready_fd: int) -> None:
    """Signal the group on parent cleanup or unexpected supervisor exit."""
    control = socket.socket(fileno=control_fd)
    with selectors.DefaultSelector() as selector:
        selector.register(control, selectors.EVENT_READ, "parent")
        selector.register(read_fd, selectors.EVENT_READ, "supervisor")
        os.write(ready_fd, b"R")
        os.close(ready_fd)
        while True:
            for key, _events in selector.select():
                if key.data == "parent":
                    control.recv(1)
                    _kill_group()
                if not os.read(key.fd, 4096):
                    _kill_group()


def _wait_for_exporter(
    exporter: subprocess.Popen[bytes],
    control: socket.socket,
    cleanup: socket.socket,
    watchdog: subprocess.Popen[bytes],
) -> int:
    with selectors.DefaultSelector() as selector:
        selector.register(control, selectors.EVENT_READ, "result")
        selector.register(cleanup, selectors.EVENT_READ, "cleanup")
        while True:
            returncode = exporter.poll()
            if returncode is not None:
                return returncode
            if watchdog.poll() is not None:
                _kill_group()
            for key, _events in selector.select(0.05):
                channel = control if key.data == "result" else cleanup
                data = channel.recv(1)
                if key.data == "cleanup" or not data:
                    _kill_group()


def _wait_for_cleanup(
    result_control: socket.socket,
    cleanup_control: socket.socket,
    watchdog: subprocess.Popen[bytes],
) -> None:
    with selectors.DefaultSelector() as selector:
        selector.register(result_control, selectors.EVENT_READ, "result")
        selector.register(cleanup_control, selectors.EVENT_READ, "cleanup")
        while True:
            if watchdog.poll() is not None:
                _kill_group()
            for key, _events in selector.select(0.05):
                channel = result_control if key.data == "result" else cleanup_control
                channel.recv(1)
                _kill_group()


def _oserror_details(error: OSError) -> dict[str, object]:
    return {
        "errno": error.errno,
        "strerror": error.strerror,
        "filename": error.filename,
    }


def main() -> None:
    """Run the exporter, report its result, then await bounded cleanup."""
    control = socket.socket(fileno=int(sys.argv[1]))
    cleanup_control = socket.socket(fileno=int(sys.argv[2]))
    watchdog_control_fd = int(sys.argv[3])
    args = sys.argv[5:]
    signal.signal(signal.SIGCHLD, signal.SIG_DFL)

    try:
        watchdog, supervisor_watchdog_fd = _start_watchdog(watchdog_control_fd)
    except OSError as error:
        message: dict[str, object] = {"error": _oserror_details(error)}
        watchdog = None
        supervisor_watchdog_fd = None
    except Exception as error:
        message = {"failure": str(error)}
        watchdog = None
        supervisor_watchdog_fd = None
    else:
        assert watchdog is not None
        try:
            exporter = subprocess.Popen(args)  # noqa: S603
        except OSError as error:
            message = {"error": _oserror_details(error)}
        else:
            message = {
                "returncode": _wait_for_exporter(exporter, control, cleanup_control, watchdog)
            }

    # The exporter inherits these descriptors. Closing the supervisor copies
    # lets the caller observe EOF once the exporter and its descendants close them.
    os.close(1)
    os.close(2)
    try:
        _send(control, message)
        if watchdog is None:
            cleanup_control.recv(1)
            _kill_group()
        assert watchdog is not None
        _wait_for_cleanup(control, cleanup_control, watchdog)
    except OSError:
        _kill_group()
    finally:
        if supervisor_watchdog_fd is not None:
            os.close(supervisor_watchdog_fd)


if __name__ == "__main__":
    if len(sys.argv) > 1 and sys.argv[1] == "--watchdog":
        _watchdog_main(int(sys.argv[2]), int(sys.argv[3]), int(sys.argv[4]))
    else:
        main()
