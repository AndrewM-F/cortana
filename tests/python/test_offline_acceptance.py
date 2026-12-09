from __future__ import annotations

import hashlib
import importlib.util
import io
from pathlib import Path

import pytest

spec = importlib.util.spec_from_file_location(
    "offline_acceptance", Path(__file__).parents[2] / "scripts" / "eval" / "offline_acceptance.py"
)
assert spec and spec.loader
module = importlib.util.module_from_spec(spec)
spec.loader.exec_module(module)


def fixture_manifest(content: bytes = b"synthetic model") -> dict:
    return {
        "contract_version": "cortana.offline-test-model.v1",
        "model_id": "synthetic/model",
        "revision": "a" * 40,
        "files": [
            {
                "path": "model.bin",
                "size_bytes": len(content),
                "sha256": hashlib.sha256(content).hexdigest(),
            }
        ],
    }


def test_preparation_verifies_download_and_reuses_only_matching_cache(tmp_path: Path) -> None:
    calls = []

    def fetch(url: str, *, timeout: int):
        calls.append(url)
        return io.BytesIO(b"synthetic model")

    module.ensure_model(fixture_manifest(), tmp_path, fetch=fetch)
    module.ensure_model(fixture_manifest(), tmp_path, fetch=fetch)
    assert len(calls) == 1
    assert calls[0] == f"https://huggingface.co/synthetic/model/resolve/{'a' * 40}/model.bin"
    (tmp_path / "model.bin").write_bytes(b"tampered model!")
    with pytest.raises(ValueError, match="verification"):
        module.ensure_model(fixture_manifest(), tmp_path, fetch=fetch)
    assert len(calls) == 1


@pytest.mark.parametrize(
    "body", [b"short", b"synthetic model with extra bytes", b"tampered model!"]
)
def test_bad_download_is_never_published(tmp_path: Path, body: bytes) -> None:
    with pytest.raises(ValueError, match="verification"):
        module.ensure_model(fixture_manifest(), tmp_path, fetch=lambda *a, **kw: io.BytesIO(body))
    assert not (tmp_path / "model.bin").exists()
    assert list(tmp_path.iterdir()) == []


@pytest.mark.parametrize("path", ["../escape", "/absolute", "nested/../escape", "a\\b", "a//b"])
def test_manifest_paths_cannot_escape_the_owned_cache(tmp_path: Path, path: str) -> None:
    manifest = fixture_manifest()
    manifest["files"][0]["path"] = path
    with pytest.raises(ValueError, match="manifest"):
        module.ensure_model(
            manifest, tmp_path, fetch=lambda *a, **kw: pytest.fail("network called")
        )


def test_acceptance_rejects_a_cli_built_from_another_candidate(tmp_path: Path) -> None:
    import json

    build = tmp_path / "build"
    build.mkdir()
    executable = build / "cortana"
    executable.write_bytes(b"synthetic executable")
    receipt = {
        "source_sha": "a" * 40,
        "architecture": "arm64",
        "cli_sha256": module.file_digest(executable),
    }
    (build / "build-receipt.json").write_text(json.dumps(receipt))
    assert module.verified_cli(tmp_path, "a" * 40, "arm64") == executable
    with pytest.raises(ValueError, match="candidate"):
        module.verified_cli(tmp_path, "b" * 40, "arm64")
    with pytest.raises(ValueError, match="candidate"):
        module.verified_cli(tmp_path, "a" * 40, "amd64")
    executable.write_bytes(b"tampered executable")
    with pytest.raises(ValueError, match="candidate"):
        module.verified_cli(tmp_path, "a" * 40, "arm64")


def test_container_is_removed_even_when_failure_log_collection_fails(
    tmp_path: Path, monkeypatch
) -> None:
    import json
    import sys

    sys.path.insert(0, str(Path(__file__).parents[2] / "scripts" / "eval"))
    monkeypatch.setattr(module, "verify_model", lambda *args: None)
    monkeypatch.setattr(module, "architecture", lambda: "arm64")
    monkeypatch.setattr(module, "host_container_user", lambda: "1234:5678")
    monkeypatch.setattr(module, "verified_cli", lambda *args: tmp_path / "cortana")
    calls = []

    def fake_command(args, **kwargs):
        calls.append(args)
        if args[1] == "inspect":
            return json.dumps([{"HostConfig": {"NetworkMode": "none"}}])
        if args[1] == "exec":
            if "cat" in args:
                if args[-1] == "/proc/net/dev":
                    return "  lo: 0 0 0 0\n"
                if args[-1].endswith("/flags"):
                    return "0x9\n"
                return ""
            raise RuntimeError("synthetic ingestion failed")
        if args[1] == "logs":
            raise RuntimeError("synthetic log collection failed")
        return ""

    monkeypatch.setattr(module, "command", fake_command)
    with pytest.raises(RuntimeError):
        module.run_acceptance(
            {"runtime_images": {"arm64": "synthetic-image"}, "dimensions": 384}, tmp_path, "a" * 40
        )
    assert any(args[:3] == ["docker", "rm", "--force"] for args in calls)
    create = next(args for args in calls if args[:2] == ["docker", "create"])
    assert create[create.index("--user") + 1] == "1234:5678"


def test_offline_kernel_can_have_inactive_tunnel_interfaces() -> None:
    module.assert_network_isolated(
        "none",
        {"lo": 0x9, "tunl0": 0x80, "gre0": 0x80},
        "Iface Destination Gateway Flags\n",
        "0 0 0 lo\n",
    )
    with pytest.raises(ValueError, match="network"):
        module.assert_network_isolated(
            "none", {"lo": 0x9, "eth0": 0x1003}, "Iface Destination Gateway Flags\n", ""
        )
    with pytest.raises(ValueError, match="network"):
        module.assert_network_isolated("bridge", {"lo": 0x9}, "", "")
    with pytest.raises(ValueError, match="network"):
        module.assert_network_isolated(
            "none",
            {"lo": 0x9, "eth0": 0},
            "Iface Destination Gateway Flags\neth0 00000000 01010101 0003\n",
            "",
        )
