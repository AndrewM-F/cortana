import hashlib
import io
import json
from pathlib import Path

import pytest
from test_runtime_environment import PROFILES, install_fixture

import cortana.runtime_environment as runtime


def invoke(monkeypatch, arguments, reply=None):
    output = io.StringIO()
    monkeypatch.setattr(runtime.sys, "stdout", output)
    monkeypatch.setattr(runtime.sys, "stdin", reply or io.StringIO())
    code = runtime.main(arguments)
    return code, [json.loads(line) for line in output.getvalue().splitlines()]


def test_worker_plan_reads_profiles_without_creating_an_environment(monkeypatch, tmp_path):
    host = runtime.RuntimeHost("macos-aarch64", os_version="14.0")
    monkeypatch.setattr(runtime, "current_host", lambda: host)
    code, events = invoke(monkeypatch, ["plan", "--resources", str(PROFILES), "--backend", "cpu"])
    assert code == 0
    assert len(events) == 1
    plan = runtime.load_plan(PROFILES, "cpu", host)
    assert events[0]["kind"] == "plan"
    assert events[0]["plan_digest"] == plan.approval_digest
    assert events[0]["platform"] == host.platform
    assert events[0]["health_sha256"] == hashlib.sha256(plan.health_script).hexdigest()
    assert events[0]["adapter_sha256"] == hashlib.sha256(plan.adapter).hexdigest()
    assert events[0]["archive_download_bytes"] == (
        plan.python_archive.size_bytes + plan.uv_archive.size_bytes
    )
    assert list(tmp_path.iterdir()) == []


def test_worker_stale_approval_never_asks_host_to_execute(monkeypatch, tmp_path):
    plan, _, _, _ = install_fixture(tmp_path, monkeypatch)
    monkeypatch.setattr(runtime, "load_plan", lambda *args: plan)
    root = tmp_path / "managed"
    code, events = invoke(
        monkeypatch,
        ["install", "--resources", str(PROFILES), "--root", str(root), "--accept-plan", "0" * 64],
    )
    assert code == 1
    assert events == [{"kind": "error", "code": "runtime_installation_failed"}]
    assert not root.exists()


def test_worker_install_uses_host_commands_before_publishing(monkeypatch, tmp_path):
    plan, execute, fetch, calls = install_fixture(tmp_path, monkeypatch)
    monkeypatch.setattr(runtime, "load_plan", lambda *args: plan)
    download = runtime._download
    monkeypatch.setattr(
        runtime, "_download", lambda pin, cache, **kwargs: download(pin, cache, fetch=fetch)
    )
    output = io.StringIO()
    monkeypatch.setattr(runtime.sys, "stdout", output)
    monkeypatch.setenv("HF_TOKEN", "synthetic-private-host-value")

    class Host:
        def readline(self, limit):
            command = json.loads(output.getvalue().splitlines()[-1])
            assert command["kind"] == "command"
            assert "HF_TOKEN" not in command["env"]
            result = execute(
                [Path(command["argv"][0]), *command["argv"][1:]],
                cwd=Path(command["cwd"]),
                env=command["env"],
                timeout=command["timeout_seconds"],
            )
            return (
                json.dumps(
                    {"kind": "result", "id": command["id"], "returncode": 0, "stdout": result}
                )
                + "\n"
            )

    monkeypatch.setattr(runtime.sys, "stdin", Host())
    root = tmp_path / "managed"
    code = runtime.main(
        [
            "install",
            "--resources",
            str(PROFILES),
            "--root",
            str(root),
            "--accept-plan",
            plan.approval_digest,
        ]
    )
    events = [json.loads(line) for line in output.getvalue().splitlines()]
    assert code == 0
    commands = [event for event in events if event["kind"] == "command"]
    assert len(commands) == len(calls) == 6
    assert [command["id"] for command in commands] == list(range(6))
    assert events[-1]["kind"] == "installed"
    assert events[-1]["plan_digest"] == plan.approval_digest
    assert Path(events[-1]["python"]).is_file()
    assert (root / plan.approval_digest / ".cortana-runtime.json").is_file()
    assert "synthetic-private-host-value" not in output.getvalue()


