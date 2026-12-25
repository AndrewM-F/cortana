from __future__ import annotations

import http.client
import json
import os
import secrets
import signal
import socket
import subprocess
import sys
import threading
import time
from concurrent.futures import ThreadPoolExecutor
from contextlib import ExitStack, contextmanager
from dataclasses import replace
from pathlib import Path
from types import ModuleType, SimpleNamespace
from typing import Any

import pytest

import cortana.model_runtime as runtime_module
from cortana.mlx_runtime import MLXRuntimeError
from cortana.model_runtime import ModelRuntime, RuntimeConfig, load_local_inference


def test_managed_identity_matches_the_native_alias_vector(tmp_path: Path) -> None:
    vector = json.loads(
        (Path(__file__).parents[1] / "fixtures/managed-model-identity.synthetic.json").read_text()
    )
    identity = runtime_module.ManagedModelIdentity.from_json(json.dumps(vector["identity"]))
    assert vector["max_context_tokens"] == runtime_module.MAX_CONTEXT_TOKENS
    assert identity.model_alias == vector["model_alias"]
    selected = replace(config(tmp_path), managed_identity=identity)
    assert selected.served_model_id == vector["model_alias"]
    for field, value in [
        ("catalog_digest", "b" * 64),
        ("source_revision", "c" * 40),
        ("quantization", "int8"),
        ("runtime", "mlx"),
        ("backend", "metal"),
        ("dimensions", 3),
        ("max_tokens", 8),
    ]:
        changed = dict(vector["identity"])
        changed[field] = value
        assert (
            runtime_module.ManagedModelIdentity.from_json(json.dumps(changed)).model_alias
            != identity.model_alias
        )


def test_managed_runtime_rejects_identity_that_disagrees_with_loaded_model(tmp_path: Path) -> None:
    vector = json.loads(
        (Path(__file__).parents[1] / "fixtures/managed-model-identity.synthetic.json").read_text()
    )
    for field, value in [
        ("model_id", "synthetic/other"),
        ("task", "rerank"),
        ("dimensions", 3),
        ("max_tokens", 8),
        ("runtime", "mlx"),
        ("backend", "cuda"),
    ]:
        changed = dict(vector["identity"])
        changed[field] = value
        with pytest.raises(ValueError):
            identity = runtime_module.ManagedModelIdentity.from_json(json.dumps(changed))
            replace(config(tmp_path), managed_identity=identity)


def test_managed_identity_is_loaded_from_the_native_environment(
    monkeypatch, tmp_path: Path
) -> None:
    vector = json.loads(
        (Path(__file__).parents[1] / "fixtures/managed-model-identity.synthetic.json").read_text()
    )
    settings = config(tmp_path)
    for key, value in {
        "CORTANA_MODEL_ROLE": "embed",
        "CORTANA_MODEL_ID": settings.model_id,
        "CORTANA_MODEL_ARTIFACT_DIR": str(settings.artifact_dir),
        "CORTANA_MODEL_DIMENSIONS": "2",
        "CORTANA_MODEL_MAX_TOKENS": "16",
        "CORTANA_RUNTIME_HOST": "127.0.0.1",
        "CORTANA_RUNTIME_PORT": "16222",
        "CORTANA_RUNTIME_TOKEN": settings.auth_token,
        "CORTANA_RUNTIME_DEVICE": "cpu",
        "CORTANA_MODEL_ENGINE": "sentence-transformers",
        "CORTANA_MODEL_IDENTITY": json.dumps(vector["identity"]),
    }.items():
        monkeypatch.setenv(key, value)
    monkeypatch.delenv("CORTANA_MODEL_HELPER_PATH", raising=False)
    assert RuntimeConfig.from_environment().served_model_id == vector["model_alias"]
    monkeypatch.setenv(
        "CORTANA_MODEL_IDENTITY", json.dumps({**vector["identity"], "model_id": "synthetic/other"})
    )
    with pytest.raises(ValueError, match="managed identity does not match"):
        RuntimeConfig.from_environment()


@pytest.mark.parametrize("role", ["embed", "rerank"])
def test_managed_transport_accepts_only_its_immutable_alias(
    tmp_path: Path, role: str, monkeypatch
) -> None:
    vector = json.loads(
        (Path(__file__).parents[1] / "fixtures/managed-model-identity.synthetic.json").read_text()
    )
    fields = vector["identity"]
    fields["task"] = role
    fields["dimensions"] = 2 if role == "embed" else None
    identity = runtime_module.ManagedModelIdentity.from_json(json.dumps(fields))
    selected = replace(
        config(tmp_path, role=role, dimensions=fields["dimensions"]), managed_identity=identity
    )
    runtime = ModelRuntime(selected, inference=FixtureInference())
    server = runtime.make_server("127.0.0.1", 0)
    slots_available_at_conflict = []
    respond = runtime_module._RuntimeRequestHandler._respond

    def capture_slot(handler, status, payload):
        if status == 409:
            available = runtime._inference_slot.acquire(blocking=False)
            slots_available_at_conflict.append(available)
            if available:
                runtime._inference_slot.release()
        respond(handler, status, payload)

    monkeypatch.setattr(runtime_module._RuntimeRequestHandler, "_respond", capture_slot)
    thread, address = start_server(server, tmp_path, "managed-model-identity-http-test")
    try:
        endpoint = "/v1/embeddings" if role == "embed" else "/v1/rerank"
        body = (
            {"input": ["synthetic input"]}
            if role == "embed"
            else {"query": "synthetic", "documents": ["input"]}
        )
        for model in [selected.model_id, replace(identity, source_revision="c" * 40).model_alias]:
            assert (
                request(
                    address, "POST", endpoint, {**body, "model": model}, token=selected.auth_token
                )[0]
                == 409
            )
        status, response, _ = request(
            address,
            "POST",
            endpoint,
            {**body, "model": identity.model_alias},
            token=selected.auth_token,
        )
        assert status == 200
        assert isinstance(response, dict)
        assert response["model"] == identity.model_alias
        assert slots_available_at_conflict == [True, True]
    finally:
        stop_server(server, thread, address, tmp_path)


