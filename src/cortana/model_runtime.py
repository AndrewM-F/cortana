"""Offline-only, local model inference adapter for the supervised runtime child."""

from __future__ import annotations

import hashlib
import hmac
import http.server
import importlib
import ipaddress
import json
import math
import numbers
import os
import platform
import re
import secrets
import signal
import socket
import socketserver
import stat
import sys
import threading
import time
import urllib.parse
from collections.abc import Callable, Iterator
from contextlib import ExitStack, contextmanager, suppress
from dataclasses import dataclass
from itertools import islice
from pathlib import Path
from typing import Any, Protocol, cast

from .mlx_runtime import MLXRuntimeError

MAX_CONTEXT_TOKENS = 32_768
MAX_EMBED_BATCH = 32
MAX_RERANK_DOCUMENTS = 128
MAX_TEXT_BYTES = 16 * 1024
MAX_TOTAL_TEXT_BYTES = 512 * 1024
MAX_BODY_BYTES = 1024 * 1024
MAX_EMBEDDING_VALUES_PER_RESPONSE = 131_072
MAX_RESPONSE_BYTES = 8 * 1024 * 1024
MAX_ARTIFACT_ENTRIES = 4096
MAX_ARTIFACT_DEPTH = 20
MAX_ACTIVE_REQUESTS = 8
REQUEST_TIMEOUT_SECONDS = 15


class Inference(Protocol):
    def count_tokens(self, text: str) -> int: ...

    def count_pair_tokens(self, query: str, document: str) -> int: ...

    def embed(self, texts: list[str]) -> Any: ...

    def rerank(self, pairs: list[tuple[str, str]]) -> Any: ...


@dataclass(frozen=True)
class ManagedModelIdentity:
    contract_version: str
    catalog_digest: str
    model_id: str
    source_revision: str
    quantization: str
    runtime: str
    backend: str
    task: str
    dimensions: int | None
    max_tokens: int

    @classmethod
    def from_json(cls, raw: str) -> ManagedModelIdentity:
        if len(raw.encode("utf-8")) > 16 * 1024:
            raise ValueError("managed model identity exceeds its limit")
        value = json.loads(
            raw, object_pairs_hook=_unique_json_object, parse_constant=_reject_json_constant
        )
        if not isinstance(value, dict):
            raise ValueError("managed model identity must be an object")
        try:
            return cls(**value)
        except TypeError as error:
            raise ValueError("managed model identity fields are invalid") from error

    def __post_init__(self) -> None:
        strings = (
            self.contract_version,
            self.catalog_digest,
            self.model_id,
            self.source_revision,
            self.quantization,
            self.runtime,
            self.backend,
            self.task,
        )
        if any(type(value) is not str for value in strings):
            raise ValueError("managed model identity fields are invalid")
        if (
            self.contract_version != "cortana.managed-model.v1"
            or not re.fullmatch(r"[0-9a-f]{64}", self.catalog_digest)
            or not re.fullmatch(r"(?:[0-9a-f]{40}|[0-9a-f]{64})", self.source_revision)
            or len(self.model_id) > 128
            or not re.fullmatch(
                r"[A-Za-z0-9][A-Za-z0-9._-]*(?:/[A-Za-z0-9][A-Za-z0-9._-]*)*", self.model_id
            )
            or not re.fullmatch(r"[a-z0-9_-]{1,32}", self.quantization)
            or not re.fullmatch(r"[a-z0-9._-]{1,64}", self.runtime)
            or self.backend not in {"cpu", "metal", "cuda", "rocm", "vulkan", "openvino", "mlx"}
            or self.task not in {"embed", "rerank"}
            or type(self.max_tokens) is not int
            or not 1 <= self.max_tokens <= MAX_CONTEXT_TOKENS
            or (
                self.task == "embed"
                and (type(self.dimensions) is not int or not 1 <= self.dimensions <= 65_536)
            )
            or (self.task == "rerank" and self.dimensions is not None)
        ):
            raise ValueError("managed model identity is invalid")

    @property
    def model_alias(self) -> str:
        fields = [
            self.contract_version,
            self.catalog_digest,
            self.model_id,
            self.source_revision,
            self.quantization,
            self.runtime,
            self.backend,
            self.task,
            self.dimensions,
            self.max_tokens,
        ]
        digest = hashlib.sha256(
            json.dumps(fields, separators=(",", ":")).encode("utf-8")
        ).hexdigest()
        return f"cortana-managed/{digest}"


