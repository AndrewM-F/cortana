from __future__ import annotations

import json
import struct
from collections.abc import Mapping
from typing import Any

import pytest

from cortana.connectors import chat


def frame(value: object, *, opcode: int = 1) -> bytes:
    body = json.dumps(value, separators=(",", ":")).encode("utf-8")
    return struct.pack("<II", opcode, len(body)) + body


class RpcSocket:
    def __init__(
        self,
        *,
        max_read: int = 3,
        handshake_event: Mapping[str, object] | None = None,
        failed_command: str | None = None,
        channel_data: object = None,
        connect_error: bool = False,
    ) -> None:
        self.max_read = max_read
        self.handshake_event = dict(handshake_event or {"evt": "READY"})
        self.failed_command = failed_command
        self.channel_data = {"messages": []} if channel_data is None else channel_data
        self.connect_error = connect_error
        self.incoming = bytearray()
        self.sent: list[tuple[int, dict[str, Any]]] = []
        self.paths: list[str] = []
        self.timeout: float | None = None
        self.closed = False

    def settimeout(self, timeout: float) -> None:
        self.timeout = timeout

    def connect(self, path: str) -> None:
        self.paths.append(path)
        if self.connect_error:
            raise OSError("socket unavailable")

    def sendall(self, wire: bytes) -> None:
        opcode, length = struct.unpack("<II", wire[:8])
        payload = json.loads(wire[8 : 8 + length])
        self.sent.append((opcode, payload))
        if opcode == 0:
            self._queue(self.handshake_event)
            return

        nonce = payload["nonce"]
        self._queue({"evt": "MESSAGE_CREATE", "nonce": "unrelated"})
        if payload["cmd"] == self.failed_command:
            self._queue({"evt": "ERROR", "nonce": nonce})
        elif payload["cmd"] == "GET_CHANNEL":
            self._queue({"evt": "GET_CHANNEL", "nonce": nonce, "data": self.channel_data})
        else:
            self._queue({"evt": payload["cmd"], "nonce": nonce, "data": {}})

    def _queue(self, payload: Mapping[str, object]) -> None:
        self.incoming.extend(frame(payload))

    def recv(self, length: int) -> bytes:
        if not self.incoming:
            return b""
        take = min(length, self.max_read, len(self.incoming))
        result = bytes(self.incoming[:take])
        del self.incoming[:take]
        return result

    def close(self) -> None:
        self.closed = True


class BufferedSocket:
    def __init__(self, incoming: bytes, *, max_read: int = 2) -> None:
        self.incoming = bytearray(incoming)
        self.max_read = max_read

    def recv(self, length: int) -> bytes:
        if not self.incoming:
            return b""
        take = min(length, self.max_read, len(self.incoming))
        result = bytes(self.incoming[:take])
        del self.incoming[:take]
        return result


