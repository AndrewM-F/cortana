import hashlib
import io
import json
import shutil
import socket
import tarfile
import threading
import tomllib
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
        ("pyproject.toml", 'exclude-newer = "7 days"', 'exclude-newer = "0 days"'),
        ("uv.lock", 'exclude-newer-span = "P7D"', 'exclude-newer-span = "P0D"'),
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


def test_plan_approval_binds_the_exact_shared_health_check() -> None:
    plan = load_plan(PROFILES, "cpu", RuntimeHost("macos-aarch64", os_version="14.0"))
    health = Path(runtime.__file__).with_name("runtime_health.py").read_bytes()
    assert plan.health_script == health
    assert replace(plan, health_script=health + b"\n").approval_digest != plan.approval_digest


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
    # A copy damaged after it was stored (power loss, disk error) is never used
    # and must not block every later install: it is downloaded again.
    for damaged in [b"", b"damaged cache", body[::-1], body + b"longer than its pin"]:
        path.write_bytes(damaged)
        calls.clear()
        assert _download(pin, tmp_path / "cache", fetch=fetch) == path
        assert path.read_bytes() == body
        assert len(calls) == 1


def test_download_refuses_a_cached_archive_that_is_not_a_regular_file(tmp_path: Path) -> None:
    body = b"synthetic publisher archive"
    pin = Archive(
        "runtime.tar.gz",
        "https://example.invalid/runtime",
        len(body),
        hashlib.sha256(body).hexdigest(),
    )
    cache = tmp_path / "cache"
    cache.mkdir()
    target = tmp_path / "elsewhere"
    target.write_bytes(b"not the archive")
    (cache / f"{pin.sha256}-{pin.name}").symlink_to(target)
    with pytest.raises(ValueError, match="regular file"):
        _download(pin, cache, fetch=lambda *a, **kw: io.BytesIO(body))
    assert target.read_bytes() == b"not the archive"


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


def cpu_health_fixture(plan: runtime.RuntimePlan) -> dict[str, object]:
    profile = tomllib.loads((PROFILES / "cpu" / "pyproject.toml").read_text())
    packages = dict(pin.split("==", 1) for pin in profile["project"]["dependencies"])
    return {
        "python": plan.python_version.split("+", 1)[0],
        "packages": packages,
        "cuda_available": False,
        "cuda": None,
        "hip": None,
    }


def test_health_refuses_a_mismatched_direct_package() -> None:
    plan = load_plan(PROFILES, "cpu", RuntimeHost("macos-aarch64", os_version="14.0"))
    health = cpu_health_fixture(plan)
    runtime._validate_health(plan, health)
    packages = health["packages"]
    assert isinstance(packages, dict)
    packages["transformers"] = "unapproved-version"
    with pytest.raises(ValueError, match="do not match the approved profile"):
        runtime._validate_health(plan, health)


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
            return json.dumps(cpu_health_fixture(plan))
        return ""

    return plan, execute, lambda url, **kw: io.BytesIO(bodies[url]), calls


def test_install_publishes_only_after_frozen_wheel_sync_and_health_check(
    tmp_path: Path, monkeypatch
) -> None:
    monkeypatch.setenv("PYTHONPATH", "/unapproved/imports")
    monkeypatch.setenv("UV_INDEX_URL", "https://example.invalid/simple")
    monkeypatch.setenv("UV_EXCLUDE_NEWER", "0 days")
    monkeypatch.setenv("HF_TOKEN", "synthetic-user-credential")
    monkeypatch.setenv("UV_INSECURE_HOST", "example.invalid")
    monkeypatch.setenv("SSL_CERT_FILE", "/synthetic/company-ca.pem")
    proxies = {
        "HTTPS_PROXY": "http://person:synthetic-password@proxy.test:3128",
        "no_proxy": "intranet.test",
    }
    for name, value in proxies.items():
        monkeypatch.setenv(name, value)
    plan, execute, fetch, calls = install_fixture(tmp_path, monkeypatch)
    result = runtime.install_environment(
        plan,
        tmp_path / "managed",
        accepted_digest=plan.approval_digest,
        execute=execute,
        fetch=fetch,
    )
    assert result.python.is_file()
    assert all(options["env"].get("UV_EXCLUDE_NEWER") == "7 days" for _, options in calls)
    assert (
        json.loads((result.directory / ".cortana-runtime.json").read_text())["plan_digest"]
        == plan.approval_digest
    )
    sync = next(args for args, options in calls if "sync" in args)
    assert {"--frozen", "--no-build", "--no-python-downloads", "--no-install-project"} <= set(sync)
    assert all(
        not {"PYTHONPATH", "UV_INDEX_URL", "HF_TOKEN", "UV_INSECURE_HOST"}.intersection(
            options["env"]
        )
        for args, options in calls
    )
    # uv must trust the certificates this computer trusts, or a network that
    # inspects TLS stops the install.
    assert all(options["env"].get("UV_SYSTEM_CERTS") == "1" for _, options in calls)
    assert all(
        options["env"].get("SSL_CERT_FILE") == "/synthetic/company-ca.pem" for _, options in calls
    )
    # Only the step that downloads needs the proxy, whose address can hold a password.
    for args, options in calls:
        assert (proxies.items() <= options["env"].items()) == ("sync" in args)
        assert ("HTTPS_PROXY" in options["env"]) == ("sync" in args)


