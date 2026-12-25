"""Pinned, approval-bound model runtime environments."""

from __future__ import annotations

import argparse
import hashlib
import io
import json
import os
import platform
import re
import shutil
import stat
import sys
import tarfile
import tempfile
import time
import tomllib
import urllib.request
import zipfile
from collections.abc import Callable, Iterator, Sequence
from contextlib import contextmanager
from dataclasses import asdict, dataclass, field
from pathlib import Path, PurePosixPath
from typing import Any, TextIO
from urllib.parse import urlsplit

ENVIRONMENT_LAYOUT = "cortana.python-environment.v2"
ROOT_LOCK = ".cortana-python-runtime.lock"
# A server that stops sending ends a download much sooner than these limits.
ARCHIVE_DOWNLOAD_SECONDS = 30 * 60
WHEEL_DOWNLOAD_SECONDS = 6 * 60 * 60


@dataclass(frozen=True)
class RuntimeHost:
    platform: str
    os_version: str = ""
    glibc_version: str = ""
    verified_backend_abi: str = ""


@dataclass(frozen=True)
class Archive:
    name: str
    url: str
    size_bytes: int
    sha256: str


@dataclass(frozen=True)
class RuntimePlan:
    backend: str
    platform: str
    python_version: str
    uv_version: str
    python_archive: Archive
    uv_archive: Archive
    project: bytes = field(repr=False)
    lock: bytes = field(repr=False)
    adapter: bytes = field(repr=False)
    health_script: bytes = field(repr=False)
    minimum_os: str = ""
    minimum_glibc: str = ""
    environment_layout: str = ENVIRONMENT_LAYOUT

    @property
    def approval_digest(self) -> str:
        payload = asdict(self)
        for name in ("project", "lock", "adapter", "health_script"):
            payload[name] = hashlib.sha256(payload[name]).hexdigest()
        return hashlib.sha256(json.dumps(payload, sort_keys=True).encode()).hexdigest()


def _read_file(path: Path, limit: int = 8 * 1024 * 1024) -> bytes:
    descriptor = os.open(
        path, os.O_RDONLY | getattr(os, "O_NOFOLLOW", 0) | getattr(os, "O_NONBLOCK", 0)
    )
    try:
        metadata = os.fstat(descriptor)
        if not stat.S_ISREG(metadata.st_mode) or metadata.st_size > limit or path.is_symlink():
            raise ValueError("Runtime profile must be a bounded regular file")
        with os.fdopen(descriptor, "rb", closefd=False) as stream:
            data = stream.read(limit + 1)
        if len(data) > limit:
            raise ValueError("Runtime profile exceeds its size limit")
        return data
    finally:
        os.close(descriptor)


def _version(value: str) -> tuple[int, ...]:
    if not re.fullmatch(r"\d+(?:\.\d+)+", value):
        raise ValueError("Runtime host compatibility is unknown")
    return tuple(int(part) for part in value.split("."))


def _archive(data: dict[str, Any], publisher: str) -> Archive:
    archive = Archive(**data)
    url = urlsplit(archive.url)
    if (
        url.scheme != "https"
        or url.netloc != "github.com"
        or not url.path.startswith(f"/{publisher}/releases/download/")
        or url.query
        or url.fragment
        or not re.fullmatch(r"[a-zA-Z0-9_.+-]+", archive.name)
        or type(archive.size_bytes) is not int
        or not 0 < archive.size_bytes <= 128 * 1024 * 1024
        or not re.fullmatch(r"[0-9a-f]{64}", archive.sha256)
    ):
        raise ValueError("Invalid pinned runtime archive")
    return archive


