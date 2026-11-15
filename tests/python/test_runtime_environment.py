import hashlib
import io
import json
import shutil
import tarfile
from dataclasses import replace
from pathlib import Path

import pytest

import cortana.runtime_environment as runtime
from cortana.runtime_environment import Archive, RuntimeHost, _download, _extract_archive, load_plan

PROFILES = Path(__file__).parents[2] / "packaging/runtimes/python"


def test_cpu_plan_binds_exact_profiles_and_publisher_archives() -> None:
    plan = load_plan(PROFILES, "cpu", RuntimeHost("macos-aarch64", os_version="14.0"))
    assert plan.backend == "cpu"
    assert plan.python_archive.sha256 == (
        "73f1ed14486aa278d331e95f7d6d452f5cfb69d90b418e26e62fd4846d53557d"
    )
    assert len(plan.approval_digest) == 64
    assert plan == load_plan(PROFILES, "cpu", RuntimeHost("macos-aarch64", os_version="14.0"))


@pytest.mark.parametrize(
    "backend,host",
    [
        ("other", RuntimeHost("macos-aarch64", os_version="14.0")),
        ("cpu", RuntimeHost("linux-aarch64", glibc_version="2.39")),
        ("cpu", RuntimeHost("macos-aarch64", os_version="13.6")),
        ("cpu", RuntimeHost("linux-x86_64", glibc_version="2.27")),
        ("cpu", RuntimeHost("linux-x86_64")),
        ("cuda", RuntimeHost("linux-x86_64", glibc_version="2.39")),
        ("rocm", RuntimeHost("windows-x86_64", verified_backend_abi="rocm-7.2")),
    ],
)
def test_plan_refuses_unknown_or_incompatible_hosts(backend: str, host: RuntimeHost) -> None:
    with pytest.raises(ValueError):
        load_plan(PROFILES, backend, host)


def test_accelerator_plan_requires_the_matching_verified_abi() -> None:
    host = RuntimeHost("linux-x86_64", glibc_version="2.39", verified_backend_abi="cuda-13.2")
    assert load_plan(PROFILES, "cuda", host).backend == "cuda"
    with pytest.raises(ValueError):
        load_plan(PROFILES, "rocm", host)


@pytest.mark.parametrize(
    "file,old,new",
    [
        ("uv.lock", 'registry = "https://pypi.org/simple"', 'git = "https://example.invalid/repo"'),
        ("uv.lock", "https://files.pythonhosted.org/", "https://example.invalid/"),
        ("uv.lock", "sha256:", "md5:"),
        ("pyproject.toml", "torch==2.15.0", "torch==2.16.0"),
    ],
)
def test_plan_rejects_unpinned_or_unapproved_dependency_sources(
    tmp_path: Path, file: str, old: str, new: str
) -> None:
    shutil.copytree(PROFILES, tmp_path / "profiles")
    path = tmp_path / "profiles/cpu" / file
    text = path.read_text()
    assert old in text
    path.write_text(text.replace(old, new))
    with pytest.raises(ValueError):
        load_plan(tmp_path / "profiles", "cpu", RuntimeHost("macos-aarch64", os_version="14.0"))


def test_plan_digest_changes_when_the_dependency_lock_changes(tmp_path: Path) -> None:
    shutil.copytree(PROFILES, tmp_path / "profiles")
    host = RuntimeHost("macos-aarch64", os_version="14.0")
    before = load_plan(tmp_path / "profiles", "cpu", host)
    path = tmp_path / "profiles/cpu/uv.lock"
    path.write_text(path.read_text() + "\n# different signed release input\n")
    assert load_plan(tmp_path / "profiles", "cpu", host).approval_digest != before.approval_digest


def archive_fixture(tmp_path: Path, member: tarfile.TarInfo) -> tuple[Path, Archive]:
    path = tmp_path / "fixture.tar.gz"
    with tarfile.open(path, "w:gz") as archive:
        archive.addfile(member, io.BytesIO(b"ok") if member.isfile() else None)
    content = path.read_bytes()
    return path, Archive(
        path.name,
        "https://example.invalid/fixture",
        len(content),
        hashlib.sha256(content).hexdigest(),
    )