@pytest.mark.parametrize("name", ["HTTPS_PROXY", "https_proxy", "ALL_PROXY"])
def test_archives_are_downloaded_through_the_configured_proxy(name: str, monkeypatch) -> None:
    for scheme in ("https", "http", "all", "no"):
        monkeypatch.delenv(f"{scheme}_proxy", raising=False)
        monkeypatch.delenv(f"{scheme}_proxy".upper(), raising=False)
    asked = []
    with socket.create_server(("127.0.0.1", 0)) as proxy:

        def refuse() -> None:
            connection, _ = proxy.accept()
            with connection:
                asked.append(connection.recv(4096).split(b"\r\n")[0])
                connection.sendall(b"HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\n\r\n")

        thread = threading.Thread(target=refuse, daemon=True)
        thread.start()
        monkeypatch.setenv(name, f"http://127.0.0.1:{proxy.getsockname()[1]}")
        with pytest.raises(OSError):
            runtime._open_archive("https://archives.invalid/uv.tar.gz", timeout=5)
        thread.join(timeout=5)
    assert [line.rsplit(b" ", 1)[0] for line in asked] == [b"CONNECT archives.invalid:443"]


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
    assert receipt["health_sha256"] == hashlib.sha256(plan.health_script).hexdigest()
    health = next(args for args, _ in calls if "-c" in args)
    assert health[-1] == str(result.adapter)
    assert health[3] == plan.health_script.decode("utf-8")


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
    ledger = tmp_path / "isolated-zipapp-process.json"
    ledger.write_text(json.dumps({"owner": "isolated zipapp test", "state": "planned"}))
    invocation = subprocess.run(
        [sys.executable, "-I", "-B", str(payload)],
        cwd=tmp_path,
        env={},
        capture_output=True,
        text=True,
        timeout=15,
        check=False,
    )
    ledger.write_text(
        json.dumps(
            {
                "owner": "isolated zipapp test",
                "state": "settled",
                "returncode": invocation.returncode,
            }
        )
    )
    assert invocation.returncode == 1
    assert invocation.stderr == "local model runtime startup failed\n"
    assert invocation.stdout == ""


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


def test_cancelled_install_does_not_create_root_or_fetch(tmp_path, monkeypatch):
    plan, execute, fetch, calls = install_fixture(tmp_path, monkeypatch)
    root = tmp_path / "managed"
    with pytest.raises(RuntimeError, match="cancelled"):
        runtime.install_environment(
            plan,
            root,
            accepted_digest=plan.approval_digest,
            execute=execute,
            fetch=fetch,
            cancelled=lambda: True,
        )
    assert not root.exists()
    assert calls == []