def load_plan(resources: Path, backend: str, host: RuntimeHost) -> RuntimePlan:
    if backend not in {"cpu", "cuda", "rocm"}:
        raise ValueError("Unsupported runtime backend")
    if resources.is_symlink() or (resources / backend).is_symlink():
        raise ValueError("Runtime resources must not be links")
    manifest = json.loads(_read_file(resources / "distributions-v1.json"))
    if manifest.get("contract_version") != "cortana.python-runtime-distributions.v1":
        raise ValueError("Invalid runtime distribution contract")
    profile = manifest["profiles"][backend]
    if not profile["lock_ready"] or host.platform not in profile["platforms"]:
        raise ValueError("Runtime backend is unavailable on this platform")
    requirements = profile["platform_requirements"][host.platform]
    for key, observed in (("minimum_os", host.os_version), ("minimum_glibc", host.glibc_version)):
        if key in requirements and _version(observed) < _version(requirements[key]):
            raise ValueError("Runtime host does not meet the platform requirement")
    if backend != "cpu" and host.verified_backend_abi != profile["backend_abi"]:
        raise ValueError("Runtime accelerator compatibility is not verified")
    project = _read_file(resources / backend / "pyproject.toml")
    lock = _read_file(resources / backend / "uv.lock")
    _validate_profile(project, lock, profile)
    python, uv = manifest["python"], manifest["uv"]
    return RuntimePlan(
        backend,
        host.platform,
        python["version"],
        uv["version"],
        _archive(python["distributions"][host.platform], "astral-sh/python-build-standalone"),
        _archive(uv["distributions"][host.platform], "astral-sh/uv"),
        project,
        lock,
        _adapter_payload(),
        _read_file(Path(__file__).with_name("runtime_health.py"), 8192),
        requirements.get("minimum_os", ""),
        requirements.get("minimum_glibc", ""),
    )


def _adapter_payload() -> bytes:
    buffer = io.BytesIO()
    sources = {
        "__main__.py": b"from cortana.model_runtime import main\nraise SystemExit(main())\n",
        "cortana/__init__.py": b"",
    }
    for name in ("model_runtime.py", "mlx_runtime.py"):
        sources[f"cortana/{name}"] = _read_file(Path(__file__).parent / name)
    with zipfile.ZipFile(buffer, "w", compression=zipfile.ZIP_STORED) as archive:
        for name, content in sources.items():
            info = zipfile.ZipInfo(name, date_time=(1980, 1, 1, 0, 0, 0))
            info.external_attr = 0o100600 << 16
            archive.writestr(info, content)
    return buffer.getvalue()


def _validate_profile(project_bytes: bytes, lock_bytes: bytes, profile: dict[str, Any]) -> None:
    document = tomllib.loads(project_bytes.decode())
    project = document["project"]
    lock = tomllib.loads(lock_bytes.decode())
    if (
        document.get("tool", {}).get("uv", {}).get("exclude-newer") != "7 days"
        or lock.get("options", {}).get("exclude-newer-span") != "P7D"
    ):
        raise ValueError("Runtime profile must retain its seven-day dependency cooldown")
    dependencies = profile["direct_dependencies"]
    if set(project["dependencies"]) != {
        f"{name}=={version}" for name, version in dependencies.items()
    }:
        raise ValueError("Runtime project dependencies do not match the pinned profile")
    packages = lock.get("package", [])
    if not 1 <= len(packages) <= 200:
        raise ValueError("Invalid runtime dependency graph")
    allowed_sources = {"https://pypi.org/simple", profile["torch_index"]}
    found = set()
    for package in packages:
        source = package.get("source", {})
        if source == {"virtual": "."} and package["name"] == project["name"]:
            continue
        if set(source) != {"registry"} or source["registry"] not in allowed_sources:
            raise ValueError("Runtime dependency source is not an approved registry")
        name = package["name"]
        if name in dependencies:
            if package["version"].split("+", 1)[0] != dependencies[name]:
                raise ValueError("Runtime dependency version does not match its pin")
            found.add(name)
        wheels = package.get("wheels", [])
        if not wheels:
            raise ValueError("Runtime dependencies must provide binary wheels")
        for wheel in wheels:
            url = urlsplit(wheel["url"])
            if (
                url.scheme != "https"
                or url.netloc
                not in {"files.pythonhosted.org", "download.pytorch.org", "download-r2.pytorch.org"}
                or not url.path.endswith(".whl")
                or url.query
                or url.fragment
                or not re.fullmatch(r"sha256:[0-9a-f]{64}", wheel.get("hash", ""))
                or (
                    "size" in wheel
                    and (type(wheel["size"]) is not int or not 0 < wheel["size"] <= 4 * 1024**3)
                )
            ):
                raise ValueError("Runtime wheel is not a pinned publisher artifact")
    if found != set(dependencies):
        raise ValueError("Runtime dependency graph omits a direct dependency")


def _check_cancelled(cancelled: Callable[[], bool] | None) -> None:
    if cancelled is not None and cancelled():
        raise RuntimeError("Runtime installation cancelled")


