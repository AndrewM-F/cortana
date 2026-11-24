from __future__ import annotations

import http.client
import json
import os
import secrets
import sys
import threading
import time
from collections.abc import Iterator
from contextlib import contextmanager
from pathlib import Path
from types import SimpleNamespace

import pytest

import cortana.model_runtime as runtime_module
from cortana.mlx_runtime import MLXRuntimeError, NativeInference
from cortana.model_runtime import ModelRuntime, RuntimeConfig, load_local_inference

MEMORY = {
    "active_bytes": 120,
    "cached_bytes": 30,
    "allocated_bytes": 150,
    "peak_bytes": 180,
}


@pytest.fixture(autouse=True)
def synthetic_apple_silicon_host(monkeypatch: pytest.MonkeyPatch) -> None:
    # These tests exercise Python IPC with a synthetic helper, not native MLX.
    monkeypatch.setattr(
        runtime_module, "sys", SimpleNamespace(platform="darwin", stderr=sys.stderr)
    )
    monkeypatch.setattr(runtime_module, "platform", SimpleNamespace(machine=lambda: "arm64"))


def write_helper(
    tmp_path: Path, *, mode: str = "normal", dimension: int = 2, context: int = 16
) -> tuple[Path, Path, Path]:
    if os.name != "posix":
        pytest.skip("the synthetic MLX helper needs POSIX executable scripts and process groups")
    model_dir = tmp_path / "verified-model"
    model_dir.mkdir(exist_ok=True)
    marker = tmp_path / "helper-process.json"
    helper = tmp_path / "mlx-helper-fixture"
    source = f"""#!{sys.executable}
import json, os, sys, time
mode = {mode!r}
marker = {str(marker)!r}
dimension = {dimension}
context = {context}
with open(marker, "w", encoding="utf-8") as stream:
    json.dump({{"pid": os.getpid(), "pgid": os.getpgrp(), "secret_env": {{key: key in os.environ for key in ("CORTANA_RUNTIME_TOKEN", "HF_TOKEN", "OPENAI_API_KEY", "HF_HUB_OFFLINE", "TRANSFORMERS_OFFLINE")}}}}, stream)
memory = {MEMORY!r}
def emit(value):
    operation, _, malformed = mode.partition(":")
    if operation == value.get("op") and malformed:
        value["token_count"] = {{"bool": True, "zero": 0, "negative": -1, "float": 1.5, "null": None, "string": "1", "over_helper_limit": context + 1}}[malformed]
    os.write(1, json.dumps(value, separators=(",", ":"), allow_nan=False).encode() + b"\\n")
if mode == "exit_startup":
    raise SystemExit(17)
if mode == "malformed_startup":
    os.write(1, b"not-json\\n")
    raise SystemExit(0)
if mode == "oversized_startup":
    os.write(1, b"x" * 65537 + b"\\n")
    raise SystemExit(0)
ready = {{"ok": True, "op": "ready", "dimension": dimension, "context_limit": context, "memory": memory}}
if mode == "unknown_ready_field":
    ready["debug"] = "fixture-only"
emit(ready)
if mode == "never_read":
    time.sleep(5)
for raw in sys.stdin.buffer:
    request = json.loads(raw)
    if mode == "exit_request":
        raise SystemExit(19)
    if mode == "stall" and request.get("op") == "tokenize":
        time.sleep(5)
    if mode == "oversized_operation" and request.get("op") == "tokenize":
        os.write(1, b"x" * 65537 + b"\\n")
        continue
    text = request.get("text", "")
    if request.get("op") == "tokenize":
        response = {{"ok": True, "op": "tokenize", "dimension": dimension, "context_limit": context, "token_count": len(text.split()), "memory": memory}}
        if mode == "unknown_operation_field":
            response["debug"] = "fixture-only"
        emit(response)
    elif request.get("op") == "embed":
        emit({{"ok": True, "op": "embed", "dimension": dimension, "context_limit": context, "token_count": len(text.split()), "embedding": [1.0] + [0.0] * (dimension - 1), "memory": memory}})
    else:
        emit({{"ok": False, "error": "INVALID_REQUEST"}})
"""
    helper.write_text(source, encoding="utf-8")
    helper.chmod(0o700)
    return helper, model_dir, marker