@dataclass(frozen=True)
class RuntimeConfig:
    role: str
    model_id: str
    artifact_dir: Path
    dimensions: int | None
    max_context_tokens: int
    auth_token: str
    device: str
    engine: str = "sentence-transformers"
    helper_path: Path | None = None
    managed_identity: ManagedModelIdentity | None = None

    @classmethod
    def from_environment(cls) -> RuntimeConfig:
        role = _required_environment("CORTANA_MODEL_ROLE")
        dimensions_raw = os.environ.get("CORTANA_MODEL_DIMENSIONS")
        if role == "embed":
            if (
                dimensions_raw is None
                or not dimensions_raw.isascii()
                or not dimensions_raw.isdigit()
            ):
                raise ValueError("embedding dimensions are required")
            dimensions: int | None = int(dimensions_raw)
        elif role == "rerank":
            if dimensions_raw is not None:
                raise ValueError("rerank models do not declare dimensions")
            dimensions = None
        else:
            raise ValueError("model runtime role is invalid")
        max_tokens_raw = _required_environment("CORTANA_MODEL_MAX_TOKENS")
        port_raw = _required_environment("CORTANA_RUNTIME_PORT")
        if not max_tokens_raw.isascii() or not max_tokens_raw.isdigit():
            raise ValueError("model context limit is invalid")
        if not port_raw.isascii() or not port_raw.isdigit():
            raise ValueError("model runtime port is invalid")
        port = int(port_raw)
        if not 1 <= port <= 65_535:
            raise ValueError("model runtime port is invalid")
        _validate_loopback_host(_required_environment("CORTANA_RUNTIME_HOST"))
        engine = os.environ.get("CORTANA_MODEL_ENGINE", "sentence-transformers")
        helper_path_raw = os.environ.get("CORTANA_MODEL_HELPER_PATH")
        identity_raw = os.environ.get("CORTANA_MODEL_IDENTITY")
        return cls(
            role=role,
            model_id=_required_environment("CORTANA_MODEL_ID"),
            artifact_dir=Path(_required_environment("CORTANA_MODEL_ARTIFACT_DIR")),
            dimensions=dimensions,
            max_context_tokens=int(max_tokens_raw),
            auth_token=_required_environment("CORTANA_RUNTIME_TOKEN"),
            device=_required_environment("CORTANA_RUNTIME_DEVICE"),
            engine=engine,
            helper_path=Path(helper_path_raw) if helper_path_raw is not None else None,
            managed_identity=ManagedModelIdentity.from_json(identity_raw)
            if identity_raw is not None
            else None,
        )

    def __post_init__(self) -> None:
        if self.engine not in {"sentence-transformers", "mlx"}:
            raise ValueError("model runtime engine is invalid")
        if self.role not in {"embed", "rerank"}:
            raise ValueError("model runtime role is invalid")
        if not re.fullmatch(
            r"[A-Za-z0-9][A-Za-z0-9._-]{0,127}(?:/[A-Za-z0-9][A-Za-z0-9._-]{0,127})*",
            self.model_id,
        ):
            raise ValueError("model identity is invalid")
        if not isinstance(self.artifact_dir, Path) or not self.artifact_dir.is_absolute():
            raise ValueError("model artifact directory must be an absolute local path")
        if self.role == "embed":
            if self.dimensions is None or not 1 <= self.dimensions <= 65_536:
                raise ValueError("embedding model dimensions are invalid")
        elif self.dimensions is not None:
            raise ValueError("rerank models do not declare dimensions")
        if not 1 <= self.max_context_tokens <= MAX_CONTEXT_TOKENS:
            raise ValueError("model context limit is invalid")
        if (
            len(self.auth_token) < 43
            or not self.auth_token.isascii()
            or not re.fullmatch(r"[A-Za-z0-9_-]+", self.auth_token)
        ):
            raise ValueError("runtime token must be a strong URL-safe secret")
        if self.engine == "mlx":
            if sys.platform != "darwin" or platform.machine() not in {"arm64", "aarch64"}:
                raise ValueError("MLX runtime is supported only on Apple Silicon macOS")
            if self.role != "embed":
                raise ValueError("MLX runtime supports embedding models only")
            if self.device != "mps":
                raise ValueError("MLX runtime requires the Apple GPU device")
            if not isinstance(self.helper_path, Path) or not self.helper_path.is_absolute():
                raise ValueError("verified MLX helper path must be absolute")
        else:
            if self.helper_path is not None:
                raise ValueError("MLX helper path is only valid for the MLX engine")
            if not re.fullmatch(r"(?:cpu|mps|cuda(?::[0-9]+)?)", self.device):
                raise ValueError("model device is invalid")
        if self.managed_identity is not None:
            identity = self.managed_identity
            backends = (
                {"mlx"}
                if self.engine == "mlx"
                else {"cpu"}
                if self.device == "cpu"
                else {"metal"}
                if self.device == "mps"
                else {"cuda", "rocm"}
            )
            if (
                identity.model_id != self.model_id
                or identity.task != self.role
                or identity.dimensions != self.dimensions
                or identity.max_tokens != self.max_context_tokens
                or identity.runtime != self.engine
                or identity.backend not in backends
            ):
                raise ValueError("managed identity does not match the model runtime")

    @property
    def served_model_id(self) -> str:
        return self.model_id if self.managed_identity is None else self.managed_identity.model_alias