def _extract_archive(
    source: Path, pin: Archive, destination: Path, *, cancelled: Callable[[], bool] | None = None
) -> None:
    _check_cancelled(cancelled)
    payload = _read_file(source, pin.size_bytes)
    if len(payload) != pin.size_bytes or hashlib.sha256(payload).hexdigest() != pin.sha256:
        raise ValueError("Runtime archive verification failed")
    seen: set[str] = set()
    expanded = 0

    def check(name: str, size: int) -> None:
        nonlocal expanded
        _check_cancelled(cancelled)
        parts = PurePosixPath(name).parts
        expanded += size
        if (
            not parts
            or name.startswith("/")
            or any(part == ".." for part in parts)
            or "\\" in name
            or ":" in name
            or name in seen
            or len(parts) > 32
            or len(name) > 512
            or len(seen) >= 30_000
            or size < 0
            or expanded > 1024**3
        ):
            raise ValueError("Runtime archive contains an unsafe or oversized entry")
        seen.add(name)

    created = False
    try:
        if pin.name.endswith(".tar.gz"):
            with tarfile.open(fileobj=io.BytesIO(payload), mode="r:gz") as archive:
                members = []
                for member in archive:
                    check(member.name, member.size)
                    if not (member.isfile() or member.isdir() or member.issym() or member.islnk()):
                        raise ValueError("Runtime archive contains a special file")
                    members.append(member)
                destination.mkdir(mode=0o700)
                created = True

                def checked_filter(member: tarfile.TarInfo, target: str) -> tarfile.TarInfo | None:
                    _check_cancelled(cancelled)
                    return tarfile.data_filter(member, target)

                archive.extractall(destination, members=members, filter=checked_filter)
        elif pin.name.endswith(".zip"):
            with zipfile.ZipFile(io.BytesIO(payload)) as zip_archive:
                for item in zip_archive.infolist():
                    check(item.filename, item.file_size)
                    kind = stat.S_IFMT(item.external_attr >> 16)
                    if kind not in {0, stat.S_IFREG, stat.S_IFDIR}:
                        raise ValueError("Runtime archive contains a special file")
                destination.mkdir(mode=0o700)
                created = True
                for item in zip_archive.infolist():
                    _check_cancelled(cancelled)
                    zip_archive.extract(item, destination)
        else:
            raise ValueError("Unsupported runtime archive format")
        _check_cancelled(cancelled)
    except BaseException:
        if created:
            shutil.rmtree(destination)
        raise


class _HttpsRedirect(urllib.request.HTTPRedirectHandler):
    def redirect_request(
        self, req: Any, fp: Any, code: int, msg: str, headers: Any, newurl: str
    ) -> Any:
        if urlsplit(newurl).scheme != "https":
            raise ValueError("Runtime archive redirect must use HTTPS")
        return super().redirect_request(req, fp, code, msg, headers, newurl)


def _open_archive(url: str, *, timeout: int) -> Any:
    if urlsplit(url).scheme != "https":
        raise ValueError("Runtime archive download must use HTTPS")
    proxies = urllib.request.getproxies()
    # urllib ignores the proxy meant for every scheme; uv uses it.
    if "https" not in proxies and proxies.get("all", "").startswith(("http://", "https://")):
        proxies["https"] = proxies["all"]
    opener = urllib.request.build_opener(urllib.request.ProxyHandler(proxies), _HttpsRedirect())
    return opener.open(url, timeout=timeout)


def _download(
    pin: Archive,
    cache: Path,
    *,
    fetch: Any = _open_archive,
    cancelled: Callable[[], bool] | None = None,
    temporary_directory: Path | None = None,
) -> Path:
    _check_cancelled(cancelled)
    if cache.is_symlink():
        raise ValueError("Runtime cache must not be a link")
    cache.mkdir(mode=0o700, parents=True, exist_ok=True)
    destination = cache / f"{pin.sha256}-{pin.name}"
    if destination.exists() or destination.is_symlink():
        metadata = destination.lstat()
        if not stat.S_ISREG(metadata.st_mode):
            raise ValueError("Cached runtime archive must be a regular file")
        if (
            metadata.st_size == pin.size_bytes
            and hashlib.sha256(_read_file(destination, pin.size_bytes)).hexdigest() == pin.sha256
        ):
            _check_cancelled(cancelled)
            return destination
        # Damaged after it was stored. Keeping it would fail every later install.
        destination.unlink()
    temporary = None
    try:
        with tempfile.NamedTemporaryFile(
            dir=temporary_directory or cache, prefix=".archive-download-", delete=False
        ) as stream:
            temporary = Path(stream.name)
            size = 0
            digest = hashlib.sha256()
            deadline = time.monotonic() + ARCHIVE_DOWNLOAD_SECONDS
            with fetch(pin.url, timeout=30) as response:
                while chunk := response.read(65_536):
                    _check_cancelled(cancelled)
                    size += len(chunk)
                    if size > pin.size_bytes or time.monotonic() > deadline:
                        raise ValueError("Runtime archive download exceeded its limit")
                    digest.update(chunk)
                    stream.write(chunk)
            stream.flush()
            os.fsync(stream.fileno())
            if size != pin.size_bytes or digest.hexdigest() != pin.sha256:
                raise ValueError("Runtime archive download verification failed")
        _check_cancelled(cancelled)
        os.replace(temporary, destination)
        return destination
    finally:
        if temporary is not None:
            temporary.unlink(missing_ok=True)