def config_for(helper: Path, model_dir: Path, *, max_context_tokens: int = 8) -> RuntimeConfig:
    return RuntimeConfig(
        role="embed",
        model_id="synthetic/mlx-fixture",
        artifact_dir=model_dir,
        dimensions=2,
        max_context_tokens=max_context_tokens,
        auth_token=secrets.token_urlsafe(32),
        device="mps",
        engine="mlx",
        helper_path=helper,
    )


def plan_process(tmp_path: Path, name: str, helper: Path, model_dir: Path) -> Path:
    ledger = tmp_path / f"{name}-process-ledger.json"
    ledger.write_text(
        json.dumps(
            {
                "owner": "synthetic MLX IPC test",
                "state": "planned",
                "pid": None,
                "helper": str(helper),
                "model_dir": str(model_dir),
                "network": "none",
            }
        ),
        encoding="utf-8",
    )
    return ledger


def mark_pid(ledger: Path, pid: int, state: str) -> None:
    data = json.loads(ledger.read_text(encoding="utf-8"))
    data.update(pid=pid, state=state)
    ledger.write_text(json.dumps(data), encoding="utf-8")


def assert_stopped(pid: int) -> None:
    with pytest.raises(ProcessLookupError):
        os.kill(pid, 0)


@contextmanager
def managed_inference(
    tmp_path: Path,
    *,
    mode: str = "normal",
    dimension: int = 2,
    context: int = 16,
    timeout: float = 1.0,
) -> Iterator[tuple[NativeInference, Path, dict[str, object], RuntimeConfig]]:
    helper, model_dir, marker = write_helper(
        tmp_path, mode=mode, dimension=dimension, context=context
    )
    ledger = plan_process(tmp_path, mode, helper, model_dir)
    inference = None
    marker_data: dict[str, object] = {}
    try:
        inference = load_local_inference(
            config_for(helper, model_dir), helper_timeout_seconds=timeout
        )
        pid = inference.pid
        mark_pid(ledger, pid, "running")
        marker_data = json.loads(marker.read_text(encoding="utf-8"))
        yield inference, ledger, marker_data, config_for(helper, model_dir)
    finally:
        if inference is not None:
            pid = inference.pid
            inference.close()
            assert not inference.is_alive
            assert_stopped(pid)
            mark_pid(ledger, pid, "stopped")
        elif marker.exists():
            marker_data = json.loads(marker.read_text(encoding="utf-8"))
            pid = int(marker_data["pid"])
            assert_stopped(pid)
            mark_pid(ledger, pid, "stopped")


def test_mlx_child_uses_local_serial_protocol_and_sanitized_environment(
    tmp_path: Path,
) -> None:
    with managed_inference(tmp_path) as (inference, ledger, marker, runtime_config):
        runtime = ModelRuntime(runtime_config, inference=inference)
        assert inference.count_tokens("synthetic phrase") == 2
        assert runtime.embed(["synthetic phrase", "second fixture"]) == [
            [1.0, 0.0],
            [1.0, 0.0],
        ]
        health = runtime.health_snapshot()
        assert health["status"] == "ok"
        assert health["engine"] == "mlx"
        assert health["memory"]["type"] == "mlx_unified_pool"
        assert health["memory"]["allocated_bytes"] == 150
        assert health["memory"]["timestamp"]
        assert marker["secret_env"] == {
            "CORTANA_RUNTIME_TOKEN": False,
            "HF_TOKEN": False,
            "OPENAI_API_KEY": False,
            "HF_HUB_OFFLINE": False,
            "TRANSFORMERS_OFFLINE": False,
        }
        assert marker["pgid"] == os.getpgrp()
        assert json.loads(ledger.read_text(encoding="utf-8"))["state"] == "running"