def test_extracts_only_after_size_and_hash_verification(tmp_path: Path) -> None:
    member = tarfile.TarInfo("python/bin/python3.11")
    member.size = 2
    member.mode = 0o755
    path, pin = archive_fixture(tmp_path, member)
    _extract_archive(path, pin, tmp_path / "unpacked")
    assert (tmp_path / "unpacked/python/bin/python3.11").read_bytes() == b"ok"
    path.write_bytes(b"tampered archive")
    with pytest.raises(ValueError, match="verification"):
        _extract_archive(path, pin, tmp_path / "rejected")
    assert not (tmp_path / "rejected").exists()


@pytest.mark.parametrize("kind", ["traversal", "symlink", "fifo"])
def test_archive_cannot_escape_or_install_special_files(tmp_path: Path, kind: str) -> None:
    member = tarfile.TarInfo("../escape" if kind == "traversal" else "python/unsafe")
    if kind == "symlink":
        member.type = tarfile.SYMTYPE
        member.linkname = "/outside"
    elif kind == "fifo":
        member.type = tarfile.FIFOTYPE
    else:
        member.size = 2
    path, pin = archive_fixture(tmp_path, member)
    with pytest.raises((ValueError, tarfile.FilterError)):
        _extract_archive(path, pin, tmp_path / "rejected")
    assert not (tmp_path / "rejected").exists()
    assert not (tmp_path / "escape").exists()


def test_download_reuses_only_hash_verified_cache(tmp_path: Path) -> None:
    body = b"synthetic publisher archive"
    pin = Archive(
        "runtime.tar.gz",
        "https://example.invalid/runtime",
        len(body),
        hashlib.sha256(body).hexdigest(),
    )
    calls = []

    def fetch(url: str, timeout: int):
        calls.append(url)
        return io.BytesIO(body)

    path = _download(pin, tmp_path / "cache", fetch=fetch)
    assert path.read_bytes() == body
    assert _download(pin, tmp_path / "cache", fetch=fetch) == path
    assert len(calls) == 1
    path.write_bytes(b"damaged cache")
    with pytest.raises(ValueError):
        _download(pin, tmp_path / "cache", fetch=fetch)
    assert len(calls) == 1


@pytest.mark.parametrize("body", [b"short", b"wrong hash", b"oversized archive"])
def test_bad_archive_download_is_never_published(tmp_path: Path, body: bytes) -> None:
    pin = Archive("runtime.zip", "https://example.invalid/runtime", 10, "0" * 64)
    with pytest.raises(ValueError):
        _download(pin, tmp_path / "cache", fetch=lambda *a, **kw: io.BytesIO(body))
    assert list((tmp_path / "cache").iterdir()) == []


def test_install_requires_exact_approval_before_writing_or_downloading(tmp_path: Path) -> None:
    plan = load_plan(PROFILES, "cpu", RuntimeHost("macos-aarch64", os_version="14.0"))
    with pytest.raises(ValueError, match="approval"):
        runtime.install_environment(plan, tmp_path / "managed", accepted_digest="different")
    assert not (tmp_path / "managed").exists()


def install_fixture(tmp_path: Path, monkeypatch):
    host = RuntimeHost("macos-aarch64", os_version="14.0")
    monkeypatch.setattr(runtime, "current_host", lambda: host)
    plan = load_plan(PROFILES, "cpu", host)
    bodies = {}
    pins = []
    for directory, name in [("python/bin", "python3.11"), ("uv-aarch64-apple-darwin", "uv")]:
        buffer = io.BytesIO()
        with tarfile.open(fileobj=buffer, mode="w:gz") as archive:
            entry = tarfile.TarInfo(f"{directory}/{name}")
            entry.size = 2
            entry.mode = 0o755
            archive.addfile(entry, io.BytesIO(b"ok"))
        body = buffer.getvalue()
        url = f"https://example.invalid/{name}"
        bodies[url] = body
        pins.append(Archive(f"{name}.tar.gz", url, len(body), hashlib.sha256(body).hexdigest()))
    plan = replace(plan, python_archive=pins[0], uv_archive=pins[1])
    calls = []

    def execute(arguments, **options):
        calls.append((arguments, options))
        if arguments[-1] == "--version":
            return "uv 0.13.8" if arguments[0].name == "uv" else "Python 3.11.18"
        if "venv" in arguments:
            python = Path(arguments[-1]) / "bin/python"
            python.parent.mkdir(parents=True)
            python.write_bytes(b"ok")
        if "-c" in arguments:
            return json.dumps(
                {
                    "python": "3.11.18",
                    "packages": {
                        "sentence-transformers": "6.1.0",
                        "transformers": "5.7.0",
                        "torch": "2.15.0",
                    },
                    "cuda_available": False,
                    "cuda": None,
                    "hip": None,
                }
            )
        return ""

    return plan, execute, lambda url, **kw: io.BytesIO(bodies[url]), calls