@dataclass(frozen=True)
class InstalledEnvironment:
    directory: Path
    python: Path
    adapter: Path


def current_host() -> RuntimeHost:
    system = {"Darwin": "macos", "Linux": "linux", "Windows": "windows"}.get(
        platform.system(), "unknown"
    )
    machine = {"arm64": "aarch64", "aarch64": "aarch64", "amd64": "x86_64", "x86_64": "x86_64"}.get(
        platform.machine().lower(), "unknown"
    )
    libc, version = platform.libc_ver()
    return RuntimeHost(
        f"{system}-{machine}", platform.mac_ver()[0], version if libc == "glibc" else ""
    )


class _HostCommands:
    def __init__(self, incoming: TextIO, outgoing: TextIO) -> None:
        self.incoming = incoming
        self.outgoing = outgoing
        self.sequence = 0

    def __call__(
        self, arguments: list[Any], *, cwd: Path, env: dict[str, str], timeout: int
    ) -> str:
        sequence = self.sequence
        self.sequence += 1
        request = json.dumps(
            {
                "kind": "command",
                "id": sequence,
                "argv": [os.fspath(value) for value in arguments],
                "cwd": str(cwd),
                "env": env,
                "timeout_seconds": timeout,
            }
        )
        if len(request) > 65_536 or sequence >= 8:
            raise ValueError("Runtime command exceeds its protocol limit")
        self.outgoing.write(request + "\n")
        self.outgoing.flush()
        line = self.incoming.readline(65_537)
        if len(line) > 65_536 or not line.endswith("\n"):
            raise ValueError("Runtime host response is missing or oversized")
        result = json.loads(line)
        if (
            not isinstance(result, dict)
            or set(result) != {"kind", "id", "returncode", "stdout"}
            or result["kind"] != "result"
            or type(result["id"]) is not int
            or result["id"] != sequence
            or type(result["returncode"]) is not int
            or result["returncode"] != 0
            or not isinstance(result["stdout"], str)
        ):
            raise ValueError("Runtime host did not complete the requested command")
        return result["stdout"]


def _cancellation_check(root: Path | None, marker: Path | None) -> Callable[[], bool] | None:
    if marker is None:
        return None
    if (
        root is None
        or not root.is_absolute()
        or not marker.is_absolute()
        or ".." in root.parts
        or ".." in marker.parts
        or marker.parent != root.parent
        or re.fullmatch(r"\.runtime-cancel-[0-9a-f]{32}", marker.name) is None
    ):
        raise ValueError("Runtime cancellation marker is not owned by this operation")

    def cancelled() -> bool:
        try:
            marker.lstat()
        except FileNotFoundError:
            return False
        except OSError:
            return True
        return True

    return cancelled