def test_managed_identity_rejects_malformed_duplicate_and_unbounded_metadata() -> None:
    raw = (Path(__file__).parents[1] / "fixtures/managed-model-identity.synthetic.json").read_text()
    fields = json.loads(raw)["identity"]
    for key, value in [
        ("contract_version", "unknown"),
        ("catalog_digest", "not-a-digest"),
        ("source_revision", "main"),
        ("quantization", "../fp32"),
        ("runtime", "../runtime"),
        ("dimensions", True),
        ("max_tokens", True),
        ("backend", "remote"),
    ]:
        with pytest.raises(ValueError):
            runtime_module.ManagedModelIdentity.from_json(json.dumps({**fields, key: value}))
    for value in [
        "[]",
        "null",
        "{",
        " " * (16 * 1024 + 1),
        '{"contract_version":"a","contract_version":"b"}',
        json.dumps({**fields, "artifact_dir": "/arbitrary"}),
    ]:
        with pytest.raises(ValueError):
            runtime_module.ManagedModelIdentity.from_json(value)


class FixtureInference:
    """Synthetic transport fixture; it does not load or qualify a real model."""

    def count_tokens(self, text: str) -> int:
        return len(text.split())

    def count_pair_tokens(self, query: str, document: str) -> int:
        return self.count_tokens(query) + self.count_tokens(document)

    def embed(self, texts: list[str]) -> list[list[float]]:
        return [[float(index), 0.5] for index, _text in enumerate(texts)]

    def rerank(self, pairs: list[tuple[str, str]]) -> list[float]:
        return [float(index) for index, _pair in enumerate(pairs)]


def config(
    tmp_path: Path,
    *,
    role: str = "embed",
    dimensions: int | None = 2,
    inference_token: str | None = None,
) -> RuntimeConfig:
    artifact_dir = tmp_path / "verified-model-files"
    artifact_dir.mkdir(exist_ok=True)
    return RuntimeConfig(
        role=role,
        model_id="synthetic/fixture-model",
        artifact_dir=artifact_dir,
        dimensions=dimensions,
        max_context_tokens=16,
        auth_token=inference_token or secrets.token_urlsafe(32),
        device="cpu",
    )


def request(
    address: tuple[str, int],
    method: str,
    path: str,
    payload: dict[str, Any] | None = None,
    *,
    token: str | None = None,
    host: str | None = None,
) -> tuple[int, dict[str, Any] | str, dict[str, str]]:
    connection = http.client.HTTPConnection(*address, timeout=2)
    rendered_host = f"[{address[0]}]" if ":" in address[0] else address[0]
    headers = {"Host": host or f"{rendered_host}:{address[1]}"}
    if token is not None:
        headers["Authorization"] = f"Bearer {token}"
    body = None if payload is None else json.dumps(payload).encode()
    if body is not None:
        headers["Content-Type"] = "application/json"
    try:
        connection.request(method, path, body=body, headers=headers)
        response = connection.getresponse()
        raw = response.read()
        status = response.status
        response_headers = dict(response.getheaders())
    finally:
        connection.close()
    try:
        decoded: dict[str, Any] | str = json.loads(raw)
    except json.JSONDecodeError:
        decoded = raw.decode("utf-8", errors="replace")
    return status, decoded, response_headers


def start_server(
    server, tmp_path: Path, thread_name: str
) -> tuple[threading.Thread, tuple[str, int]]:
    host, port = server.server_address[:2]
    ledger_path = tmp_path / f"{thread_name}-listener-ledger.json"
    ledger = {
        "owner": "test_model_runtime fixture",
        "state": "planned",
        "pid": None,
        "address": [host, port],
        "thread_name": thread_name,
    }
    ledger_path.write_text(json.dumps(ledger), encoding="utf-8")
    thread = threading.Thread(target=server.serve_forever, name=thread_name)
    thread.start()
    ledger["state"] = "running"
    ledger_path.write_text(json.dumps(ledger), encoding="utf-8")
    return thread, (host, port)


def stop_server(server, thread: threading.Thread, address: tuple[str, int], tmp_path: Path) -> None:
    server.shutdown()
    server.server_close()
    thread.join(timeout=2)
    ledger_path = tmp_path / f"{thread.name}-listener-ledger.json"
    if ledger_path.exists():
        ledger = json.loads(ledger_path.read_text(encoding="utf-8"))
        ledger["state"] = "stopped" if not thread.is_alive() else "stop_timeout"
        ledger_path.write_text(json.dumps(ledger), encoding="utf-8")
    assert not thread.is_alive()
    family = socket.AF_INET6 if ":" in address[0] else socket.AF_INET
    probe = socket.socket(family)
    probe.settimeout(0.2)
    assert probe.connect_ex(address) != 0
    probe.close()


@pytest.fixture
def serving_runtime(tmp_path: Path):
    model_runtime = ModelRuntime(config(tmp_path), inference=FixtureInference())
    server = model_runtime.make_server("127.0.0.1", 0)
    thread, address = start_server(server, tmp_path, "synthetic-model-runtime-http-test")
    try:
        yield model_runtime, address
    finally:
        stop_server(server, thread, address, tmp_path)


@pytest.mark.parametrize("phase", ["count", "embed"])
def test_mlx_context_limits_are_invalid_requests_not_server_failures(tmp_path: Path, phase):
    class LimitedInference(FixtureInference):
        def count_tokens(self, text):
            if phase == "count":
                raise MLXRuntimeError("context_limit")
            return super().count_tokens(text)

        def embed(self, texts):
            raise MLXRuntimeError("context_limit")

    model = ModelRuntime(config(tmp_path), inference=LimitedInference())
    server = model.make_server("127.0.0.1", 0)
    thread, address = start_server(server, tmp_path, "mlx-context-http-test")
    try:
        status, payload, _ = request(
            address,
            "POST",
            "/v1/embeddings",
            {"model": model.config.model_id, "input": "too many tokens"},
            token=model.config.auth_token,
        )
        assert status == 400
        assert payload["error"]["code"] == "invalid_request_error"
        assert request(address, "GET", "/health")[0] == 200
    finally:
        stop_server(server, thread, address, tmp_path)