def test_discord_rpc_connects_and_completes_fragmented_request_frames(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    unavailable = RpcSocket(connect_error=True)
    connected = RpcSocket()
    sockets = iter([unavailable, connected])
    monkeypatch.setattr(chat.socket, "AF_UNIX", 1, raising=False)
    monkeypatch.setattr(chat, "_discord_socket_paths", lambda: ["/missing", "/ready"])
    monkeypatch.setattr(chat.socket, "socket", lambda *_args: next(sockets))

    rpc = chat._DiscordRpc.connect("fixture-client", "fixture-token")
    assert rpc.get_channel("channel-1") == {"messages": []}
    rpc.close()

    assert unavailable.closed
    assert connected.paths == ["/ready"]
    assert connected.timeout == 30
    assert [opcode for opcode, _payload in connected.sent] == [0, 1, 1]
    assert connected.sent[0][1] == {"v": 1, "client_id": "fixture-client"}
    assert connected.sent[1][1]["cmd"] == "AUTHENTICATE"
    assert connected.sent[1][1]["args"] == {"access_token": "fixture-token"}
    assert connected.sent[2][1]["args"] == {"channel_id": "channel-1"}
    assert connected.closed


def test_discord_rpc_connect_reports_last_handshake_failure_and_closes_socket(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    socket = RpcSocket(handshake_event={"evt": "NOT_READY"})
    monkeypatch.setattr(chat.socket, "AF_UNIX", 1, raising=False)
    monkeypatch.setattr(chat, "_discord_socket_paths", lambda: ["/bad-handshake"])
    monkeypatch.setattr(chat.socket, "socket", lambda *_args: socket)

    with pytest.raises(RuntimeError, match=r"Discord Desktop RPC is unavailable.*handshake failed"):
        chat._DiscordRpc.connect("fixture-client", "fixture-token")

    assert socket.closed


def test_discord_rpc_reports_unavailable_when_no_socket_paths_exist(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    monkeypatch.setattr(chat, "_discord_socket_paths", lambda: [])

    with pytest.raises(RuntimeError, match="Discord Desktop RPC is unavailable; start Discord"):
        chat._DiscordRpc.connect("fixture-client", "fixture-token")


def test_discord_socket_paths_reach_flatpak_and_snap_after_native_sockets(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    monkeypatch.setenv("XDG_RUNTIME_DIR", "/run/user/1000")
    for variable in ("TMPDIR", "TMP", "TEMP"):
        monkeypatch.delenv(variable, raising=False)

    paths = chat._discord_socket_paths()

    native = paths.index("/run/user/1000/discord-ipc-0")
    tmp = paths.index("/tmp/discord-ipc-9")
    flatpak = paths.index("/run/user/1000/app/com.discordapp.Discord/discord-ipc-0")
    snap = paths.index("/run/user/1000/snap.discord/discord-ipc-9")
    assert native < flatpak and tmp < flatpak < snap
    assert len(paths) == 40


def test_discord_socket_paths_skip_sandboxed_dirs_without_a_runtime_dir(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    monkeypatch.delenv("XDG_RUNTIME_DIR", raising=False)
    monkeypatch.setenv("TMPDIR", "/var/folders/x/T")
    for variable in ("TMP", "TEMP"):
        monkeypatch.delenv(variable, raising=False)

    paths = chat._discord_socket_paths()

    assert len(paths) == 20
    assert not any("com.discordapp.Discord" in path or "snap.discord" in path for path in paths)


def test_discord_rpc_reports_unavailable_without_unix_socket_support(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    monkeypatch.delattr(chat.socket, "AF_UNIX", raising=False)
    monkeypatch.setattr(chat, "_discord_socket_paths", lambda: ["/synthetic"])

    def socket_must_not_open(*_args: object) -> None:
        pytest.fail("RPC must not open a socket without Unix-socket support")

    monkeypatch.setattr(chat.socket, "socket", socket_must_not_open)
    with pytest.raises(RuntimeError, match="this Python build lacks Unix sockets"):
        chat._DiscordRpc.connect("fixture-client", "fixture-token")


def test_discord_rpc_request_fails_only_for_matching_nonce_error() -> None:
    socket = RpcSocket(failed_command="GET_CHANNEL")

    with pytest.raises(RuntimeError, match="Discord RPC GET_CHANNEL failed"):
        chat._DiscordRpc(socket)._request("GET_CHANNEL", {"channel_id": "channel-1"})

    assert len(socket.sent) == 1
    assert socket.sent[0][0] == chat._DiscordRpc._OP_FRAME


def test_discord_rpc_rejects_non_object_channel_data() -> None:
    socket = RpcSocket(channel_data=[])

    with pytest.raises(RuntimeError, match="invalid channel data"):
        chat._DiscordRpc(socket).get_channel("channel-1")


def test_discord_rpc_frame_reader_reassembles_partial_reads() -> None:
    payload = {"evt": "READY", "data": {"version": 1}}
    rpc = chat._DiscordRpc(BufferedSocket(frame(payload), max_read=2))  # type: ignore[arg-type]

    assert rpc._read() == payload


@pytest.mark.parametrize(
    ("wire", "message"),
    [
        (struct.pack("<II", 0, 0), "unsupported opcode"),
        (struct.pack("<II", 1, 5), "safety limit"),
        (struct.pack("<II", 1, 1) + b"{", "invalid JSON"),
        (struct.pack("<II", 1, 1) + b"\xff", "invalid JSON"),
        (frame([], opcode=1), "invalid JSON"),
    ],
)
def test_discord_rpc_rejects_invalid_response_frames(
    monkeypatch: pytest.MonkeyPatch,
    wire: bytes,
    message: str,
) -> None:
    if "safety limit" in message:
        monkeypatch.setattr(chat._DiscordRpc, "_MAX_FRAME_BYTES", 4)
    rpc = chat._DiscordRpc(BufferedSocket(wire))  # type: ignore[arg-type]

    with pytest.raises(RuntimeError, match=message):
        rpc._read()


def test_discord_rpc_rejects_incomplete_frames_and_oversized_requests(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    rpc = chat._DiscordRpc(BufferedSocket(b"short"))  # type: ignore[arg-type]
    with pytest.raises(RuntimeError, match="connection closed unexpectedly"):
        rpc._read()

    monkeypatch.setattr(chat._DiscordRpc, "_MAX_FRAME_BYTES", 3)
    with pytest.raises(RuntimeError, match="request exceeded the safety limit"):
        chat._DiscordRpc(BufferedSocket(b""))._send(1, {"payload": "large"})  # type: ignore[arg-type]


class PipeFile:
    """A Windows named pipe opened as a file, driven by the same Discord fixture as the socket."""

    def __init__(self, rpc: RpcSocket, *, hang: bool = False) -> None:
        self.rpc = rpc
        self.hang = hang
        self.closed = False
        self.flushed = 0

    def write(self, wire: bytes) -> int:
        self.rpc.sendall(wire)
        return len(wire)

    def flush(self) -> None:
        self.flushed += 1

    def read(self, size: int) -> bytes:
        if self.hang:
            import threading

            threading.Event().wait(5)
            return b""
        return self.rpc.recv(size)

    def close(self) -> None:
        self.closed = True


def test_discord_pipe_names_follow_discord_ipc_numbering() -> None:
    names = chat._discord_pipe_names()

    assert len(names) == 10
    assert names[0] == r"\\.\pipe\discord-ipc-0"
    assert names[9] == r"\\.\pipe\discord-ipc-9"


def test_discord_rpc_connects_over_windows_named_pipes(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    fixture = RpcSocket()
    pipe = PipeFile(fixture)
    opened: list[str] = []

    def open_pipe(path: str, mode: str, buffering: int) -> PipeFile:
        assert (mode, buffering) == ("r+b", 0)
        opened.append(path)
        if path.endswith("discord-ipc-0"):
            raise FileNotFoundError(path)
        return pipe

    monkeypatch.setattr(chat, "_discord_uses_named_pipes", lambda: True)
    monkeypatch.setattr(chat, "open", open_pipe, raising=False)

    def socket_must_not_open(*_args: object) -> None:
        pytest.fail("Windows RPC must not open a Unix socket")

    monkeypatch.setattr(chat.socket, "socket", socket_must_not_open)

    rpc = chat._DiscordRpc.connect("fixture-client", "fixture-token")
    assert rpc.get_channel("channel-1") == {"messages": []}
    rpc.close()

    assert opened == [r"\\.\pipe\discord-ipc-0", r"\\.\pipe\discord-ipc-1"]
    assert [opcode for opcode, _payload in fixture.sent] == [0, 1, 1]
    assert fixture.sent[1][1]["args"] == {"access_token": "fixture-token"}
    assert pipe.flushed == 3
    assert pipe.closed


def test_discord_pipe_read_times_out_and_closes_the_pipe() -> None:
    handle = PipeFile(RpcSocket(), hang=True)
    pipe = chat._DiscordPipe(handle, timeout=0.05)  # type: ignore[arg-type]

    with pytest.raises(TimeoutError, match="did not answer"):
        pipe.recv(8)

    assert handle.closed