def test_install_publishes_only_after_frozen_wheel_sync_and_health_check(
    tmp_path: Path, monkeypatch
) -> None:
    monkeypatch.setenv("PYTHONPATH", "/unapproved/imports")
    monkeypatch.setenv("UV_INDEX_URL", "https://example.invalid/simple")
    monkeypatch.setenv("HF_TOKEN", "synthetic-user-credential")
    plan, execute, fetch, calls = install_fixture(tmp_path, monkeypatch)
    result = runtime.install_environment(
        plan,
        tmp_path / "managed",
        accepted_digest=plan.approval_digest,
        execute=execute,
        fetch=fetch,
    )
    assert result.python.is_file()
    assert (
        json.loads((result.directory / ".cortana-runtime.json").read_text())["plan_digest"]
        == plan.approval_digest
    )
    sync = next(args for args, options in calls if "sync" in args)
    assert {"--frozen", "--no-build", "--no-python-downloads", "--no-install-project"} <= set(sync)
    assert all(
        not {"PYTHONPATH", "UV_INDEX_URL", "HF_TOKEN"}.intersection(options["env"])
        for args, options in calls
    )


def test_failed_wheel_install_leaves_no_activatable_environment(
    tmp_path: Path, monkeypatch
) -> None:
    plan, execute, fetch, _calls = install_fixture(tmp_path, monkeypatch)

    def fail_sync(arguments, **options):
        if "sync" in arguments:
            raise RuntimeError("synthetic wheel failure")
        return execute(arguments, **options)

    with pytest.raises(RuntimeError, match="synthetic wheel failure"):
        runtime.install_environment(
            plan,
            tmp_path / "managed",
            accepted_digest=plan.approval_digest,
            execute=fail_sync,
            fetch=fetch,
        )
    assert not (tmp_path / "managed" / plan.approval_digest).exists()


def test_uninstall_requires_a_matching_receipt_and_preserves_other_runtimes(
    tmp_path: Path, monkeypatch
) -> None:
    plan, execute, fetch, _calls = install_fixture(tmp_path, monkeypatch)
    root = tmp_path / "managed"
    result = runtime.install_environment(
        plan, root, accepted_digest=plan.approval_digest, execute=execute, fetch=fetch
    )
    other = root / "another-installed-runtime"
    other.mkdir()
    with pytest.raises(ValueError, match="approval"):
        runtime.uninstall_environment(plan, root, accepted_digest="different")
    assert result.directory.is_dir()
    runtime.uninstall_environment(plan, root, accepted_digest=plan.approval_digest)
    assert not result.directory.exists()
    assert other.is_dir()


def test_retry_reclaims_only_a_matching_unfinished_install(tmp_path: Path, monkeypatch) -> None:
    plan, execute, fetch, _calls = install_fixture(tmp_path, monkeypatch)
    root = tmp_path / "managed"
    partial = root / plan.approval_digest
    partial.mkdir(parents=True)
    (partial / ".install-pending.json").write_text(
        json.dumps(
            {
                "contract_version": "cortana.python-runtime-pending.v1",
                "plan_digest": plan.approval_digest,
            }
        )
    )
    (partial / "interrupted-wheel.tmp").write_text("synthetic partial download")
    result = runtime.install_environment(
        plan, root, accepted_digest=plan.approval_digest, execute=execute, fetch=fetch
    )
    assert result.python.is_file()
    assert not (partial / "interrupted-wheel.tmp").exists()
    assert not (partial / ".install-pending.json").exists()