class _SentenceTransformerInference:
    def __init__(self, model: Any, max_context_tokens: int) -> None:
        self.model = model
        self.tokenizer = model.tokenizer
        self.max_context_tokens = max_context_tokens

    def count_tokens(self, text: str) -> int:
        return len(self.tokenizer.encode(text, add_special_tokens=True, truncation=False))

    def count_pair_tokens(self, query: str, document: str) -> int:
        return len(
            self.tokenizer.encode(query, document, add_special_tokens=True, truncation=False)
        )

    def embed(self, texts: list[str]) -> Any:
        return self.model.encode(
            texts,
            batch_size=1,
            show_progress_bar=False,
            convert_to_numpy=True,
            normalize_embeddings=False,
        )

    def rerank(self, pairs: list[tuple[str, str]]) -> Any:
        return self.model.predict(
            pairs,
            batch_size=1,
            show_progress_bar=False,
            convert_to_numpy=True,
        )


def _validate_artifact_directory(path: Path) -> Path:
    if not path.is_absolute():
        raise ValueError("model artifact directory must be absolute")
    try:
        root_metadata = path.lstat()
    except OSError as error:
        raise ValueError("verified local model artifacts are unavailable") from error
    if not stat.S_ISDIR(root_metadata.st_mode):
        raise ValueError("verified local model artifacts must be a real directory")

    entries = 0
    pending = [(path, 0)]
    while pending:
        directory, depth = pending.pop()
        if depth > MAX_ARTIFACT_DEPTH:
            raise ValueError("model artifact directory is too deep")
        try:
            children = os.scandir(directory)
        except OSError as error:
            raise ValueError("verified local model artifacts are unreadable") from error
        with children:
            for child in children:
                entries += 1
                if entries > MAX_ARTIFACT_ENTRIES:
                    raise ValueError("model artifact directory contains too many files")
                try:
                    metadata = child.stat(follow_symlinks=False)
                except OSError as error:
                    raise ValueError("verified local model artifact is unreadable") from error
                if stat.S_ISLNK(metadata.st_mode):
                    raise ValueError("verified local model artifacts cannot contain symlinks")
                if stat.S_ISDIR(metadata.st_mode):
                    pending.append((Path(child.path), depth + 1))
                elif not stat.S_ISREG(metadata.st_mode):
                    raise ValueError("verified local model artifacts must be regular files")
    return path


def load_local_inference(
    config: RuntimeConfig, *, helper_timeout_seconds: float = 15.0
) -> Inference:
    """Load inference strictly from the caller's verified local files."""
    artifact_dir = _validate_artifact_directory(config.artifact_dir)
    os.environ["HF_HUB_OFFLINE"] = "1"
    os.environ["TRANSFORMERS_OFFLINE"] = "1"
    os.environ["HF_DATASETS_OFFLINE"] = "1"
    if config.engine == "mlx":
        from .mlx_runtime import NativeInference

        assert config.helper_path is not None
        return NativeInference(
            helper_path=config.helper_path,
            model_directory=artifact_dir,
            dimensions=int(config.dimensions or 0),
            max_context_tokens=config.max_context_tokens,
            timeout_seconds=helper_timeout_seconds,
        )
    try:
        sentence_transformers = importlib.import_module("sentence_transformers")
    except ImportError as error:
        raise RuntimeError("optional SentenceTransformers runtime is not installed") from error

    common = {
        "device": config.device,
        "backend": "torch",
        "trust_remote_code": False,
        "local_files_only": True,
    }
    if config.role == "embed":
        model = sentence_transformers.SentenceTransformer(str(artifact_dir), **common)
        dimension = model.get_sentence_embedding_dimension()
        if dimension != config.dimensions:
            raise ValueError(
                "local embedder dimension does not match its verified catalog metadata"
            )
        model_limit = getattr(model, "max_seq_length", None)
        if not isinstance(model_limit, int) or config.max_context_tokens > model_limit:
            raise ValueError("requested context limit exceeds the local embedder limit")
        model.max_seq_length = config.max_context_tokens
    else:
        model = sentence_transformers.CrossEncoder(
            str(artifact_dir), max_length=config.max_context_tokens, **common
        )
    return _SentenceTransformerInference(model, config.max_context_tokens)