@pytest.mark.parametrize(
    ("mode", "expected_code"),
    [
        ("malformed_startup", "invalid_response"),
        ("oversized_startup", "response_too_large"),
        ("exit_startup", "helper_exited"),
    ],
)
def test_mlx_startup_failure_is_sanitized_and_reaped(
    tmp_path: Path, mode: str, expected_code: str
) -> None:
    helper, model_dir, marker = write_helper(tmp_path, mode=mode)
    ledger = plan_process(tmp_path, mode, helper, model_dir)
    with pytest.raises(MLXRuntimeError) as error:
        load_local_inference(config_for(helper, model_dir), helper_timeout_seconds=0.5)
    assert error.value.code == expected_code
    assert str(model_dir) not in str(error.value)
    if marker.exists():
        pid = int(json.loads(marker.read_text(encoding="utf-8"))["pid"])
        assert_stopped(pid)
        mark_pid(ledger, pid, "stopped")


def test_mlx_timeout_breaks_and_reaps_helper_without_echoing_request(
    tmp_path: Path,
) -> None:
    with managed_inference(tmp_path, mode="stall", timeout=1.0) as (inference, ledger, _, _cfg):
        pid = inference.pid
        sentinel = "private-synthetic-request-77c1"
        with pytest.raises(MLXRuntimeError) as error:
            inference.count_tokens(sentinel)
        assert error.value.code == "timeout"
        assert sentinel not in str(error.value)
        assert not inference.is_alive
        assert inference.health_snapshot()["status"] == "unhealthy"
        assert_stopped(pid)
        mark_pid(ledger, pid, "stopped")


def test_mlx_request_pipe_write_is_bounded_when_helper_stops_reading(
    tmp_path: Path,
) -> None:
    with managed_inference(tmp_path, mode="never_read", timeout=1.0) as (
        inference,
        ledger,
        _,
        _cfg,
    ):
        pid = inference.pid
        started = time.monotonic()
        with pytest.raises(MLXRuntimeError) as error:
            inference.count_tokens("x" * 100_000)
        assert error.value.code == "timeout"
        assert time.monotonic() - started < 2
        assert not inference.is_alive
        assert_stopped(pid)
        mark_pid(ledger, pid, "stopped")


def test_mlx_health_is_nonblocking_during_serial_inference(tmp_path: Path) -> None:
    with managed_inference(tmp_path, mode="stall", timeout=2.0) as (inference, _ledger, _, _cfg):
        outcome: list[object] = []
        worker = threading.Thread(target=lambda: outcome.append(inference.embed(["fixture"])))
        worker.start()
        time.sleep(0.1)
        started = time.monotonic()
        health = inference.health_snapshot()
        elapsed = time.monotonic() - started
        assert elapsed < 0.1
        assert health["status"] == "ok"
        worker.join(timeout=3)
        assert not worker.is_alive()
        assert outcome == [[[1.0, 0.0]]]


def test_mlx_http_health_caches_metrics_and_server_close_reaps_child(
    tmp_path: Path,
) -> None:
    with managed_inference(tmp_path) as (inference, child_ledger, _, runtime_config):
        runtime = ModelRuntime(runtime_config, inference=inference)
        listener_ledger = tmp_path / "mlx-health-listener-ledger.json"
        listener_ledger.write_text(
            json.dumps({"owner": "synthetic MLX HTTP test", "state": "planned", "address": None}),
            encoding="utf-8",
        )
        server = runtime.make_server("127.0.0.1", 0)
        address = server.server_address[:2]
        listener_data = json.loads(listener_ledger.read_text(encoding="utf-8"))
        listener_data.update(state="running", address=address)
        listener_ledger.write_text(json.dumps(listener_data), encoding="utf-8")
        thread = threading.Thread(target=server.serve_forever, daemon=True)
        thread.start()
        try:
            connection = http.client.HTTPConnection(*address, timeout=2)
            connection.request("GET", "/health")
            response = connection.getresponse()
            payload = json.loads(response.read())
            connection.close()
            assert response.status == 200
            assert payload["status"] == "ok"
            assert payload["memory"]["type"] == "mlx_unified_pool"

            pid = inference.pid
            inference.close()
            assert_stopped(pid)
            connection = http.client.HTTPConnection(*address, timeout=2)
            connection.request("GET", "/health")
            response = connection.getresponse()
            unhealthy = json.loads(response.read())
            connection.close()
            assert response.status == 503
            assert unhealthy["status"] == "unhealthy"
            assert unhealthy["memory"]["allocated_bytes"] == 150
        finally:
            server.shutdown()
            server.server_close()
            thread.join(timeout=2)
            listener_data["state"] = "stopped"
            listener_ledger.write_text(json.dumps(listener_data), encoding="utf-8")
            assert not thread.is_alive()
            probe = http.client.HTTPConnection(*address, timeout=1)
            with pytest.raises(OSError):
                probe.request("GET", "/health")
            probe.close()
            assert json.loads(child_ledger.read_text(encoding="utf-8"))["state"] == "running"