def main(arguments: Sequence[str] | None = None) -> int:
    """Internal native-owner protocol; this worker never launches commands itself."""
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("operation", choices=("plan", "install"))
    parser.add_argument("--resources", type=Path, required=True)
    parser.add_argument("--backend", choices=("cpu", "cuda", "rocm"), default="cpu")
    parser.add_argument("--verified-backend-abi", default="")
    parser.add_argument("--root", type=Path)
    parser.add_argument("--accept-plan")
    parser.add_argument("--cancel-file", type=Path, help=argparse.SUPPRESS)
    options = parser.parse_args(arguments)
    if options.operation == "install" and (options.root is None or not options.accept_plan):
        parser.error("install requires --root and --accept-plan")
    try:
        if options.operation == "plan" and options.cancel_file is not None:
            raise ValueError("Runtime cancellation marker requires an install operation")
        cancelled = _cancellation_check(options.root, options.cancel_file)
        host = current_host()
        host = RuntimeHost(
            host.platform, host.os_version, host.glibc_version, options.verified_backend_abi
        )
        plan = load_plan(options.resources, options.backend, host)
        if options.operation == "plan":
            event = {
                "kind": "plan",
                "contract_version": "cortana.runtime-installer.v1",
                "plan_digest": plan.approval_digest,
                "backend": plan.backend,
                "platform": plan.platform,
                "python_version": plan.python_version,
                "uv_version": plan.uv_version,
                "health_sha256": hashlib.sha256(plan.health_script).hexdigest(),
                "adapter_sha256": hashlib.sha256(plan.adapter).hexdigest(),
                "archive_download_bytes": plan.python_archive.size_bytes
                + plan.uv_archive.size_bytes,
                "archives": [asdict(plan.python_archive), asdict(plan.uv_archive)],
            }
        else:
            installed = install_environment(
                plan,
                options.root,
                accepted_digest=options.accept_plan,
                execute=_HostCommands(sys.stdin, sys.stdout),
                cancelled=cancelled,
                operation_id=(
                    options.cancel_file.name.removeprefix(".runtime-cancel-")
                    if options.cancel_file
                    else None
                ),
            )
            event = {
                "kind": "installed",
                "contract_version": "cortana.runtime-installer.v1",
                "plan_digest": plan.approval_digest,
                "directory": str(installed.directory),
                "python": str(installed.python),
                "adapter": str(installed.adapter),
            }
    except (OSError, ValueError, RuntimeError, KeyError, TypeError):
        event = {"kind": "error", "code": "runtime_installation_failed"}
        print(json.dumps(event), flush=True)
        return 1
    print(json.dumps(event), flush=True)
    return 0


def install_environment(
    plan: RuntimePlan,
    root: Path,
    *,
    accepted_digest: str,
    execute: Any = None,
    fetch: Any = _open_archive,
    cancelled: Callable[[], bool] | None = None,
    operation_id: str | None = None,
) -> InstalledEnvironment:
    if accepted_digest != plan.approval_digest:
        raise ValueError("Runtime installation requires approval for this exact plan")
    if execute is None:
        raise ValueError("Runtime installation requires an owned native command runner")
    if plan.environment_layout != ENVIRONMENT_LAYOUT:
        raise ValueError("Runtime environment layout is unsupported")
    if operation_id is not None and re.fullmatch(r"[0-9a-f]{32}", operation_id) is None:
        raise ValueError("Runtime operation identifier is invalid")
    _check_cancelled(cancelled)
    host = current_host()
    if host.platform != plan.platform:
        raise ValueError("Runtime plan does not match the current host")
    for required, observed in (
        (plan.minimum_os, host.os_version),
        (plan.minimum_glibc, host.glibc_version),
    ):
        if required and _version(observed) < _version(required):
            raise ValueError("Runtime host does not meet the approved plan")
    if root.is_symlink():
        raise ValueError("Managed runtime root must not be a link")
    root = root.absolute()
    with _installation_lock(root):
        root.mkdir(mode=0o700, exist_ok=True)
        if root.is_symlink() or not root.is_dir():
            raise ValueError("Managed runtime root must be a directory")
        _check_cancelled(cancelled)
        return _install_locked(plan, root, execute, fetch, cancelled, operation_id)