class ModelRuntime:
    """One identity-bound embedding or reranking model in a supervised child."""

    def __init__(self, config: RuntimeConfig, *, inference: Inference | None = None) -> None:
        self.config = config
        self._inference = inference if inference is not None else load_local_inference(config)
        self._inference_slot = threading.Lock()
        self._failed = threading.Event()

    @classmethod
    def from_local(cls, config: RuntimeConfig) -> ModelRuntime:
        return cls(config)

    def health_snapshot(self) -> dict[str, Any]:
        if self._failed.is_set():
            return {"status": "error", "reason": "request_deadline"}
        snapshot = getattr(self._inference, "health_snapshot", None)
        if callable(snapshot):
            return cast(dict[str, Any], snapshot())
        return {"status": "ok"}

    def close(self) -> None:
        close = getattr(self._inference, "close", None)
        if callable(close):
            close()

    def embed(self, texts: list[str]) -> list[list[float]]:
        return self._embed_with_usage(texts)[0]

    def _embed_with_usage(self, texts: list[str]) -> tuple[list[list[float]], int]:
        if self._failed.is_set():
            raise _InferenceFailed
        if self.config.role != "embed":
            raise _InvalidRequest("runtime role does not support embeddings")
        self._validate_texts(texts, MAX_EMBED_BATCH)
        if len(texts) * int(self.config.dimensions or 0) > MAX_EMBEDDING_VALUES_PER_RESPONSE:
            raise _InvalidRequest("embedding response would exceed its size limit")
        with _translate_inference_errors():
            counts = [self._inference.count_tokens(text) for text in texts]
        if any(count <= 0 or count > self.config.max_context_tokens for count in counts):
            raise _InvalidRequest("input exceeds the model context limit")
        with _translate_inference_errors():
            raw = self._inference.embed(texts)
        rows = _bounded_model_values(raw, len(texts))
        if len(rows) != len(texts):
            raise _InvalidModelResult("embedding model returned an invalid result count")
        result: list[list[float]] = []
        for row in rows:
            values = [
                self._finite_float(value)
                for value in _bounded_model_values(row, int(self.config.dimensions or 0))
            ]
            if len(values) != self.config.dimensions:
                raise _InvalidModelResult("embedding model returned an invalid dimension")
            result.append(values)
        return result, sum(counts)

    def rerank(self, query: str, documents: list[str], top_n: int) -> list[dict[str, float | int]]:
        return self._rerank_with_usage(query, documents, top_n)[0]

    def _rerank_with_usage(
        self, query: str, documents: list[str], top_n: int
    ) -> tuple[list[dict[str, float | int]], int]:
        if self._failed.is_set():
            raise _InferenceFailed
        if self.config.role != "rerank":
            raise _InvalidRequest("runtime role does not support reranking")
        self._validate_texts([query, *documents], MAX_RERANK_DOCUMENTS + 1)
        if not documents or not 1 <= top_n <= len(documents):
            raise _InvalidRequest("rerank document count or top_n is invalid")
        with _translate_inference_errors():
            counts = [self._inference.count_pair_tokens(query, document) for document in documents]
        if any(count <= 0 or count > self.config.max_context_tokens for count in counts):
            raise _InvalidRequest("input exceeds the model context limit")
        with _translate_inference_errors():
            raw = self._inference.rerank([(query, document) for document in documents])
        raw_scores = _bounded_model_values(raw, len(documents))
        if len(raw_scores) != len(documents):
            raise _InvalidModelResult("reranker returned an invalid result count")
        scored = [
            {"index": index, "relevance_score": self._finite_float(score)}
            for index, score in enumerate(raw_scores)
        ]
        scored.sort(key=lambda item: (-float(item["relevance_score"]), int(item["index"])))
        return scored[:top_n], sum(counts)

    def _validate_texts(self, texts: list[str], max_count: int) -> None:
        if not 1 <= len(texts) <= max_count:
            raise _InvalidRequest("request item count is invalid")
        total = 0
        for text in texts:
            if not isinstance(text, str) or not text:
                raise _InvalidRequest("request text is invalid")
            size = len(text.encode("utf-8"))
            if size > MAX_TEXT_BYTES:
                raise _InvalidRequest("request text exceeds its size limit")
            total += size
            if total > MAX_TOTAL_TEXT_BYTES:
                raise _InvalidRequest("request text batch exceeds its size limit")

    @staticmethod
    def _finite_float(value: Any) -> float:
        if isinstance(value, bool) or not isinstance(value, numbers.Real):
            raise _InvalidModelResult("model returned a non-numeric value")
        try:
            result = float(value)
        except (OverflowError, ValueError) as error:
            raise _InvalidModelResult from error
        if not math.isfinite(result):
            raise _InvalidModelResult("model returned a non-finite value")
        return result

    def make_server(
        self,
        host: str,
        port: int,
        *,
        on_inference_timeout: Callable[[], None] | None = None,
    ) -> _BoundedThreadingHTTPServer:
        address = _validate_loopback_host(host)
        if isinstance(port, bool) or not isinstance(port, int) or not 0 <= port <= 65_535:
            raise ValueError("model runtime port is invalid")
        server_type = (
            _IPv6BoundedThreadingHTTPServer if address.version == 6 else _BoundedThreadingHTTPServer
        )
        return server_type((host, port), _RuntimeRequestHandler, self, on_inference_timeout)