@pytest.mark.parametrize("phase", ["download", "extraction", "sync", "health"])
def test_cancellation_rolls_back_environment_and_allows_retry(tmp_path, monkeypatch, phase):
    plan, execute, fetch, _calls = install_fixture(tmp_path, monkeypatch)
    root = tmp_path / "managed"
    root.mkdir()
    sentinel = root / "other-runtime.txt"
    sentinel.write_text("preserve another runtime")
    cancelled = False

    class Download(io.BytesIO):
        def read(self, size=-1):
            nonlocal cancelled
            result = super().read(size)
            if result:
                cancelled = True
            return result

    def download(*args, **kwargs):
        response = fetch(*args, **kwargs)
        return Download(response.getvalue()) if phase == "download" else response

    extract = tarfile.TarFile.extractall

    def extraction(archive, *args, **kwargs):
        nonlocal cancelled
        result = extract(archive, *args, **kwargs)
        if phase == "extraction":
            cancelled = True
        return result

    def command(arguments, **options):
        nonlocal cancelled
        result = execute(arguments, **options)
        if (phase == "sync" and "sync" in arguments) or (phase == "health" and "-c" in arguments):
            cancelled = True
        return result

    monkeypatch.setattr(tarfile.TarFile, "extractall", extraction)
    with pytest.raises(RuntimeError, match="cancelled"):
        runtime.install_environment(
            plan,
            root,
            accepted_digest=plan.approval_digest,
            execute=command,
            fetch=download,
            cancelled=lambda: cancelled,
        )
    assert not (root / plan.approval_digest).exists()
    assert not list(root.glob(".runtime-pending-*"))
    assert sentinel.read_text() == "preserve another runtime"
    if phase == "download":
        assert {path.name for path in (root / "archive-cache").iterdir()} == {".cortana-cache.json"}
    cancelled = False
    monkeypatch.setattr(tarfile.TarFile, "extractall", extract)
    installed = runtime.install_environment(
        plan,
        root,
        accepted_digest=plan.approval_digest,
        execute=execute,
        fetch=fetch,
        cancelled=lambda: cancelled,
    )
    assert installed.python.is_file()
    assert (installed.directory / ".cortana-runtime.json").is_file()
    assert sentinel.read_text() == "preserve another runtime"


@pytest.mark.parametrize("kind", ["tar", "zip"])
def test_cancelling_extraction_stops_between_members_and_removes_partial_files(tmp_path, kind):
    import zipfile

    path = tmp_path / ("runtime.tar.gz" if kind == "tar" else "runtime.zip")
    if kind == "tar":
        with tarfile.open(path, "w:gz") as archive:
            for name in ("first", "second"):
                member = tarfile.TarInfo(name)
                member.size = 2
                archive.addfile(member, io.BytesIO(b"ok"))
    else:
        with zipfile.ZipFile(path, "w") as archive:
            for name in ("first", "second"):
                archive.writestr(name, b"ok")
    body = path.read_bytes()
    pin = Archive(
        path.name, "https://example.invalid/runtime", len(body), hashlib.sha256(body).hexdigest()
    )
    destination = tmp_path / "unpacked"
    observed = []

    def cancelled():
        if (destination / "first").exists():
            observed.append(not (destination / "second").exists())
            return True
        return False

    with pytest.raises(RuntimeError, match="cancelled"):
        _extract_archive(path, pin, destination, cancelled=cancelled)
    assert observed == [True]
    assert not destination.exists()


def test_installer_downloads_into_its_owned_pending_directory(tmp_path, monkeypatch):
    plan, execute, fetch, _calls = install_fixture(tmp_path, monkeypatch)
    root = tmp_path / "managed"

    def inspect_fetch(*args, **kwargs):
        temporary = list(root.rglob(".archive-download-*"))
        assert len(temporary) == 1
        assert temporary[0].parent == root / plan.approval_digest
        assert list((root / "archive-cache").glob(".archive-download-*")) == []
        return fetch(*args, **kwargs)

    runtime.install_environment(
        plan, root, accepted_digest=plan.approval_digest, execute=execute, fetch=inspect_fetch
    )
    assert not list(root.rglob(".archive-download-*"))


def test_retry_reclaims_matching_pending_stage_from_another_operation(tmp_path, monkeypatch):
    plan, execute, fetch, _calls = install_fixture(tmp_path, monkeypatch)
    root = tmp_path / "managed"
    partial = root / plan.approval_digest
    partial.mkdir(parents=True)
    (partial / ".install-pending.json").write_text(
        json.dumps(
            {
                "contract_version": "cortana.python-runtime-pending.v1",
                "plan_digest": plan.approval_digest,
                "operation_id": "a" * 32,
            }
        )
    )
    (partial / ".archive-download-interrupted").write_text("unfinished owned archive")
    result = runtime.install_environment(
        plan,
        root,
        accepted_digest=plan.approval_digest,
        execute=execute,
        fetch=fetch,
        operation_id="b" * 32,
    )
    assert result.python.is_file()
    assert not (partial / ".archive-download-interrupted").exists()


