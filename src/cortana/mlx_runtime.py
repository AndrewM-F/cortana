"""Bounded local IPC client for the app-owned MLX embedding helper."""

from __future__ import annotations

import json
import math
import os
import select
import stat
import subprocess
import threading
import time
from contextlib import suppress
from datetime import UTC, datetime
from pathlib import Path
from typing import Any, NoReturn

MAX_REQUEST_BYTES = 1_048_576
MAX_RESPONSE_BYTES = 65_536
MAX_TEXT_BYTES = 131_072
MAX_CONTEXT_TOKENS = 32_768
MAX_EMBEDDING_DIMENSION = 1_024
DEFAULT_TIMEOUT_SECONDS = 15.0
SHUTDOWN_TIMEOUT_SECONDS = 1.0

_ERROR_MESSAGES = {
    "helper_start_failed": "MLX helper could not start",
    "helper_exited": "MLX helper exited unexpectedly",
    "helper_unavailable": "MLX helper is unavailable",
    "timeout": "MLX helper timed out",
    "request_too_large": "MLX request exceeds its size limit",
    "response_too_large": "MLX response exceeds its size limit",
    "invalid_response": "MLX helper returned an invalid response",
    "model_metadata_mismatch": "MLX model metadata does not match the verified catalog",
    "context_limit": "MLX request exceeds the model context limit",
    "inference_failed": "MLX inference failed",
}


class MLXRuntimeError(RuntimeError):
    """Sanitized, stable failure from the local helper process."""

    def __init__(self, code: str) -> None:
        self.code = code if code in _ERROR_MESSAGES else "inference_failed"
        super().__init__(_ERROR_MESSAGES[self.code])