class _BoundedThreadingHTTPServer(socketserver.ThreadingMixIn, http.server.HTTPServer):
    daemon_threads = True
    block_on_close = True
    request_queue_size = 16

    def __init__(
        self,
        address: tuple[str, int],
        handler: type[http.server.BaseHTTPRequestHandler],
        runtime: ModelRuntime,
        on_inference_timeout: Callable[[], None] | None,
    ) -> None:
        self.runtime = runtime
        self.on_inference_timeout = on_inference_timeout
        self._request_slots = threading.BoundedSemaphore(MAX_ACTIVE_REQUESTS)
        super().__init__(address, handler, bind_and_activate=True)

    def get_request(self) -> tuple[socket.socket, Any]:
        request, address = super().get_request()
        request.settimeout(REQUEST_TIMEOUT_SECONDS)
        return request, address

    def server_close(self) -> None:
        try:
            super().server_close()
        finally:
            self.runtime.close()

    def process_request(
        self, request: socket.socket | tuple[bytes, socket.socket], client_address: Any
    ) -> None:
        if not self._request_slots.acquire(blocking=False):
            request_socket = request if isinstance(request, socket.socket) else request[1]
            with suppress(OSError):
                request_socket.sendall(
                    b"HTTP/1.1 503 Service Unavailable\r\n"
                    b"Content-Length: 0\r\nConnection: close\r\n\r\n"
                )
            self.shutdown_request(request)
            return
        try:
            super().process_request(request, client_address)
        except BaseException:
            self._request_slots.release()
            raise

    def process_request_thread(
        self, request: socket.socket | tuple[bytes, socket.socket], client_address: Any
    ) -> None:
        try:
            super().process_request_thread(request, client_address)
        finally:
            self._request_slots.release()

    def handle_error(
        self, request: socket.socket | tuple[bytes, socket.socket], client_address: Any
    ) -> None:
        # Do not let HTTP parsing or broken clients write request material to stderr.
        del request, client_address


class _IPv6BoundedThreadingHTTPServer(_BoundedThreadingHTTPServer):
    address_family = socket.AF_INET6