def test_embedding_usage_reuses_the_validated_token_counts(tmp_path: Path):
    class CountingInference(FixtureInference):
        calls = 0

        def count_tokens(self, text):
            self.calls += 1
            return super().count_tokens(text)

    inference = CountingInference()
    model = ModelRuntime(config(tmp_path), inference=inference)
    server = model.make_server("127.0.0.1", 0)
    thread, address = start_server(server, tmp_path, "embedding-usage-http-test")
    try:
        status, payload, _ = request(
            address,
            "POST",
            "/v1/embeddings",
            {"model": model.config.model_id, "input": ["first item", "second item"]},
            token=model.config.auth_token,
        )
        assert status == 200
        assert payload["usage"] == {"prompt_tokens": 4, "total_tokens": 4}
        assert inference.calls == 2
    finally:
        stop_server(server, thread, address, tmp_path)


def test_rerank_usage_reuses_counts_for_every_scored_pair(tmp_path):
    class CountingInference(FixtureInference):
        calls = 0

        def count_pair_tokens(self, query, document):
            self.calls += 1
            return super().count_pair_tokens(query, document)

    inference = CountingInference()
    model = ModelRuntime(config(tmp_path, role="rerank", dimensions=None), inference=inference)
    server = model.make_server("127.0.0.1", 0)
    thread, address = start_server(server, tmp_path, "rerank-usage-http-test")
    try:
        status, payload, _ = request(
            address,
            "POST",
            "/v1/rerank",
            {
                "model": model.config.model_id,
                "query": "query",
                "documents": ["first item", "second item"],
                "top_n": 1,
            },
            token=model.config.auth_token,
        )
        assert status == 200
        assert payload["usage"] == {"prompt_tokens": 6}
        assert [item["index"] for item in payload["results"]] == [1]
        assert inference.calls == 2
    finally:
        stop_server(server, thread, address, tmp_path)


def test_active_slow_headers_cannot_hold_an_admission_slot(monkeypatch, tmp_path):
    monkeypatch.setattr(runtime_module, "REQUEST_TIMEOUT_SECONDS", 0.25)
    monkeypatch.setattr(runtime_module, "MAX_ACTIVE_REQUESTS", 1)
    model = ModelRuntime(config(tmp_path), inference=FixtureInference())
    server = model.make_server("127.0.0.1", 0)
    thread, address = start_server(server, tmp_path, "slow-header-deadline-test")
    client = socket.create_connection(address, timeout=2)
    closed = False
    writes = 0
    try:
        until = time.monotonic() + 1.5
        while time.monotonic() < until:
            try:
                client.sendall(b"G")
                writes += 1
            except OSError:
                closed = True
                break
            time.sleep(0.025)
        assert closed, "active unauthenticated headers outlived the absolute deadline"
        assert writes >= 3
        assert request(address, "GET", "/health")[0] == 200
    finally:
        client.close()
        stop_server(server, thread, address, tmp_path)


def test_supervised_entrypoint_terminates_on_inference_timeout(monkeypatch, tmp_path):
    model = ModelRuntime(config(tmp_path), inference=FixtureInference())
    captured = {}
    exits = []

    class Server:
        def serve_forever(self, **kwargs):
            pass

        def server_close(self):
            pass

    def make_server(*args, **kwargs):
        captured.update(kwargs)
        return Server()

    monkeypatch.setattr(runtime_module.RuntimeConfig, "from_environment", lambda: model.config)
    monkeypatch.setattr(runtime_module.ModelRuntime, "from_local", lambda config: model)
    monkeypatch.setattr(model, "make_server", make_server)
    monkeypatch.setenv("CORTANA_RUNTIME_HOST", "127.0.0.1")
    monkeypatch.setenv("CORTANA_RUNTIME_PORT", "12345")
    monkeypatch.setattr(runtime_module.os, "_exit", exits.append)
    runtime_module.run_from_environment()
    captured["on_inference_timeout"]()
    assert exits == [70]


def test_library_timeout_marks_runtime_unhealthy_and_refuses_more_work(monkeypatch, tmp_path):
    monkeypatch.setattr(runtime_module, "REQUEST_TIMEOUT_SECONDS", 0.15)
    released = threading.Event()

    class CancellableInference(FixtureInference):
        calls = 0

        def embed(self, texts):
            self.calls += 1
            assert released.wait(timeout=2)
            return super().embed(texts)

        def close(self):
            released.set()

    inference = CancellableInference()
    model = ModelRuntime(config(tmp_path), inference=inference)
    server = model.make_server("127.0.0.1", 0)
    thread, address = start_server(server, tmp_path, "inference-recovery-deadline-test")
    payload = {"model": model.config.model_id, "input": "slow inference"}
    try:
        with pytest.raises((http.client.RemoteDisconnected, ConnectionResetError, BrokenPipeError)):
            request(address, "POST", "/v1/embeddings", payload, token=model.config.auth_token)
        assert released.wait(timeout=1)
        assert request(address, "GET", "/health")[0] == 503
        assert (
            request(address, "POST", "/v1/embeddings", payload, token=model.config.auth_token)[0]
            == 503
        )
        assert inference.calls == 1
    finally:
        released.set()
        stop_server(server, thread, address, tmp_path)