def test_mlx_operation_exit_and_oversized_response_mark_helper_broken(
    tmp_path: Path,
) -> None:
    for mode, code in (
        ("exit_request", "helper_exited"),
        ("oversized_operation", "response_too_large"),
    ):
        case = tmp_path / mode
        case.mkdir()
        with managed_inference(case, mode=mode) as (inference, ledger, _, _cfg):
            pid = inference.pid
            with pytest.raises(MLXRuntimeError) as error:
                inference.count_tokens("synthetic input")
            assert error.value.code == code
            assert not inference.is_alive
            assert inference.health_snapshot()["status"] == "unhealthy"
            assert_stopped(pid)
            mark_pid(ledger, pid, "stopped")


def test_mlx_helper_rejects_unknown_protocol_fields(tmp_path: Path) -> None:
    (tmp_path / "ready").mkdir()
    (tmp_path / "operation").mkdir()
    with (
        pytest.raises(MLXRuntimeError) as startup_error,
        managed_inference(tmp_path / "ready", mode="unknown_ready_field"),
    ):
        pass
    assert startup_error.value.code == "model_metadata_mismatch"

    with (
        managed_inference(tmp_path / "operation", mode="unknown_operation_field") as (
            inference,
            _ledger,
            _,
            _cfg,
        ),
        pytest.raises(MLXRuntimeError) as operation_error,
    ):
        inference.count_tokens("synthetic fixture")
    assert operation_error.value.code == "invalid_response"


def test_mlx_ready_metadata_must_match_catalog_dimensions_and_context(
    tmp_path: Path,
) -> None:
    for label, dimension, context in (
        ("dimension", 3, 16),
        ("context", 2, 7),
    ):
        case = tmp_path / label
        case.mkdir()
        helper, model_dir, marker = write_helper(case, dimension=dimension, context=context)
        ledger = plan_process(case, label, helper, model_dir)
        with pytest.raises(MLXRuntimeError) as error:
            load_local_inference(config_for(helper, model_dir), helper_timeout_seconds=0.5)
        assert error.value.code == "model_metadata_mismatch"
        if marker.exists():
            pid = int(json.loads(marker.read_text(encoding="utf-8"))["pid"])
            assert_stopped(pid)
            mark_pid(ledger, pid, "stopped")


@pytest.mark.parametrize("operation", ["tokenize", "embed"])
@pytest.mark.parametrize(
    "malformed", ["bool", "zero", "negative", "float", "null", "string", "over_helper_limit"]
)
def test_mlx_invalid_token_counts_break_and_reap_the_helper(
    tmp_path: Path, operation: str, malformed: str
) -> None:
    with managed_inference(tmp_path, mode=f"{operation}:{malformed}") as (inference, _, marker, _):
        with pytest.raises(MLXRuntimeError) as error:
            if operation == "tokenize":
                inference.count_tokens("synthetic phrase")
            else:
                inference.embed(["synthetic phrase"])
        assert error.value.code == "invalid_response"
        assert inference.health_snapshot()["status"] == "unhealthy"
        assert_stopped(int(marker["pid"]))


def test_mlx_valid_token_count_above_configured_limit_keeps_helper_healthy(tmp_path: Path) -> None:
    with managed_inference(tmp_path) as (inference, _, _, _):
        with pytest.raises(MLXRuntimeError) as error:
            inference.count_tokens("one two three four five six seven eight nine")
        assert error.value.code == "context_limit"
        assert inference.health_snapshot()["status"] == "ok"