def _install_locked(
    plan: RuntimePlan,
    root: Path,
    execute: Any,
    fetch: Any,
    cancelled: Callable[[], bool] | None,
    operation_id: str | None,
) -> InstalledEnvironment:
    if any(root.glob(".runtime-removal-*.json")):
        raise RuntimeError("Finish the pending runtime removal before installing environments")
    destination = root / plan.approval_digest
    _remove_abandoned_installs(root, keep=destination)
    pending = {
        "contract_version": "cortana.python-runtime-pending.v1",
        "plan_digest": plan.approval_digest,
    }
    if operation_id is not None:
        pending["operation_id"] = operation_id
    if destination.exists() or destination.is_symlink():
        if destination.is_symlink() or not destination.is_dir():
            raise ValueError("Managed runtime destination must be a directory")
        if (destination / ".cortana-runtime.json").exists():
            raise ValueError("This runtime environment is already installed")
        try:
            previous = json.loads(_read_file(destination / ".install-pending.json"))
        except (OSError, ValueError):
            raise ValueError("Refusing to replace an unrecognized runtime directory") from None
        if (
            not isinstance(previous, dict)
            or previous.get("contract_version") != pending["contract_version"]
            or previous.get("plan_digest") != pending["plan_digest"]
            or set(previous) - {"contract_version", "plan_digest", "operation_id"}
            or (
                "operation_id" in previous
                and (
                    not isinstance(previous["operation_id"], str)
                    or re.fullmatch(r"[0-9a-f]{32}", previous["operation_id"]) is None
                )
            )
        ):
            raise ValueError("Refusing to replace a different pending runtime installation")
        shutil.rmtree(destination)
    _create_pending_directory(root, destination, pending)
    try:
        archive_cache = _managed_cache(root, "archive-cache", operation_id)
        wheel_cache = _managed_cache(root, "wheel-cache", operation_id)
        for label, pin in (("python-dist", plan.python_archive), ("uv-dist", plan.uv_archive)):
            archive = _download(
                pin,
                archive_cache,
                fetch=fetch,
                cancelled=cancelled,
                temporary_directory=destination,
            )
            _extract_archive(archive, pin, destination / label, cancelled=cancelled)
        windows = plan.platform.startswith("windows-")
        python = (
            destination / "python-dist/python" / ("python.exe" if windows else "bin/python3.11")
        )
        uv_directory = {
            "macos-aarch64": "uv-aarch64-apple-darwin",
            "linux-x86_64": "uv-x86_64-unknown-linux-gnu",
            "windows-x86_64": "",
        }[plan.platform]
        uv = destination / "uv-dist" / uv_directory / ("uv.exe" if windows else "uv")
        for tool in (python, uv):
            if tool.is_symlink() or not tool.is_file():
                raise ValueError("Runtime archive did not provide its expected executable")
        profile = destination / "profile"
        profile.mkdir(mode=0o700)
        (profile / "pyproject.toml").write_bytes(plan.project)
        (profile / "uv.lock").write_bytes(plan.lock)
        environment = {
            key: value
            for key, value in os.environ.items()
            if key
            in {
                "PATH",
                "HOME",
                "USERPROFILE",
                "LOCALAPPDATA",
                "SYSTEMROOT",
                "WINDIR",
                "COMSPEC",
                "TMP",
                "TEMP",
                "TMPDIR",
                "LANG",
                "LC_ALL",
                "SSL_CERT_FILE",
                "SSL_CERT_DIR",
            }
        }
        venv = destination / "environment"
        temporary = destination / "temporary"
        temporary.mkdir(mode=0o700)
        environment.update(
            UV_NO_CONFIG="1",
            UV_EXCLUDE_NEWER="7 days",
            UV_PYTHON_DOWNLOADS="never",
            UV_LINK_MODE="copy",
            UV_SYSTEM_CERTS="1",
            UV_CACHE_DIR=str(wheel_cache),
            UV_PROJECT_ENVIRONMENT=str(venv),
            UV_HTTP_TIMEOUT="30",
            UV_CONCURRENT_DOWNLOADS="2",
            HF_HUB_OFFLINE="1",
            TRANSFORMERS_OFFLINE="1",
            TMPDIR=str(temporary),
            TMP=str(temporary),
            TEMP=str(temporary),
            HF_HOME=str(destination / "cache/huggingface"),
            TORCH_HOME=str(destination / "cache/torch"),
            TORCHINDUCTOR_CACHE_DIR=str(destination / "cache/torchinductor"),
            XDG_CACHE_HOME=str(destination / "cache/xdg"),
        )

        # Only the step that downloads gets these: they can hold a password.
        proxies = {
            key: value
            for key, value in os.environ.items()
            if key.upper() in {"HTTPS_PROXY", "HTTP_PROXY", "ALL_PROXY", "NO_PROXY"}
        }

        def run(*arguments: Any, timeout: int = 600, env: dict[str, str] = environment) -> str:
            _check_cancelled(cancelled)
            result = str(execute(list(arguments), cwd=profile, env=env, timeout=timeout))
            _check_cancelled(cancelled)
            return result

        if run(uv, "--version", timeout=10).split()[:2] != ["uv", plan.uv_version]:
            raise ValueError("Runtime uv version does not match its pin")
        if (
            run(python, "--version", timeout=10).strip()
            != f"Python {plan.python_version.split('+')[0]}"
        ):
            raise ValueError("Runtime Python version does not match its pin")
        run(
            uv,
            "--quiet",
            "lock",
            "--locked",
            "--offline",
            "--project",
            str(profile),
            "--python",
            str(python),
            "--no-python-downloads",
        )
        run(uv, "--quiet", "venv", "--python", str(python), "--no-python-downloads", str(venv))
        run(
            uv,
            "--quiet",
            "sync",
            "--frozen",
            "--no-build",
            "--no-install-project",
            "--no-editable",
            "--no-dev",
            "--no-python-downloads",
            "--python",
            str(python),
            "--project",
            str(profile),
            timeout=WHEEL_DOWNLOAD_SECONDS,
            env=environment | proxies,
        )
        installed_python = venv / ("Scripts/python.exe" if windows else "bin/python")
        adapter = destination / "adapter.pyz"
        adapter.write_bytes(plan.adapter)
        package_names = [
            dependency.split("==")[0]
            for dependency in tomllib.loads(plan.project.decode())["project"]["dependencies"]
        ]
        health = json.loads(
            run(
                installed_python,
                "-I",
                "-c",
                plan.health_script.decode("utf-8"),
                json.dumps(package_names),
                str(adapter),
                timeout=120,
            )
        )
        _validate_health(plan, health)
        if _read_file(adapter) != plan.adapter:
            raise ValueError("Runtime installation changed its approved adapter")
        if (profile / "uv.lock").read_bytes() != plan.lock:
            raise ValueError("Runtime installation changed its dependency lock")
        receipt = {
            "contract_version": "cortana.python-runtime-install.v2",
            "installation_id": os.urandom(16).hex(),
            "plan_digest": plan.approval_digest,
            "backend": plan.backend,
            "platform": plan.platform,
            "python": str(installed_python.relative_to(destination)),
            "adapter": "adapter.pyz",
            "adapter_sha256": hashlib.sha256(plan.adapter).hexdigest(),
            "health_sha256": hashlib.sha256(plan.health_script).hexdigest(),
            "health": health,
        }
        temporary = destination / ".receipt-pending.json"
        temporary.write_text(json.dumps(receipt, sort_keys=True) + "\n")
        _check_cancelled(cancelled)
        os.replace(temporary, destination / ".cortana-runtime.json")
        (destination / ".install-pending.json").unlink()
        return InstalledEnvironment(destination, installed_python, adapter)
    except BaseException:
        shutil.rmtree(destination)
        raise