def test_inference_deadline_stops_the_owned_runtime_process(tmp_path):
    marker = tmp_path / "deadline-port"
    ledger = tmp_path / "deadline-child-ledger.json"
    program = """import os, sys, time
from pathlib import Path
import cortana.model_runtime as runtime
runtime.REQUEST_TIMEOUT_SECONDS = 0.25
class Slow:
    def count_tokens(self, text): return 1
    def embed(self, texts):
        time.sleep(30)
        return [[0.0, 0.5]]
config = runtime.RuntimeConfig(role="embed", model_id="synthetic/deadline", artifact_dir=Path(sys.argv[1]), dimensions=2, max_context_tokens=16, auth_token=os.environ["CORTANA_DEADLINE_TEST_TOKEN"], device="cpu")
model = runtime.ModelRuntime(config, inference=Slow())
server = model.make_server("127.0.0.1", 0, on_inference_timeout=lambda: os._exit(70))
marker = Path(sys.argv[2])
pending = marker.with_suffix(".pending")
pending.write_text(str(server.server_address[1]))
pending.replace(marker)
server.serve_forever()
"""
    token = secrets.token_urlsafe(32)
    environment = {
        key: os.environ[key]
        for key in ("PATH", "SYSTEMROOT", "WINDIR", "LANG", "LC_ALL", "TMPDIR", "TMP", "TEMP")
        if key in os.environ
    }
    environment.update(
        PYTHONPATH=str(Path(runtime_module.__file__).parents[1]),
        CORTANA_DEADLINE_TEST_TOKEN=token,
    )
    command = [sys.executable, "-c", program, str(tmp_path), str(marker)]
    record = {
        "owner": "runtime inference deadline test",
        "state": "planned",
        "port_file": str(marker),
    }
    ledger.write_text(json.dumps(record))
    child = subprocess.Popen(
        command,
        env=environment,
        stdout=subprocess.DEVNULL,
        stderr=subprocess.PIPE,
        start_new_session=os.name == "posix",
    )
    record.update(state="running", pid=child.pid)
    ledger.write_text(json.dumps(record))
    try:
        until = time.monotonic() + 3
        while not marker.exists() and child.poll() is None and time.monotonic() < until:
            time.sleep(0.01)
        assert marker.exists()
        address = ("127.0.0.1", int(marker.read_text()))
        record["port"] = address[1]
        ledger.write_text(json.dumps(record))
        with pytest.raises((http.client.RemoteDisconnected, ConnectionResetError, BrokenPipeError)):
            request(
                address,
                "POST",
                "/v1/embeddings",
                {"model": "synthetic/deadline", "input": "slow inference"},
                token=token,
            )
        assert child.wait(timeout=2) == 70
        with socket.socket() as probe:
            assert probe.connect_ex(address) != 0
    finally:
        if child.poll() is None:
            child.kill()
        child.wait(timeout=2)
        if child.stderr is not None:
            child.stderr.close()
        record.update(state="exited", exit_code=child.returncode)
        ledger.write_text(json.dumps(record))


def test_config_requires_explicit_role_identity_limits_and_strong_token(tmp_path: Path) -> None:
    artifact_dir = tmp_path / "model"
    artifact_dir.mkdir()
    good = dict(
        role="embed",
        model_id="publisher/model",
        artifact_dir=artifact_dir,
        dimensions=384,
        max_context_tokens=1024,
        auth_token=secrets.token_urlsafe(32),
        device="cpu",
    )
    assert RuntimeConfig(**good).role == "embed"
    assert RuntimeConfig(**good).engine == "sentence-transformers"
    assert RuntimeConfig(**good).helper_path is None
    for update in (
        {"role": "other"},
        {"model_id": ""},
        {"dimensions": None},
        {"max_context_tokens": 0},
        {"auth_token": "weak"},
        {"device": ""},
    ):
        with pytest.raises(ValueError):
            RuntimeConfig(**(good | update))
    with pytest.raises(ValueError, match="rerank models do not declare dimensions"):
        RuntimeConfig(**(good | {"role": "rerank", "dimensions": 384}))