class _RuntimeRequestHandler(http.server.BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"
    server_version = "CortanaModelRuntime"
    sys_version = ""

    def setup(self) -> None:
        super().setup()
        self._deadline_lock = threading.Lock()
        self._request_finished = False
        self._request_expired = False
        self._inference_active = False
        self._deadline_at = time.monotonic() + REQUEST_TIMEOUT_SECONDS
        self._deadline_timer = threading.Timer(REQUEST_TIMEOUT_SECONDS, self._expire_request)
        self._deadline_timer.daemon = True
        self._deadline_timer.start()

    def finish(self) -> None:
        with self._deadline_lock:
            self._request_finished = True
            self._inference_active = False
        self._deadline_timer.cancel()
        super().finish()

    def _expire_request(self) -> None:
        with self._deadline_lock:
            if self._request_finished:
                return
            self._request_expired = True
            active = self._inference_active
        if active:
            self.runtime._failed.set()
        with suppress(OSError):
            self.connection.shutdown(socket.SHUT_RDWR)
        if active:
            callback = cast(_BoundedThreadingHTTPServer, self.server).on_inference_timeout
            if callback is not None:
                callback()
            self.runtime.close()

    def _begin_inference(self) -> bool:
        with self._deadline_lock:
            if (
                self._request_expired
                or time.monotonic() >= self._deadline_at
                or self.runtime._failed.is_set()
            ):
                return False
            self._inference_active = True
            return True

    @property
    def runtime(self) -> ModelRuntime:
        return cast(_BoundedThreadingHTTPServer, self.server).runtime

    def log_message(self, _format: str, *args: Any) -> None:
        # BaseHTTPRequestHandler logs the request line, including path and query.
        return

    def handle_expect_100(self) -> bool:
        self._respond(417, _error("expectation_failed", "Expect headers are unsupported"))
        return False

    def do_GET(self) -> None:
        if not self._valid_peer_and_host():
            return
        path = urllib.parse.urlsplit(self.path)
        if path.path == "/health" and not path.query and not path.fragment:
            health = self.runtime.health_snapshot()
            status = 200 if health.get("status") == "ok" else 503
            self._respond(status, health)
        else:
            self._respond(404, _error("not_found", "Not found"))

    def do_POST(self) -> None:
        if not self._valid_peer_and_host():
            return
        if not self._authorized():
            self._respond(401, _error("authentication_error", "Unauthorized"))
            return
        if self.runtime._failed.is_set():
            self._respond(503, _error("model_unavailable", "Model runtime is unavailable"))
            return
        path = urllib.parse.urlsplit(self.path)
        if path.query or path.fragment:
            self._respond(404, _error("not_found", "Not found"))
            return
        try:
            payload = self._read_json_body()
        except ValueError:
            self._respond(400, _error("invalid_request_error", "Invalid request"))
            return

        if path.path not in {"/v1/embeddings", "/v1/rerank"}:
            self._respond(404, _error("not_found", "Not found"))
            return
        if not self.runtime._inference_slot.acquire(blocking=False):
            self._respond(503, _error("model_busy", "Model runtime is busy"))
            return
        try:
            if not self._begin_inference():
                status = 503
                response = _error("request_expired", "Model request deadline exceeded")
            else:
                status = 200
                response = (
                    self._embeddings(payload)
                    if path.path == "/v1/embeddings"
                    else self._rerank(payload)
                )
        except _ModelMismatch:
            status = 409
            response = _error("model_conflict", "Requested model does not match this runtime")
        except _InvalidRequest:
            status = 400
            response = _error("invalid_request_error", "Invalid request")
        except Exception:
            status = 500
            response = _error("server_error", "Model inference failed")
        finally:
            with self._deadline_lock:
                self._inference_active = False
            self.runtime._inference_slot.release()
        # A client may send its next request as soon as it sees this response.
        self._respond(status, response)

    def _valid_peer_and_host(self) -> bool:
        try:
            peer = ipaddress.ip_address(self.client_address[0])
        except (ValueError, TypeError):
            self._respond(403, _error("forbidden", "Loopback access required"))
            return False
        hosts = self.headers.get_all("Host", [])
        expected = _authority(cast(_BoundedThreadingHTTPServer, self.server).server_address)
        if not peer.is_loopback or len(hosts) != 1 or hosts[0] != expected:
            self._respond(421, _error("misdirected_request", "Invalid local request host"))
            return False
        return True

    def _authorized(self) -> bool:
        values = self.headers.get_all("Authorization", [])
        if len(values) != 1:
            return False
        expected = f"Bearer {self.runtime.config.auth_token}"
        return hmac.compare_digest(values[0].encode("utf-8"), expected.encode("utf-8"))

    def _read_json_body(self) -> dict[str, Any]:
        if self.headers.get_all("Transfer-Encoding"):
            raise ValueError("transfer encoding is unsupported")
        content_types = self.headers.get_all("Content-Type", [])
        if len(content_types) != 1:
            raise ValueError("content type is invalid")
        content_type, _, parameters = content_types[0].partition(";")
        if content_type.strip().lower() != "application/json":
            raise ValueError("content type is invalid")
        if parameters and parameters.strip().lower() not in {
            "charset=utf-8",
            'charset="utf-8"',
        }:
            raise ValueError("content type charset is invalid")
        lengths = self.headers.get_all("Content-Length", [])
        if len(lengths) != 1 or not lengths[0].isascii() or not lengths[0].isdigit():
            raise ValueError("content length is invalid")
        length = int(lengths[0])
        if not 1 <= length <= MAX_BODY_BYTES:
            raise ValueError("request body size is invalid")
        body = self.rfile.read(length)
        if len(body) != length:
            raise ValueError("request body is truncated")
        try:
            value = json.loads(
                body,
                object_pairs_hook=_unique_json_object,
                parse_constant=_reject_json_constant,
            )
        except (UnicodeDecodeError, json.JSONDecodeError, ValueError) as error:
            raise ValueError("request body is invalid JSON") from error
        if not isinstance(value, dict):
            raise ValueError("request body must be an object")
        return value

    def _embeddings(self, payload: dict[str, Any]) -> dict[str, Any]:
        if self.runtime.config.role != "embed":
            raise _ModelMismatch
        if set(payload) - {"model", "input", "encoding_format"}:
            raise _InvalidRequest("request fields are invalid")
        if payload.get("model") != self.runtime.config.served_model_id:
            raise _ModelMismatch
        if payload.get("encoding_format", "float") != "float":
            raise _InvalidRequest("encoding format is unsupported")
        inputs = payload.get("input")
        texts = [inputs] if isinstance(inputs, str) else inputs
        if not isinstance(texts, list) or not all(isinstance(text, str) for text in texts):
            raise _InvalidRequest("input must be text or a list of text")
        vectors, tokens = self.runtime._embed_with_usage(texts)
        return {
            "object": "list",
            "data": [
                {"object": "embedding", "index": index, "embedding": vector}
                for index, vector in enumerate(vectors)
            ],
            "model": self.runtime.config.served_model_id,
            "usage": {"prompt_tokens": tokens, "total_tokens": tokens},
        }

    def _rerank(self, payload: dict[str, Any]) -> dict[str, Any]:
        if self.runtime.config.role != "rerank":
            raise _ModelMismatch
        if set(payload) - {"model", "query", "documents", "top_n"}:
            raise _InvalidRequest("request fields are invalid")
        if payload.get("model") != self.runtime.config.served_model_id:
            raise _ModelMismatch
        query = payload.get("query")
        documents = payload.get("documents")
        if (
            not isinstance(query, str)
            or not isinstance(documents, list)
            or not all(isinstance(document, str) for document in documents)
        ):
            raise _InvalidRequest("rerank input is invalid")
        top_n = payload.get("top_n", len(documents))
        if isinstance(top_n, bool) or not isinstance(top_n, int):
            raise _InvalidRequest("top_n is invalid")
        result, tokens = self.runtime._rerank_with_usage(query, documents, top_n)
        return {
            "id": f"rerank_{secrets.token_hex(12)}",
            "model": self.runtime.config.served_model_id,
            "results": result,
            "usage": {"prompt_tokens": tokens},
        }

    def _respond(self, status: int, payload: dict[str, Any]) -> None:
        self.close_connection = True
        try:
            body = json.dumps(payload, allow_nan=False, separators=(",", ":")).encode("utf-8")
        except (TypeError, ValueError):
            status = 500
            body = b'{"error":{"type":"server_error","code":"response_invalid","message":"Request failed"}}'
        if len(body) > MAX_RESPONSE_BYTES:
            status = 500
            body = b'{"error":{"type":"server_error","code":"response_too_large","message":"Request failed"}}'
        self.send_response(status)
        self.send_header("Content-Type", "application/json; charset=utf-8")
        self.send_header("Content-Length", str(len(body)))
        self.send_header("Cache-Control", "no-store")
        self.send_header("X-Content-Type-Options", "nosniff")
        self.send_header("Connection", "close")
        self.end_headers()
        with suppress(OSError):
            self.wfile.write(body)


def _bounded_model_values(values: Any, expected: int) -> list[Any]:
    try:
        return list(islice(values, expected + 1))
    except Exception as error:
        raise _InvalidModelResult("model returned invalid results") from error


class _ModelMismatch(Exception):
    pass


class _InvalidRequest(ValueError):
    pass


class _InvalidModelResult(ValueError):
    pass


class _InferenceFailed(RuntimeError):
    pass


def _required_environment(name: str) -> str:
    value = os.environ.get(name)
    if value is None or not value:
        raise ValueError(f"required model runtime setting {name} is missing")
    return value


def _validate_loopback_host(host: str) -> ipaddress.IPv4Address | ipaddress.IPv6Address:
    try:
        address = ipaddress.ip_address(host)
    except ValueError as error:
        raise ValueError("model runtime must bind to a loopback IP address") from error
    if not address.is_loopback:
        raise ValueError("model runtime must bind to a loopback IP address")
    return address


def _authority(address: Any) -> str:
    host, port = address[:2]
    rendered = f"[{host}]" if ":" in host else host
    return f"{rendered}:{port}"


def _unique_json_object(pairs: list[tuple[str, Any]]) -> dict[str, Any]:
    result: dict[str, Any] = {}
    for key, value in pairs:
        if key in result:
            raise ValueError("duplicate JSON object key")
        result[key] = value
    return result


def _reject_json_constant(_constant: str) -> None:
    raise ValueError("non-finite JSON number")


def _error(code: str, message: str) -> dict[str, Any]:
    error_type = "server_error" if code == "server_error" else "invalid_request_error"
    return {"error": {"message": message, "type": error_type, "code": code}}


@contextmanager
def _translate_inference_errors() -> Iterator[None]:
    try:
        yield
    except MLXRuntimeError as error:
        if error.code == "context_limit":
            raise _InvalidRequest("input exceeds the model context limit") from error
        raise _InferenceFailed from error
    except Exception as error:
        raise _InferenceFailed from error


def _watch_parent_liveness() -> None:
    raw = os.environ.pop("CORTANA_MODEL_PARENT_LIVENESS_FD", None)
    if raw is None:
        return
    if sys.platform == "win32":
        raise ValueError("model parent liveness descriptor is invalid")
    if os.name != "posix" or not raw.isascii() or not raw.isdigit():
        raise ValueError("model parent liveness descriptor is invalid")
    descriptor = int(raw)
    if descriptor < 3 or os.getpgrp() != os.getpid():
        raise ValueError("model runtime requires its own process group")
    mode = os.fstat(descriptor).st_mode
    if not (stat.S_ISFIFO(mode) or stat.S_ISSOCK(mode)):
        raise ValueError("model parent liveness descriptor must be a pipe")
    os.set_inheritable(descriptor, False)

    def watch() -> None:
        try:
            while os.read(descriptor, 1):
                pass
        finally:
            with suppress(OSError):
                os.close(descriptor)
            os.killpg(os.getpid(), signal.SIGKILL)

    threading.Thread(target=watch, name="model-parent-liveness", daemon=True).start()


@contextmanager
def _windows_shared_lease(path: Path) -> Iterator[None]:
    if sys.platform != "win32":
        raise ValueError("Windows runtime leases require Windows")
    import ctypes
    import ctypes.wintypes as types
    import msvcrt

    class Overlapped(ctypes.Structure):
        _fields_ = [
            ("internal", ctypes.c_size_t),
            ("internal_high", ctypes.c_size_t),
            ("offset", types.DWORD),
            ("offset_high", types.DWORD),
            ("event", types.HANDLE),
        ]

    kernel = ctypes.WinDLL("kernel32", use_last_error=True)
    create_file = kernel.CreateFileW
    create_file.argtypes = [
        types.LPCWSTR,
        types.DWORD,
        types.DWORD,
        types.LPVOID,
        types.DWORD,
        types.DWORD,
        types.HANDLE,
    ]
    create_file.restype = types.HANDLE
    handle = create_file(str(path), 0x80000000, 7, None, 3, 0x00200000, None)
    if handle == ctypes.c_void_p(-1).value:
        raise OSError(ctypes.get_last_error(), "model runtime lease is unavailable")
    try:
        descriptor = msvcrt.open_osfhandle(handle, os.O_RDONLY | os.O_BINARY | os.O_NOINHERIT)
    except BaseException:
        close_handle = kernel.CloseHandle
        close_handle.argtypes = [types.HANDLE]
        close_handle.restype = types.BOOL
        close_handle(handle)
        raise
    try:
        metadata = os.fstat(descriptor)
        if not stat.S_ISREG(metadata.st_mode) or metadata.st_file_attributes & 0x400:
            raise ValueError("model runtime lease must be a regular owned file")
        lock_file = kernel.LockFileEx
        lock_file.argtypes = [
            types.HANDLE,
            types.DWORD,
            types.DWORD,
            types.DWORD,
            types.DWORD,
            ctypes.POINTER(Overlapped),
        ]
        lock_file.restype = types.BOOL
        overlapped = Overlapped()
        # Shared, nonblocking, same whole-file range as Rust fs2.
        if not lock_file(
            msvcrt.get_osfhandle(descriptor), 1, 0, 0xFFFFFFFF, 0xFFFFFFFF, ctypes.byref(overlapped)
        ):
            raise OSError(ctypes.get_last_error(), "model runtime lease is unavailable")
        yield
    finally:
        os.close(descriptor)


@contextmanager
def _hold_runtime_leases() -> Iterator[None]:
    if sys.platform != "win32":
        yield
        return
    names = ("CORTANA_MODEL_STORE_LOCK", "CORTANA_MODEL_ENVIRONMENT_LOCK")
    values = [os.environ.pop(name, None) for name in names]
    if not any(values) and "CORTANA_MODEL_IDENTITY" not in os.environ:
        yield
        return
    if any(value is None or not Path(value).is_absolute() for value in values):
        raise ValueError("managed model runtime requires both owned leases")
    with ExitStack() as leases:
        for value in values:
            leases.enter_context(_windows_shared_lease(Path(cast(str, value))))
        data = Path(cast(str, values[1])).parent
        if any((data / "python-environments").glob(".runtime-removal-*.json")):
            raise ValueError("managed runtime removal is pending")
        yield


def run_from_environment() -> None:
    _watch_parent_liveness()
    with _hold_runtime_leases():
        _serve_from_environment()


def _serve_from_environment() -> None:
    config = RuntimeConfig.from_environment()
    runtime = ModelRuntime.from_local(config)
    server = None
    try:
        host = _required_environment("CORTANA_RUNTIME_HOST")
        port = int(_required_environment("CORTANA_RUNTIME_PORT"))
        server = runtime.make_server(host, port, on_inference_timeout=lambda: os._exit(70))
        server.serve_forever(poll_interval=0.25)
    finally:
        if server is None:
            runtime.close()
        else:
            server.server_close()


def main() -> int:
    try:
        run_from_environment()
    except KeyboardInterrupt:
        return 0
    except Exception:
        print("local model runtime startup failed", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