def _remove_abandoned_installs(root: Path, *, keep: Path) -> None:
    """Delete what a killed install left. The caller holds the installation lock."""
    for entry in list(root.iterdir()):
        if entry == keep or entry.is_symlink() or not entry.is_dir():
            continue
        if re.fullmatch(r"\.runtime-pending-(?:[0-9a-f]{32}-)?[a-z0-9_]{8}", entry.name) is None:
            if (
                re.fullmatch(r"[0-9a-f]{64}", entry.name) is None
                or (entry / ".cortana-runtime.json").exists()
            ):
                continue
            try:
                pending = json.loads(_read_file(entry / ".install-pending.json", 1024))
            except (OSError, ValueError):
                continue
            if (
                not isinstance(pending, dict)
                or pending.get("contract_version") != "cortana.python-runtime-pending.v1"
                or pending.get("plan_digest") != entry.name
            ):
                continue
        # A leftover that cannot be deleted must not stop the new install.
        shutil.rmtree(entry, ignore_errors=True)


def _create_pending_directory(root: Path, destination: Path, pending: dict[str, str]) -> None:
    prefix = (
        f".runtime-pending-{pending['operation_id']}-"
        if "operation_id" in pending
        else ".runtime-pending-"
    )
    _create_owned_directory(root, destination, ".install-pending.json", pending, prefix)


def _managed_cache(root: Path, kind: str, operation_id: str | None) -> Path:
    destination = root / kind
    if destination.exists() or destination.is_symlink():
        if destination.is_symlink() or not destination.is_dir():
            raise ValueError("Managed runtime cache must be a directory")
        try:
            owner = json.loads(_read_file(destination / ".cortana-cache.json", 4096))
        except (OSError, ValueError):
            raise ValueError("Managed runtime cache has no valid ownership record") from None
        if (
            not isinstance(owner, dict)
            or set(owner) != {"contract_version", "kind", "cache_id"}
            or owner["contract_version"] != "cortana.python-runtime-cache.v1"
            or owner["kind"] != kind
            or not isinstance(owner["cache_id"], str)
            or re.fullmatch(r"[0-9a-f]{32}", owner["cache_id"]) is None
        ):
            raise ValueError("Managed runtime cache ownership does not match")
    else:
        owner = {
            "contract_version": "cortana.python-runtime-cache.v1",
            "kind": kind,
            "cache_id": os.urandom(16).hex(),
        }
        prefix = f".runtime-pending-{operation_id}-" if operation_id else ".runtime-pending-"
        _create_owned_directory(root, destination, ".cortana-cache.json", owner, prefix)
    return destination