def test_mlx_engine_requires_apple_gpu_embedding_and_absolute_verified_helper(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    monkeypatch.setattr(
        runtime_module, "sys", SimpleNamespace(platform="darwin", stderr=sys.stderr)
    )
    monkeypatch.setattr(runtime_module, "platform", SimpleNamespace(machine=lambda: "arm64"))
    helper = tmp_path / "verified-mlx-helper"
    mlx_config = config(tmp_path).__dict__ | {
        "engine": "mlx",
        "helper_path": helper,
        "device": "mps",
    }
    assert RuntimeConfig(**mlx_config).engine == "mlx"
    for update in (
        {"role": "rerank", "dimensions": None},
        {"device": "cpu"},
        {"helper_path": None},
        {"helper_path": Path("relative/helper")},
    ):
        with pytest.raises(ValueError):
            RuntimeConfig(**(mlx_config | update))


@pytest.mark.parametrize(
    ("host_platform", "machine"),
    [("linux", "x86_64"), ("linux", "aarch64"), ("win32", "AMD64"), ("darwin", "x86_64")],
)
def test_mlx_engine_rejects_unsupported_hosts(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, host_platform: str, machine: str
) -> None:
    monkeypatch.setattr(
        runtime_module, "sys", SimpleNamespace(platform=host_platform, stderr=sys.stderr)
    )
    monkeypatch.setattr(runtime_module, "platform", SimpleNamespace(machine=lambda: machine))
    with pytest.raises(ValueError, match="Apple Silicon macOS"):
        RuntimeConfig(
            **(
                config(tmp_path).__dict__
                | {
                    "engine": "mlx",
                    "helper_path": tmp_path / "verified-mlx-helper",
                    "device": "mps",
                }
            )
        )


def test_runtime_supports_openai_embeddings_and_cohere_style_rerank(
    serving_runtime: tuple[ModelRuntime, tuple[str, int]], tmp_path: Path
) -> None:
    model_runtime, address = serving_runtime
    token = model_runtime.config.auth_token
    status, payload, headers = request(
        address,
        "POST",
        "/v1/embeddings",
        {"model": "synthetic/fixture-model", "input": ["first item", "second item"]},
        token=token,
    )
    assert status == 200
    assert isinstance(payload, dict)
    assert payload["object"] == "list"
    assert payload["model"] == "synthetic/fixture-model"
    assert [item["index"] for item in payload["data"]] == [0, 1]
    assert [item["embedding"] for item in payload["data"]] == [[0.0, 0.5], [1.0, 0.5]]
    assert headers["Content-Type"].startswith("application/json")
    assert headers["Cache-Control"] == "no-store"

    reranker = ModelRuntime(
        config(tmp_path, role="rerank", dimensions=None), inference=FixtureInference()
    )
    status, payload, _ = request(
        address,
        "POST",
        "/v1/rerank",
        {"model": "synthetic/fixture-model", "query": "q", "documents": ["d"]},
        token=token,
    )
    assert status == 409  # Server identity is bound to one role and model.
    assert isinstance(payload, dict)

    # Exercise a rerank server with its own role identity.
    server = reranker.make_server("127.0.0.1", 0)
    thread, rerank_address = start_server(server, tmp_path, "synthetic-rerank-http-test")
    try:
        status, payload, _ = request(
            rerank_address,
            "POST",
            "/v1/rerank",
            {
                "model": "synthetic/fixture-model",
                "query": "the query",
                "documents": ["first", "second"],
                "top_n": 1,
            },
            token=reranker.config.auth_token,
        )
        assert status == 200
        assert isinstance(payload, dict)
        assert payload["results"] == [{"index": 1, "relevance_score": 1.0}]
    finally:
        stop_server(server, thread, rerank_address, tmp_path)


def test_health_and_transport_reject_bad_host_auth_model_and_unbounded_inputs(
    serving_runtime: tuple[ModelRuntime, tuple[str, int]],
) -> None:
    model_runtime, address = serving_runtime
    status, payload, _ = request(address, "GET", "/health")
    assert status == 200
    assert payload == {"status": "ok"}

    base = {"model": "synthetic/fixture-model", "input": "text"}
    status, _, _ = request(address, "POST", "/v1/embeddings", base, token="wrong-token")
    assert status == 401
    status, _, _ = request(
        address,
        "POST",
        "/v1/embeddings",
        base,
        token=model_runtime.config.auth_token,
        host="evil.test",
    )
    assert status == 421
    status, _, _ = request(
        address,
        "POST",
        "/v1/embeddings",
        base | {"model": "other/model"},
        token=model_runtime.config.auth_token,
    )
    assert status == 409
    status, _, _ = request(
        address,
        "POST",
        "/v1/embeddings",
        base | {"input": ["x"] * 33},
        token=model_runtime.config.auth_token,
    )
    assert status == 400
    status, _, _ = request(
        address,
        "POST",
        "/v1/embeddings",
        base | {"extra": "rejected"},
        token=model_runtime.config.auth_token,
    )
    assert status == 400

    too_long = base | {"input": "x" * 16_385}
    status, _, _ = request(
        address,
        "POST",
        "/v1/embeddings",
        too_long,
        token=model_runtime.config.auth_token,
    )
    assert status == 400


def test_inference_errors_and_nonfinite_outputs_never_echo_text_or_leak_logs(
    tmp_path: Path, capsys: pytest.CaptureFixture[str]
) -> None:
    class FailingInference(FixtureInference):
        def embed(self, texts: list[str]) -> list[list[float]]:
            raise RuntimeError(f"model failure for {texts[0]}")

    model_runtime = ModelRuntime(config(tmp_path), inference=FailingInference())
    server = model_runtime.make_server("127.0.0.1", 0)
    thread, address = start_server(server, tmp_path, "synthetic-redaction-test")
    sentinel = "private-request-text-7cf44a"
    try:
        status, payload, _ = request(
            address,
            "POST",
            "/v1/embeddings",
            {"model": "synthetic/fixture-model", "input": sentinel},
            token=model_runtime.config.auth_token,
        )
        assert status == 500
        assert isinstance(payload, dict)
        assert sentinel not in json.dumps(payload)
        logs = capsys.readouterr()
        assert sentinel not in logs.out
        assert sentinel not in logs.err
        assert model_runtime.config.auth_token not in logs.out + logs.err
    finally:
        stop_server(server, thread, address, tmp_path)

    class NonFiniteInference(FixtureInference):
        def embed(self, texts: list[str]) -> list[list[float]]:
            return [[float("nan"), 0.5] for _ in texts]

    invalid = ModelRuntime(config(tmp_path), inference=NonFiniteInference())
    with pytest.raises(ValueError, match="non-finite"):
        invalid.embed(["fixture only"])
    invalid_server = invalid.make_server("127.0.0.1", 0)
    invalid_thread, invalid_address = start_server(
        invalid_server, tmp_path, "synthetic-nonfinite-output-test"
    )
    try:
        status, payload, _ = request(
            invalid_address,
            "POST",
            "/v1/embeddings",
            {"model": "synthetic/fixture-model", "input": "fixture only"},
            token=invalid.config.auth_token,
        )
        assert status == 500
        assert isinstance(payload, dict)
        assert "NaN" not in json.dumps(payload)
    finally:
        stop_server(invalid_server, invalid_thread, invalid_address, tmp_path)


def test_model_loading_is_lazy_local_only_and_disables_custom_code(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    artifact_dir = tmp_path / "verified-local-artifact"
    artifact_dir.mkdir()
    calls: list[tuple[str, dict[str, Any]]] = []

    class FakeSentenceTransformer:
        def __init__(self, source: str, **kwargs: Any) -> None:
            calls.append((source, kwargs))
            self.max_seq_length = 16
            self.tokenizer = object()

        def get_sentence_embedding_dimension(self) -> int:
            return 2

        def encode(self, texts: list[str], **_kwargs: Any) -> list[list[float]]:
            batch_sizes.append(_kwargs["batch_size"])
            return [[1.0, 0.0] for _ in texts]

    fake_module = ModuleType("sentence_transformers")
    batch_sizes: list[int] = []
    fake_module.SentenceTransformer = FakeSentenceTransformer  # type: ignore[attr-defined]
    monkeypatch.setitem(sys.modules, "sentence_transformers", fake_module)
    monkeypatch.setenv("HF_HUB_OFFLINE", "0")
    monkeypatch.setenv("TRANSFORMERS_OFFLINE", "0")
    cfg = RuntimeConfig(
        role="embed",
        model_id="synthetic/fixture-model",
        artifact_dir=artifact_dir,
        dimensions=2,
        max_context_tokens=8,
        auth_token=secrets.token_urlsafe(32),
        device="cpu",
    )
    inference = load_local_inference(cfg)
    assert inference.embed(["local fixture"]) == [[1.0, 0.0]]
    assert batch_sizes == [1]
    assert calls == [
        (
            str(artifact_dir),
            {
                "device": "cpu",
                "backend": "torch",
                "trust_remote_code": False,
                "local_files_only": True,
            },
        )
    ]
    assert os.environ["HF_HUB_OFFLINE"] == "1"
    assert os.environ["TRANSFORMERS_OFFLINE"] == "1"


def test_reranker_loader_uses_only_local_files_and_exact_context_limit(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    artifact_dir = tmp_path / "verified-reranker"
    artifact_dir.mkdir()
    calls: list[tuple[str, dict[str, Any]]] = []
    batch_sizes: list[int] = []

    class FakeCrossEncoder:
        def __init__(self, source: str, **kwargs: Any) -> None:
            calls.append((source, kwargs))
            self.tokenizer = object()

        def predict(self, pairs: list[tuple[str, str]], **_kwargs: Any) -> list[float]:
            batch_sizes.append(_kwargs["batch_size"])
            return [-1.0 for _ in pairs]

    fake_module = ModuleType("sentence_transformers")
    fake_module.CrossEncoder = FakeCrossEncoder  # type: ignore[attr-defined]
    monkeypatch.setitem(sys.modules, "sentence_transformers", fake_module)
    cfg = RuntimeConfig(
        role="rerank",
        model_id="synthetic/fixture-reranker",
        artifact_dir=artifact_dir,
        dimensions=None,
        max_context_tokens=12,
        auth_token=secrets.token_urlsafe(32),
        device="cpu",
    )
    inference = load_local_inference(cfg)
    assert calls == [
        (
            str(artifact_dir),
            {
                "max_length": 12,
                "device": "cpu",
                "backend": "torch",
                "trust_remote_code": False,
                "local_files_only": True,
            },
        )
    ]
    assert inference.rerank([("query", "document")]) == [-1.0]
    assert batch_sizes == [1]


def test_runtime_environment_requires_identity_limits_loopback_and_secret(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    values = {
        "CORTANA_MODEL_ROLE": "embed",
        "CORTANA_MODEL_ID": "publisher/embedding-model",
        "CORTANA_MODEL_ARTIFACT_DIR": str(tmp_path),
        "CORTANA_MODEL_DIMENSIONS": "384",
        "CORTANA_MODEL_MAX_TOKENS": "2048",
        "CORTANA_RUNTIME_TOKEN": secrets.token_urlsafe(32),
        "CORTANA_RUNTIME_DEVICE": "cpu",
        "CORTANA_RUNTIME_HOST": "127.0.0.1",
        "CORTANA_RUNTIME_PORT": "6999",
    }
    for name, value in values.items():
        monkeypatch.setenv(name, value)
    assert RuntimeConfig.from_environment().model_id == "publisher/embedding-model"
    assert RuntimeConfig.from_environment().engine == "sentence-transformers"

    monkeypatch.setenv("CORTANA_MODEL_ENGINE", "mlx")
    monkeypatch.setenv("CORTANA_MODEL_HELPER_PATH", str(tmp_path / "verified-mlx-helper"))
    monkeypatch.setenv("CORTANA_RUNTIME_DEVICE", "mps")
    with monkeypatch.context() as apple_host:
        apple_host.setattr(
            runtime_module, "sys", SimpleNamespace(platform="darwin", stderr=sys.stderr)
        )
        apple_host.setattr(runtime_module, "platform", SimpleNamespace(machine=lambda: "arm64"))
        configured_mlx = RuntimeConfig.from_environment()
    assert configured_mlx.engine == "mlx"
    assert configured_mlx.helper_path == tmp_path / "verified-mlx-helper"
    monkeypatch.delenv("CORTANA_MODEL_ENGINE")
    monkeypatch.delenv("CORTANA_MODEL_HELPER_PATH")
    monkeypatch.setenv("CORTANA_RUNTIME_DEVICE", "cpu")

    monkeypatch.setenv("CORTANA_RUNTIME_HOST", "0.0.0.0")
    with pytest.raises(ValueError, match="loopback"):
        RuntimeConfig.from_environment()
    monkeypatch.setenv("CORTANA_RUNTIME_HOST", "127.0.0.1")
    monkeypatch.setenv("CORTANA_RUNTIME_TOKEN", "weak")
    with pytest.raises(ValueError, match="strong URL-safe secret"):
        RuntimeConfig.from_environment()


def test_artifact_directory_rejects_symlinks_and_server_rejects_public_bind(
    tmp_path: Path,
) -> None:
    artifact_dir = tmp_path / "verified-artifacts"
    artifact_dir.mkdir()
    (artifact_dir / "config.json").write_text("{}", encoding="utf-8")
    try:
        (artifact_dir / "escape.json").symlink_to(tmp_path / "outside.json")
    except OSError:
        pytest.skip("symlinks are unavailable")
    cfg = RuntimeConfig(
        role="embed",
        model_id="synthetic/fixture-model",
        artifact_dir=artifact_dir,
        dimensions=2,
        max_context_tokens=8,
        auth_token=secrets.token_urlsafe(32),
        device="cpu",
    )
    with pytest.raises(ValueError, match="cannot contain symlinks"):
        load_local_inference(cfg)
    runtime = ModelRuntime(cfg, inference=FixtureInference())
    with pytest.raises(ValueError, match="loopback IP"):
        runtime.make_server("0.0.0.0", 0)


def test_oversized_http_body_is_rejected_before_json_parsing(
    serving_runtime: tuple[ModelRuntime, tuple[str, int]],
) -> None:
    model_runtime, (host, port) = serving_runtime
    connection = http.client.HTTPConnection(host, port, timeout=2)
    body = b" " * (1024 * 1024 + 1)
    connection.putrequest("POST", "/v1/embeddings", skip_host=True)
    connection.putheader("Host", f"{host}:{port}")
    connection.putheader("Authorization", f"Bearer {model_runtime.config.auth_token}")
    connection.putheader("Content-Type", "application/json")
    connection.putheader("Content-Length", str(len(body)))
    connection.endheaders()
    response = connection.getresponse()
    assert response.status == 400
    response.read()
    connection.close()


def test_context_limit_is_enforced_before_inference(tmp_path: Path) -> None:
    class CountingInference(FixtureInference):
        calls = 0

        def embed(self, texts: list[str]) -> list[list[float]]:
            self.calls += 1
            return super().embed(texts)

    inference = CountingInference()
    runtime = ModelRuntime(config(tmp_path), inference=inference)
    with pytest.raises(ValueError, match="context limit"):
        runtime.embed(
            [
                "one two three four five six seven eight nine ten eleven twelve "
                "thirteen fourteen fifteen sixteen seventeen"
            ]
        )
    assert inference.calls == 0


def test_server_bounds_simultaneous_inference_requests(
    tmp_path: Path,
) -> None:
    entered = 0
    entered_condition = threading.Condition()
    release = threading.Event()

    class BlockingInference(FixtureInference):
        def embed(self, texts: list[str]) -> list[list[float]]:
            nonlocal entered
            with entered_condition:
                entered += 1
                entered_condition.notify_all()
            assert release.wait(timeout=5)
            return super().embed(texts)

    runtime = ModelRuntime(config(tmp_path), inference=BlockingInference())
    server = runtime.make_server("127.0.0.1", 0)
    thread, address = start_server(server, tmp_path, "synthetic-bounded-concurrency-test")
    payload = {"model": runtime.config.model_id, "input": "bounded fixture"}
    with ThreadPoolExecutor(max_workers=1) as pool:
        inference_request = pool.submit(
            request,
            address,
            "POST",
            "/v1/embeddings",
            payload,
            token=runtime.config.auth_token,
        )
        try:
            with entered_condition:
                assert entered_condition.wait_for(lambda: entered == 1, timeout=3)
            health_status, health, _ = request(address, "GET", "/health")
            assert health_status == 200
            assert health == {"status": "ok"}
            status, _, _ = request(
                address,
                "POST",
                "/v1/embeddings",
                payload,
                token=runtime.config.auth_token,
            )
            assert status == 503
        finally:
            release.set()
        assert inference_request.result(timeout=3)[0] == 200
    stop_server(server, thread, address, tmp_path)


def test_local_model_artifact_scanning_stops_at_the_first_entry_over_the_limit(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    artifact_dir = tmp_path / "too-many-artifacts"
    artifact_dir.mkdir()
    for index in range(runtime_module.MAX_ARTIFACT_ENTRIES + 100):
        (artifact_dir / f"file-{index:05d}").touch()

    real_scandir = os.scandir
    yielded_entries = 0

    class CountingScandir:
        def __init__(self, path: Path) -> None:
            self.entries = real_scandir(path)

        def __enter__(self):
            self.entries.__enter__()
            return self

        def __exit__(self, *args: Any) -> None:
            self.entries.__exit__(*args)

        def __iter__(self):
            nonlocal yielded_entries
            for entry in self.entries:
                yielded_entries += 1
                yield entry

    monkeypatch.setattr(runtime_module.os, "scandir", CountingScandir)
    with pytest.raises(ValueError, match="too many files"):
        runtime_module._validate_artifact_directory(artifact_dir)
    assert yielded_entries == runtime_module.MAX_ARTIFACT_ENTRIES + 1


def test_ipv6_loopback_runtime_serves_health_when_the_host_supports_ipv6(
    tmp_path: Path,
) -> None:
    # A host without IPv6 can refuse the socket itself, not only the address.
    try:
        with socket.socket(socket.AF_INET6, socket.SOCK_STREAM) as probe:
            probe.bind(("::1", 0))
    except OSError as error:
        pytest.skip(f"IPv6 loopback is unavailable: {error}")
    runtime = ModelRuntime(config(tmp_path), inference=FixtureInference())
    server = runtime.make_server("::1", 0)
    thread, address = start_server(server, tmp_path, "synthetic-ipv6-loopback-test")
    try:
        status, payload, _ = request(address, "GET", "/health")
        assert status == 200
        assert payload == {"status": "ok"}
    finally:
        stop_server(server, thread, address, tmp_path)


@pytest.mark.parametrize(("mode", "maximum"), [("rows", 2), ("values", 3), ("scores", 3)])
def test_model_result_materialization_stops_after_expected_size(
    tmp_path: Path, mode: str, maximum: int
) -> None:
    class OversizedInference(FixtureInference):
        seen = 0

        def stream(self, value: Any):
            for _ in range(100):
                self.seen += 1
                yield value

        def embed(self, texts: list[str]) -> Any:
            if mode == "rows":
                return self.stream([0.0, 0.5])
            return [self.stream(0.5)]

        def rerank(self, pairs: list[tuple[str, str]]) -> Any:
            return self.stream(0.5)

    inference = OversizedInference()
    cfg = config(tmp_path, role="rerank", dimensions=None) if mode == "scores" else config(tmp_path)
    runtime = ModelRuntime(cfg, inference=inference)
    with pytest.raises(ValueError):
        if mode == "scores":
            runtime.rerank("fixture query", ["first document", "second document"], 2)
        else:
            runtime.embed(["fixture input"])
    assert inference.seen == maximum


@pytest.mark.skipif(os.name != "posix", reason="Windows ownership uses a native job")
def test_parent_watch_refuses_to_signal_an_inherited_process_group(tmp_path: Path) -> None:
    ledger = tmp_path / "parent-group-refusal-process.json"
    ledger.write_text(json.dumps({"owner": "model parent-watch test", "state": "planned"}))
    read_fd, write_fd = os.pipe()
    environment = dict(os.environ)
    environment["PYTHONPATH"] = str(Path(runtime_module.__file__).parents[1])
    environment["CORTANA_MODEL_PARENT_LIVENESS_FD"] = str(read_fd)
    try:
        result = subprocess.run(
            [
                sys.executable,
                "-c",
                "from cortana.model_runtime import _watch_parent_liveness; _watch_parent_liveness()",
            ],
            env=environment,
            pass_fds=(read_fd,),
            capture_output=True,
            timeout=5,
            check=False,
        )
        assert result.returncode == 1
        assert b"requires its own process group" in result.stderr
    finally:
        os.close(read_fd)
        os.close(write_fd)
        ledger.write_text(json.dumps({"owner": "model parent-watch test", "state": "settled"}))


def test_windows_child_acquires_both_owned_leases_before_model_use(
    monkeypatch, tmp_path: Path
) -> None:
    events: list[str] = []

    @contextmanager
    def lease(path: Path):
        events.append(f"locked:{path.name}")
        try:
            yield
        finally:
            events.append(f"released:{path.name}")

    monkeypatch.setattr(runtime_module.sys, "platform", "win32")
    monkeypatch.setattr(runtime_module, "_windows_shared_lease", lease, raising=False)
    monkeypatch.setenv("CORTANA_MODEL_STORE_LOCK", str(tmp_path / "store.lock"))
    monkeypatch.setenv("CORTANA_MODEL_ENVIRONMENT_LOCK", str(tmp_path / "environment.lock"))
    with runtime_module._hold_runtime_leases():
        assert events == ["locked:store.lock", "locked:environment.lock"]
        events.append("model use finished")
    assert events[-2:] == ["released:environment.lock", "released:store.lock"]
    monkeypatch.setenv("CORTANA_MODEL_ENVIRONMENT_LOCK", str(tmp_path / "environment.lock"))
    with pytest.raises(ValueError), runtime_module._hold_runtime_leases():
        pytest.fail("a partially described lease must refuse model use")
    environments = tmp_path / "python-environments"
    environments.mkdir()
    (environments / ".runtime-removal-synthetic.json").write_text("{}")
    monkeypatch.setenv("CORTANA_MODEL_STORE_LOCK", str(tmp_path / "store.lock"))
    monkeypatch.setenv("CORTANA_MODEL_ENVIRONMENT_LOCK", str(tmp_path / "environment.lock"))
    with (
        pytest.raises(ValueError, match="removal is pending"),
        runtime_module._hold_runtime_leases(),
    ):
        pytest.fail("pending removal must refuse model use")


@pytest.mark.skipif(sys.platform != "win32", reason="requires native Windows file locks")
def test_windows_child_leases_outlive_parent_bindings_until_child_exit(tmp_path: Path) -> None:
    import msvcrt

    (tmp_path / "python-environments").mkdir()
    paths = [tmp_path / "store.lock", tmp_path / ".cortana-python-runtime.lock"]
    for path in paths:
        path.write_bytes(b"0")
    marker = tmp_path / "child-lease-ready"
    ledger = tmp_path / "windows-child-lease-process.json"
    ledger.write_text(json.dumps({"owner": "Windows child lease test", "state": "planned"}))
    environment = dict(os.environ)
    environment["PYTHONPATH"] = str(Path(runtime_module.__file__).parents[1])
    environment["CORTANA_MODEL_STORE_LOCK"] = str(paths[0])
    environment["CORTANA_MODEL_ENVIRONMENT_LOCK"] = str(paths[1])
    child = None
    try:
        with ExitStack() as parent:
            for path in paths:
                parent.enter_context(runtime_module._windows_shared_lease(path))
            child = subprocess.Popen(
                [
                    sys.executable,
                    "-c",
                    "from cortana.model_runtime import _hold_runtime_leases; from pathlib import Path; import sys,time\nwith _hold_runtime_leases():\n Path(sys.argv[1]).touch()\n time.sleep(30)",
                    str(marker),
                ],
                env=environment,
                stdout=subprocess.DEVNULL,
                stderr=subprocess.PIPE,
            )
            ledger.write_text(
                json.dumps(
                    {"owner": "Windows child lease test", "state": "running", "pid": child.pid}
                )
            )
            deadline = time.monotonic() + 10
            while not marker.exists() and child.poll() is None and time.monotonic() < deadline:
                time.sleep(0.01)
            assert marker.exists(), "child did not acquire both leases"
        for path in paths:
            with path.open("r+b") as removal, pytest.raises(OSError):
                msvcrt.locking(removal.fileno(), msvcrt.LK_NBLCK, 1)
        child.terminate()
        child.wait(timeout=10)
        for path in paths:
            with path.open("r+b") as removal:
                deadline = time.monotonic() + 5
                while True:
                    try:
                        msvcrt.locking(removal.fileno(), msvcrt.LK_NBLCK, 1)
                        break
                    except PermissionError:
                        if time.monotonic() >= deadline:
                            raise
                        time.sleep(0.01)
                msvcrt.locking(removal.fileno(), msvcrt.LK_UNLCK, 1)
    finally:
        if child is not None:
            if child.poll() is None:
                child.kill()
            child.communicate(timeout=10)
            ledger.write_text(
                json.dumps(
                    {
                        "owner": "Windows child lease test",
                        "state": "settled",
                        "pid": child.pid,
                        "returncode": child.returncode,
                    }
                )
            )


@pytest.mark.skipif(os.name != "posix", reason="Windows ownership uses a native job")
def test_parent_liveness_eof_terminates_the_owned_model_group(tmp_path: Path) -> None:
    ledger = tmp_path / "parent-liveness-process.json"
    ledger.write_text(json.dumps({"owner": "model parent-watch test", "state": "planned"}))
    read_fd, write_fd = os.pipe()
    marker = tmp_path / "parent-watch-ready"
    environment = dict(os.environ)
    environment["PYTHONPATH"] = str(Path(runtime_module.__file__).parents[1])
    environment["CORTANA_MODEL_PARENT_LIVENESS_FD"] = str(read_fd)
    child = subprocess.Popen(
        [
            sys.executable,
            "-c",
            "from cortana.model_runtime import _watch_parent_liveness; from pathlib import Path; import sys,time; _watch_parent_liveness(); Path(sys.argv[1]).touch(); time.sleep(30)",
            str(marker),
        ],
        env=environment,
        pass_fds=(read_fd,),
        start_new_session=True,
        stdout=subprocess.DEVNULL,
        stderr=subprocess.PIPE,
    )
    try:
        ledger.write_text(
            json.dumps(
                {
                    "owner": "model parent-watch test",
                    "state": "running",
                    "pid": child.pid,
                    "process_group": child.pid,
                }
            )
        )
        os.close(read_fd)
        read_fd = -1
        deadline = time.monotonic() + 5
        while not marker.exists() and child.poll() is None and time.monotonic() < deadline:
            time.sleep(0.01)
        assert marker.exists(), (
            child.communicate(timeout=1)[1] if child.poll() is not None else "watcher did not start"
        )
        os.close(write_fd)
        write_fd = -1
        assert child.wait(timeout=5) == -signal.SIGKILL
    finally:
        if child.poll() is None:
            os.killpg(child.pid, signal.SIGKILL)
        child.communicate(timeout=5)
        if read_fd >= 0:
            os.close(read_fd)
        if write_fd >= 0:
            os.close(write_fd)
        ledger.write_text(
            json.dumps(
                {
                    "owner": "model parent-watch test",
                    "state": "settled",
                    "pid": child.pid,
                    "returncode": child.returncode,
                }
            )
        )