def test_concurrent_installation_is_refused_before_any_download(
    tmp_path: Path, monkeypatch
) -> None:
    plan, execute, fetch, _calls = install_fixture(tmp_path, monkeypatch)
    root = tmp_path / "managed"
    root.mkdir()
    with runtime._installation_lock(root), pytest.raises(RuntimeError, match="already running"):
        runtime.install_environment(
            plan, root, accepted_digest=plan.approval_digest, execute=execute, fetch=fetch
        )
    assert not (root / plan.approval_digest).exists()


def test_pending_marker_failure_never_exposes_an_unrecoverable_destination(
    tmp_path: Path, monkeypatch
) -> None:
    plan, execute, fetch, _calls = install_fixture(tmp_path, monkeypatch)
    root = tmp_path / "managed"

    def fail_flush(*args):
        raise OSError("synthetic interrupted marker flush")

    monkeypatch.setattr(runtime.os, "fsync", fail_flush)
    with pytest.raises(OSError, match="marker flush"):
        runtime.install_environment(
            plan, root, accepted_digest=plan.approval_digest, execute=execute, fetch=fetch
        )
    assert not (root / plan.approval_digest).exists()
    assert not list(root.glob(".runtime-pending-*"))


def test_approval_binds_adapter_code_and_installs_its_isolated_payload(
    tmp_path: Path, monkeypatch
) -> None:
    plan, execute, fetch, calls = install_fixture(tmp_path, monkeypatch)
    assert plan.adapter
    assert replace(plan, adapter=plan.adapter + b"changed").approval_digest != plan.approval_digest
    result = runtime.install_environment(
        plan,
        tmp_path / "managed",
        accepted_digest=plan.approval_digest,
        execute=execute,
        fetch=fetch,
    )
    assert result.adapter.read_bytes() == plan.adapter
    receipt = json.loads((result.directory / ".cortana-runtime.json").read_text())
    assert receipt["adapter_sha256"] == hashlib.sha256(plan.adapter).hexdigest()
    assert receipt["adapter"] == "adapter.pyz"
    health = next(args for args, _ in calls if "-c" in args)
    assert health[-1] == str(result.adapter)


def test_adapter_payload_imports_under_isolated_python_without_connector_install(
    tmp_path: Path,
) -> None:
    import subprocess
    import sys
    import zipfile

    plan = load_plan(PROFILES, "cpu", RuntimeHost("macos-aarch64", os_version="14.0"))
    payload = tmp_path / "adapter.pyz"
    payload.write_bytes(plan.adapter)
    with zipfile.ZipFile(payload) as archive:
        assert set(archive.namelist()) == {
            "__main__.py",
            "cortana/__init__.py",
            "cortana/model_runtime.py",
            "cortana/mlx_runtime.py",
        }
    result = subprocess.run(
        [
            sys.executable,
            "-I",
            "-c",
            "import sys; sys.path.insert(0, sys.argv[1]); import cortana.model_runtime, cortana.mlx_runtime; print(cortana.model_runtime.__file__)",
            str(payload),
        ],
        cwd=tmp_path,
        capture_output=True,
        text=True,
        timeout=15,
        check=True,
    )
    assert str(payload) in result.stdout


def test_changed_adapter_is_never_published_as_an_approved_install(
    tmp_path: Path, monkeypatch
) -> None:
    plan, execute, fetch, _ = install_fixture(tmp_path, monkeypatch)
    root = tmp_path / "managed"

    def change_adapter(arguments, **options):
        result = execute(arguments, **options)
        if "-c" in arguments:
            Path(arguments[-1]).write_bytes(b"changed adapter")
        return result

    with pytest.raises(ValueError, match="adapter"):
        runtime.install_environment(
            plan, root, accepted_digest=plan.approval_digest, execute=change_adapter, fetch=fetch
        )
    assert not (root / plan.approval_digest).exists()