def _create_owned_directory(
    root: Path, destination: Path, marker_name: str, marker_value: dict[str, str], prefix: str
) -> None:
    staging = Path(tempfile.mkdtemp(prefix=prefix, dir=root))
    published = False
    try:
        with (staging / marker_name).open("x") as marker:
            json.dump(marker_value, marker)
            marker.flush()
            os.fsync(marker.fileno())
        os.rename(staging, destination)
        published = True
    finally:
        if not published:
            shutil.rmtree(staging)


def _validate_health(plan: RuntimePlan, health: dict[str, Any]) -> None:
    expected = dict(
        dependency.split("==")
        for dependency in tomllib.loads(plan.project.decode())["project"]["dependencies"]
    )
    packages = health.get("packages", {})
    if health.get("python") != plan.python_version.split("+")[0] or any(
        not isinstance(packages.get(name), str) or packages[name].split("+", 1)[0] != version
        for name, version in expected.items()
    ):
        raise ValueError("Installed runtime packages do not match the approved profile")
    if plan.backend != "cpu":
        observed = health.get("cuda" if plan.backend == "cuda" else "hip")
        required = "13.2" if plan.backend == "cuda" else "7.2"
        if (
            health.get("cuda_available") is not True
            or not isinstance(observed, str)
            or not (observed == required or observed.startswith(required + "."))
        ):
            raise ValueError("Installed runtime accelerator is unavailable or incompatible")


def uninstall_environment(plan: RuntimePlan, root: Path, *, accepted_digest: str) -> None:
    if accepted_digest != plan.approval_digest:
        raise ValueError("Runtime removal requires approval for this exact plan")
    destination = root / plan.approval_digest
    if root.is_symlink() or destination.is_symlink():
        raise ValueError("Managed runtime directory must not be a link")
    with _installation_lock(root):
        receipt = json.loads(_read_file(destination / ".cortana-runtime.json"))
        if (
            receipt.get("contract_version") != "cortana.python-runtime-install.v2"
            or receipt.get("plan_digest") != plan.approval_digest
        ):
            raise ValueError("Runtime removal requires a matching installation receipt")
        shutil.rmtree(destination)


@contextmanager
def _installation_lock(root: Path) -> Iterator[None]:
    legacy = root / ".cortana-runtime.lock"
    if legacy.exists() or legacy.is_symlink():
        raise ValueError("Legacy runtime layout requires its original installer for cleanup")
    path = root.parent / ROOT_LOCK
    descriptor = os.open(
        path,
        os.O_RDWR | os.O_CREAT | getattr(os, "O_NOFOLLOW", 0) | getattr(os, "O_NONBLOCK", 0),
        0o600,
    )
    acquired = False
    try:
        metadata = os.fstat(descriptor)
        if path.is_symlink() or not stat.S_ISREG(metadata.st_mode) or metadata.st_nlink != 1:
            raise ValueError("Managed runtime lock must be a regular owned file")
        try:
            if sys.platform == "win32":
                import msvcrt

                if metadata.st_size == 0:
                    os.write(descriptor, b"0")
                os.lseek(descriptor, 0, os.SEEK_SET)
                msvcrt.locking(descriptor, msvcrt.LK_NBLCK, 1)
            else:
                import fcntl

                fcntl.flock(descriptor, fcntl.LOCK_EX | fcntl.LOCK_NB)
            acquired = True
        except OSError:
            raise RuntimeError("Another runtime installation is already running") from None
        yield
    finally:
        if acquired:
            if sys.platform == "win32":
                os.lseek(descriptor, 0, os.SEEK_SET)
                msvcrt.locking(descriptor, msvcrt.LK_UNLCK, 1)
            else:
                fcntl.flock(descriptor, fcntl.LOCK_UN)
        os.close(descriptor)


if __name__ == "__main__":
    raise SystemExit(main())