class NativeInference:
    """Serial, bounded NDJSON client for a verified local MLX helper."""

    def __init__(
        self,
        *,
        helper_path: Path,
        model_directory: Path,
        dimensions: int,
        max_context_tokens: int,
        timeout_seconds: float = DEFAULT_TIMEOUT_SECONDS,
    ) -> None:
        if not helper_path.is_absolute() or not model_directory.is_absolute():
            raise MLXRuntimeError("helper_start_failed")
        try:
            helper_metadata = helper_path.lstat()
        except OSError:
            raise MLXRuntimeError("helper_start_failed") from None
        if not stat.S_ISREG(helper_metadata.st_mode) or not os.access(helper_path, os.X_OK):
            raise MLXRuntimeError("helper_start_failed")
        if (
            isinstance(dimensions, bool)
            or not 1 <= dimensions <= MAX_EMBEDDING_DIMENSION
            or isinstance(max_context_tokens, bool)
            or not 1 <= max_context_tokens <= MAX_CONTEXT_TOKENS
            or not isinstance(timeout_seconds, (int, float))
            or isinstance(timeout_seconds, bool)
            or not math.isfinite(timeout_seconds)
            or not 0 < timeout_seconds <= 300
        ):
            raise MLXRuntimeError("helper_start_failed")

        self._dimensions = dimensions
        self._max_context_tokens = max_context_tokens
        self._timeout_seconds = float(timeout_seconds)
        self._rpc_lock = threading.Lock()
        self._close_lock = threading.Lock()
        self._closed = threading.Event()
        self._broken = threading.Event()
        self._pending = bytearray()
        self._helper_context_limit = 0
        self._memory_snapshot: dict[str, int | str] | None = None
        environment = {
            key: os.environ[key]
            for key in ("PATH", "TMPDIR", "LANG", "LC_ALL")
            if key in os.environ
        }
        environment.setdefault("PATH", "/usr/bin:/bin")
        try:
            self._process = subprocess.Popen(
                [str(helper_path), "--model-dir", str(model_directory)],
                stdin=subprocess.PIPE,
                stdout=subprocess.PIPE,
                stderr=subprocess.DEVNULL,
                bufsize=0,
                env=environment,
            )
        except (OSError, ValueError, subprocess.SubprocessError):
            self._broken.set()
            raise MLXRuntimeError("helper_start_failed") from None

        try:
            if self._process.stdin is None:
                raise MLXRuntimeError("helper_start_failed")
            os.set_blocking(self._process.stdin.fileno(), False)
            ready = self._read_response(time.monotonic() + self._timeout_seconds)
            self._validate_response(ready, "ready")
            self._update_memory(ready)
        except OSError:
            self._broken.set()
            self.close()
            raise MLXRuntimeError("helper_start_failed") from None
        except MLXRuntimeError:
            self._broken.set()
            self.close()
            raise

    @property
    def pid(self) -> int:
        return self._process.pid

    @property
    def is_alive(self) -> bool:
        return not self._closed.is_set() and self._process.poll() is None

    def count_tokens(self, text: str) -> int:
        response = self._rpc("tokenize", text)
        token_count = response.get("token_count")
        if (
            isinstance(token_count, bool)
            or not isinstance(token_count, int)
            or not 1 <= token_count <= self._max_context_tokens
        ):
            raise MLXRuntimeError("context_limit")
        return token_count

    def count_pair_tokens(self, _query: str, _document: str) -> int:
        raise MLXRuntimeError("inference_failed")

    def embed(self, texts: list[str]) -> list[list[float]]:
        vectors: list[list[float]] = []
        for text in texts:
            response = self._rpc("embed", text)
            raw_vector = response.get("embedding")
            if not isinstance(raw_vector, list) or len(raw_vector) != self._dimensions:
                self._break("invalid_response")
            vector: list[float] = []
            for value in raw_vector:
                if isinstance(value, bool) or not isinstance(value, (int, float)):
                    self._break("invalid_response")
                number = float(value)
                if not math.isfinite(number):
                    self._break("invalid_response")
                vector.append(number)
            vectors.append(vector)
        return vectors

    def rerank(self, _pairs: list[tuple[str, str]]) -> list[float]:
        raise MLXRuntimeError("inference_failed")

    def health_snapshot(self) -> dict[str, Any]:
        healthy = self.is_alive and not self._broken.is_set()
        snapshot: dict[str, Any] = {
            "status": "ok" if healthy else "unhealthy",
            "engine": "mlx",
        }
        if self._memory_snapshot is not None:
            snapshot["memory"] = dict(self._memory_snapshot)
        return snapshot

    def close(self) -> None:
        with self._close_lock:
            if self._closed.is_set():
                return
            self._closed.set()
            if self._process.stdin is not None:
                with suppress(OSError):
                    self._process.stdin.close()
            if self._process.poll() is None:
                with suppress(ProcessLookupError):
                    self._process.terminate()
                try:
                    self._process.wait(timeout=SHUTDOWN_TIMEOUT_SECONDS)
                except subprocess.TimeoutExpired:
                    with suppress(ProcessLookupError):
                        self._process.kill()
                    self._process.wait()
            else:
                self._process.wait()
            if self._process.stdout is not None:
                with suppress(OSError):
                    self._process.stdout.close()

    def _rpc(self, operation: str, text: str) -> dict[str, Any]:
        if not isinstance(text, str) or not text:
            raise MLXRuntimeError("inference_failed")
        try:
            encoded_text = text.encode("utf-8")
        except UnicodeEncodeError:
            raise MLXRuntimeError("inference_failed") from None
        if len(encoded_text) > MAX_TEXT_BYTES:
            raise MLXRuntimeError("request_too_large")
        request = (
            json.dumps(
                {"op": operation, "text": text}, ensure_ascii=False, separators=(",", ":")
            ).encode("utf-8")
            + b"\n"
        )
        if len(request) > MAX_REQUEST_BYTES:
            raise MLXRuntimeError("request_too_large")

        with self._rpc_lock:
            if not self.is_alive:
                raise MLXRuntimeError("helper_unavailable")
            try:
                deadline = time.monotonic() + self._timeout_seconds
                self._write_request(request, deadline)
                response = self._read_response(deadline)
                self._validate_response(response, operation)
                self._update_memory(response)
                return response
            except MLXRuntimeError as error:
                if error.code not in {"context_limit", "inference_failed"}:
                    self._break(error.code)
                raise
            except (OSError, ValueError, TypeError):
                self._break("helper_exited")

    def _write_request(self, request: bytes, deadline: float) -> None:
        if self._process.stdin is None:
            raise MLXRuntimeError("helper_exited")
        descriptor = self._process.stdin.fileno()
        offset = 0
        while offset < len(request):
            remaining = deadline - time.monotonic()
            if remaining <= 0:
                raise MLXRuntimeError("timeout")
            try:
                _, writable, _ = select.select([], [descriptor], [], remaining)
            except (OSError, ValueError):
                raise MLXRuntimeError("helper_exited") from None
            if not writable:
                raise MLXRuntimeError("timeout")
            try:
                written = os.write(descriptor, request[offset:])
            except BlockingIOError:
                continue
            if written <= 0:
                raise MLXRuntimeError("helper_exited")
            offset += written

    def _read_response(self, deadline: float | None = None) -> dict[str, Any]:
        if self._process.stdout is None:
            raise MLXRuntimeError("helper_exited")
        if deadline is None:
            deadline = time.monotonic() + self._timeout_seconds
        descriptor = self._process.stdout.fileno()
        while True:
            newline = self._pending.find(b"\n")
            if newline >= 0:
                if newline > MAX_RESPONSE_BYTES:
                    raise MLXRuntimeError("response_too_large")
                line = bytes(self._pending[:newline])
                del self._pending[: newline + 1]
                if line.endswith(b"\r"):
                    line = line[:-1]
                try:
                    response = json.loads(
                        line.decode("utf-8"),
                        object_pairs_hook=_unique_object,
                        parse_constant=_reject_json_constant,
                    )
                except (UnicodeDecodeError, json.JSONDecodeError, ValueError):
                    raise MLXRuntimeError("invalid_response") from None
                if not isinstance(response, dict):
                    raise MLXRuntimeError("invalid_response")
                return response

            if len(self._pending) > MAX_RESPONSE_BYTES:
                raise MLXRuntimeError("response_too_large")
            remaining = deadline - time.monotonic()
            if remaining <= 0:
                raise MLXRuntimeError("timeout")
            if self._process.poll() is not None:
                raise MLXRuntimeError("helper_exited")
            try:
                readable, _, _ = select.select([descriptor], [], [], remaining)
            except (OSError, ValueError):
                raise MLXRuntimeError("helper_exited") from None
            if not readable:
                raise MLXRuntimeError("timeout")
            chunk = os.read(
                descriptor,
                min(4096, MAX_RESPONSE_BYTES + 1 - len(self._pending)),
            )
            if not chunk:
                raise MLXRuntimeError("helper_exited")
            self._pending.extend(chunk)

    def _validate_response(self, response: dict[str, Any], operation: str) -> None:
        if response.get("ok") is not True:
            if set(response) != {"ok", "error"} or not isinstance(response.get("error"), str):
                raise MLXRuntimeError("invalid_response")
            code = response.get("error")
            if code == "CONTEXT_LIMIT":
                raise MLXRuntimeError("context_limit")
            raise MLXRuntimeError("inference_failed")
        context_limit = response.get("context_limit")
        dimension = response.get("dimension")
        if operation == "ready":
            if (
                set(response) != {"ok", "op", "dimension", "context_limit", "memory"}
                or response.get("op") != "ready"
                or isinstance(dimension, bool)
                or not isinstance(dimension, int)
                or dimension != self._dimensions
                or isinstance(context_limit, bool)
                or not isinstance(context_limit, int)
                or context_limit > MAX_CONTEXT_TOKENS
                or context_limit < self._max_context_tokens
            ):
                raise MLXRuntimeError("model_metadata_mismatch")
            self._helper_context_limit = context_limit
            return
        expected = {
            "tokenize": {
                "ok",
                "op",
                "dimension",
                "context_limit",
                "token_count",
                "memory",
            },
            "embed": {
                "ok",
                "op",
                "dimension",
                "context_limit",
                "token_count",
                "embedding",
                "memory",
            },
        }.get(operation)
        token_count = response.get("token_count")
        if (
            expected is None
            or set(response) != expected
            or response.get("op") != operation
            or isinstance(dimension, bool)
            or not isinstance(dimension, int)
            or dimension != self._dimensions
            or isinstance(context_limit, bool)
            or not isinstance(context_limit, int)
            or context_limit > MAX_CONTEXT_TOKENS
            or context_limit < self._max_context_tokens
            or context_limit != self._helper_context_limit
            or isinstance(token_count, bool)
            or not isinstance(token_count, int)
            or not 1 <= token_count <= self._helper_context_limit
        ):
            raise MLXRuntimeError("invalid_response")

    def _update_memory(self, response: dict[str, Any]) -> None:
        memory = response.get("memory")
        keys = {"active_bytes", "cached_bytes", "allocated_bytes", "peak_bytes"}
        if not isinstance(memory, dict) or set(memory) != keys:
            raise MLXRuntimeError("invalid_response")
        if any(
            isinstance(memory[key], bool)
            or not isinstance(memory[key], int)
            or not 0 <= memory[key] <= 2**64 - 1
            for key in keys
        ):
            raise MLXRuntimeError("invalid_response")
        self._memory_snapshot = {
            "type": "mlx_unified_pool",
            "timestamp": datetime.now(UTC).isoformat(timespec="milliseconds"),
            **{key: memory[key] for key in keys},
        }

    def _break(self, code: str) -> NoReturn:
        self._broken.set()
        self.close()
        raise MLXRuntimeError(code)


def _unique_object(pairs: list[tuple[str, Any]]) -> dict[str, Any]:
    result: dict[str, Any] = {}
    for key, value in pairs:
        if key in result:
            raise ValueError("duplicate object key")
        result[key] = value
    return result


def _reject_json_constant(_value: str) -> None:
    raise ValueError("invalid JSON constant")