@pytest.mark.parametrize(
    "reply",
    [
        "",
        "not-json\n",
        "x" * 65_537,
        '{"kind":"result","id":99,"returncode":0,"stdout":"uv 0.13.8"}\n',
        '{"kind":"result","id":false,"returncode":0,"stdout":"uv 0.13.8"}\n',
        '{"kind":"result","id":0,"returncode":false,"stdout":"uv 0.13.8"}\n',
        '{"kind":"result","id":0,"returncode":1,"stdout":"synthetic-host-secret"}\n',
        '{"kind":"result","id":0,"returncode":0,"stdout":[],"extra":true}\n',
    ],
    ids=[
        "eof",
        "invalid-json",
        "oversized",
        "wrong-id",
        "boolean-id",
        "boolean-exit",
        "failed",
        "shape",
    ],
)
def test_worker_bad_host_reply_never_publishes_or_echoes_diagnostics(monkeypatch, tmp_path, reply):
    plan, _, fetch, _ = install_fixture(tmp_path, monkeypatch)
    monkeypatch.setattr(runtime, "load_plan", lambda *args: plan)
    download = runtime._download
    monkeypatch.setattr(
        runtime, "_download", lambda pin, cache, **kwargs: download(pin, cache, fetch=fetch)
    )
    root = tmp_path / "managed"
    code, events = invoke(
        monkeypatch,
        [
            "install",
            "--resources",
            str(PROFILES),
            "--root",
            str(root),
            "--accept-plan",
            plan.approval_digest,
        ],
        io.StringIO(reply),
    )
    assert code == 1
    assert events[-1] == {"kind": "error", "code": "runtime_installation_failed"}
    assert len([event for event in events if event["kind"] == "command"]) == 1
    assert not (root / plan.approval_digest).exists()
    assert "synthetic-host-secret" not in json.dumps(events)


def test_worker_cancel_marker_refuses_install_before_writes(monkeypatch, tmp_path):
    plan, _, _, _ = install_fixture(tmp_path, monkeypatch)
    monkeypatch.setattr(runtime, "load_plan", lambda *args: plan)
    root = tmp_path / "managed"
    marker = tmp_path / (".runtime-cancel-" + "a" * 32)
    marker.touch()
    code, events = invoke(
        monkeypatch,
        [
            "install",
            "--resources",
            str(PROFILES),
            "--root",
            str(root),
            "--accept-plan",
            plan.approval_digest,
            "--cancel-file",
            str(marker),
        ],
    )
    assert code == 1
    assert events == [{"kind": "error", "code": "runtime_installation_failed"}]
    assert not root.exists()
    assert marker.is_file()


@pytest.mark.parametrize("name", ["cancel", ".runtime-cancel-abc", ".runtime-cancel-" + "Z" * 32])
def test_worker_rejects_unowned_cancel_marker_names(monkeypatch, tmp_path, name):
    plan, _, _, _ = install_fixture(tmp_path, monkeypatch)
    monkeypatch.setattr(runtime, "load_plan", lambda *args: plan)
    root = tmp_path / "managed"
    code, events = invoke(
        monkeypatch,
        [
            "install",
            "--resources",
            str(PROFILES),
            "--root",
            str(root),
            "--accept-plan",
            plan.approval_digest,
            "--cancel-file",
            str(tmp_path / name),
        ],
    )
    assert code == 1
    assert events == [{"kind": "error", "code": "runtime_installation_failed"}]
    assert not root.exists()


def test_cancel_marker_must_be_a_sibling_of_the_managed_root(tmp_path):
    marker_name = ".runtime-cancel-" + "a" * 32
    for marker in (tmp_path / "elsewhere" / marker_name, Path(marker_name)):
        with pytest.raises(ValueError, match="not owned"):
            runtime._cancellation_check(tmp_path / "managed", marker)


def test_cancel_marker_errors_fail_closed_and_marker_is_not_consumed(tmp_path, monkeypatch):
    marker = tmp_path / (".runtime-cancel-" + "b" * 32)
    check = runtime._cancellation_check(tmp_path / "managed", marker)
    assert check is not None
    assert check() is False
    marker.mkdir()
    assert check() is True
    assert marker.is_dir()

    def denied(*args):
        raise PermissionError("synthetic unavailable cancellation channel")

    monkeypatch.setattr(Path, "lstat", denied)
    assert check() is True