def test_model_commands_confine_generated_caches_and_temporary_files(tmp_path, monkeypatch):
    plan, execute, fetch, calls = install_fixture(tmp_path, monkeypatch)
    root = tmp_path / "managed"
    result = runtime.install_environment(
        plan, root, accepted_digest=plan.approval_digest, execute=execute, fetch=fetch
    )
    for _args, options in calls:
        env = options["env"]
        for key in [
            "TMPDIR",
            "TMP",
            "TEMP",
            "HF_HOME",
            "TORCH_HOME",
            "TORCHINDUCTOR_CACHE_DIR",
            "XDG_CACHE_HOME",
        ]:
            assert Path(env[key]).is_relative_to(result.directory), key
        assert Path(env["TMPDIR"]).is_dir()
    receipt = json.loads((result.directory / ".cortana-runtime.json").read_text())
    assert receipt["contract_version"] == "cortana.python-runtime-install.v2"
    assert len(receipt["installation_id"]) == 32
    for name in ["archive-cache", "wheel-cache"]:
        owner = json.loads((root / name / ".cortana-cache.json").read_text())
        assert owner["contract_version"] == "cortana.python-runtime-cache.v1"
        assert owner["kind"] == name
        assert len(owner["cache_id"]) == 32


def test_managed_cache_refuses_to_claim_an_existing_unmarked_directory(tmp_path, monkeypatch):
    plan, execute, fetch, _calls = install_fixture(tmp_path, monkeypatch)
    root = tmp_path / "managed"
    cache = root / "archive-cache"
    cache.mkdir(parents=True)
    sentinel = cache / "unowned.txt"
    sentinel.write_text("preserve unowned cache data")
    with pytest.raises(ValueError, match="cache"):
        runtime.install_environment(
            plan, root, accepted_digest=plan.approval_digest, execute=execute, fetch=fetch
        )
    assert sentinel.read_text() == "preserve unowned cache data"
    assert not (cache / ".cortana-cache.json").exists()
    assert not (root / plan.approval_digest).exists()


def test_install_removes_what_a_killed_install_of_another_version_left(
    tmp_path: Path, monkeypatch
) -> None:
    plan, execute, fetch, _calls = install_fixture(tmp_path, monkeypatch)
    root = tmp_path / "managed"

    def pending(name: str, digest: str) -> Path:
        directory = root / name
        directory.mkdir(parents=True)
        (directory / ".install-pending.json").write_text(
            json.dumps(
                {"contract_version": "cortana.python-runtime-pending.v1", "plan_digest": digest}
            )
        )
        (directory / "half-installed-wheel").write_text("gigabytes of it")
        return directory

    abandoned = pending("a" * 64, "a" * 64)
    unpublished = pending(f".runtime-pending-{'b' * 32}-x1y2z3a4", "c" * 64)
    unmarked = root / ".runtime-pending-x1y2z3a4"
    unmarked.mkdir()
    # Not left by an install, or finished by one: none of these may go.
    renamed = pending("d" * 64, "e" * 64)
    installed = pending("f" * 64, "f" * 64)
    (installed / ".cortana-runtime.json").write_text("{}")
    unknown = root / ("0" * 64)
    unknown.mkdir()
    notes = root / ".runtime-pending-notes.txt"
    notes.write_text("someone's file")
    elsewhere = tmp_path / "elsewhere"
    elsewhere.mkdir()
    link = root / f".runtime-pending-{'9' * 32}-x1y2z3a4"
    link.symlink_to(elsewhere)

    runtime.install_environment(
        plan, root, accepted_digest=plan.approval_digest, execute=execute, fetch=fetch
    )
    assert not abandoned.exists()
    assert not unpublished.exists()
    assert not unmarked.exists()
    for kept in [renamed, installed, unknown, notes, elsewhere]:
        assert kept.exists(), kept.name
    assert link.is_symlink()


def test_large_downloads_get_hours_not_minutes(tmp_path: Path, monkeypatch) -> None:
    plan, execute, fetch, calls = install_fixture(tmp_path, monkeypatch)
    runtime.install_environment(
        plan,
        tmp_path / "managed",
        accepted_digest=plan.approval_digest,
        execute=execute,
        fetch=fetch,
    )
    timeouts = {
        "sync" if "sync" in arguments else "other": options["timeout"]
        for arguments, options in calls
        if "sync" in arguments or "venv" in arguments
    }
    # The CUDA wheels are over 3 GB: two hours at 4 Mbit/s.
    assert timeouts["sync"] >= 2 * 60 * 60
    assert timeouts["other"] <= 600
