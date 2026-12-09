"""Run real-model Cortana acceptance with Docker networking disabled."""

from __future__ import annotations

import hashlib
import json
import os
import re
import tempfile
import time
import urllib.parse
import urllib.request
from pathlib import Path
from typing import Any

ROOT = Path(__file__).resolve().parents[2]
MANIFEST = ROOT / "eval/models/minilm-offline-v1.json"
MAX_MODEL_BYTES = 100_000_000


def file_digest(path: Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as stream:
        while block := stream.read(65_536):
            digest.update(block)
    return digest.hexdigest()


def checked_files(manifest: dict[str, Any]) -> list[dict[str, Any]]:
    if (
        manifest.get("contract_version") != "cortana.offline-test-model.v1"
        or not re.fullmatch(r"[A-Za-z0-9_-]+/[A-Za-z0-9_.-]+", manifest.get("model_id", ""))
        or not re.fullmatch(r"[0-9a-f]{40}", manifest.get("revision", ""))
        or not isinstance(manifest.get("files"), list)
        or not manifest["files"]
    ):
        raise ValueError("Invalid offline model manifest")
    seen = set()
    total = 0
    for entry in manifest["files"]:
        name = entry.get("path", "")
        size = entry.get("size_bytes")
        if (
            not isinstance(name, str)
            or not name
            or any(part in {"", ".", ".."} for part in name.split("/"))
            or "\\" in name
            or ":" in name
            or name in seen
            or not isinstance(size, int)
            or isinstance(size, bool)
            or size <= 0
            or not re.fullmatch(r"[0-9a-f]{64}", entry.get("sha256", ""))
        ):
            raise ValueError("Invalid offline model manifest file")
        seen.add(name)
        total += size
    if total > MAX_MODEL_BYTES:
        raise ValueError("Offline model manifest exceeds the size limit")
    return manifest["files"]


def verify_model(manifest: dict[str, Any], cache: Path) -> None:
    for entry in checked_files(manifest):
        path = cache / entry["path"]
        if (
            path.is_symlink()
            or not path.is_file()
            or path.stat().st_size != entry["size_bytes"]
            or file_digest(path) != entry["sha256"]
        ):
            raise ValueError("Offline model artifact verification failed")


def ensure_model(
    manifest: dict[str, Any], cache: Path, *, fetch: Any = urllib.request.urlopen
) -> None:
    for entry in checked_files(manifest):
        destination = cache / entry["path"]
        if destination.exists() or destination.is_symlink():
            verify_model({**manifest, "files": [entry]}, cache)
            continue
        destination.parent.mkdir(parents=True, exist_ok=True)
        url = (
            f"https://huggingface.co/{manifest['model_id']}/resolve/{manifest['revision']}/"
            + urllib.parse.quote(entry["path"], safe="/")
        )
        temporary = None
        try:
            with tempfile.NamedTemporaryFile(dir=destination.parent, delete=False) as output:
                temporary = Path(output.name)
                digest = hashlib.sha256()
                count = 0
                deadline = time.monotonic() + 180
                with fetch(url, timeout=30) as response:
                    while block := response.read(65_536):
                        count += len(block)
                        if count > entry["size_bytes"] or time.monotonic() > deadline:
                            raise ValueError("Offline model artifact verification failed")
                        digest.update(block)
                        output.write(block)
                if count != entry["size_bytes"] or digest.hexdigest() != entry["sha256"]:
                    raise ValueError("Offline model artifact verification failed")
            os.replace(temporary, destination)
        finally:
            if temporary is not None:
                temporary.unlink(missing_ok=True)


def architecture() -> str:
    import platform

    names = {"aarch64": "arm64", "arm64": "arm64", "x86_64": "amd64", "AMD64": "amd64"}
    try:
        return names[platform.machine()]
    except KeyError:
        raise ValueError("Offline acceptance requires Linux-compatible arm64 or amd64") from None


def command(
    arguments: list[str],
    *,
    timeout: int = 120,
    input_text: str | None = None,
    log_path: Path | None = None,
) -> str:
    import subprocess

    if log_path is not None:
        with log_path.open("w") as log:
            result = subprocess.run(
                arguments,
                input=input_text,
                text=True,
                stdout=log,
                stderr=subprocess.STDOUT,
                timeout=timeout,
                check=False,
            )
        if result.returncode:
            raise RuntimeError(f"{arguments[0]} command failed: {log_path.read_text()[-2000:]}")
        return ""
    result = subprocess.run(
        arguments, input=input_text, text=True, capture_output=True, timeout=timeout, check=False
    )
    if result.returncode:
        raise RuntimeError(f"{arguments[0]} command failed: {result.stderr[-2000:]}")
    return result.stdout


def prepare(manifest: dict[str, Any], cache: Path) -> None:
    ensure_model(manifest, cache / "model")
    for image in (
        manifest["runtime_images"][architecture()],
        manifest["build_images"][architecture()],
    ):
        command(["docker", "pull", image], timeout=900)


def build_cli(manifest: dict[str, Any], cache: Path, source_archive: Path, source_sha: str) -> None:
    import uuid

    name = f"cortana-offline-build-{uuid.uuid4().hex}"
    output = cache / "build"
    output.mkdir(parents=True, exist_ok=True)
    (cache / "build-container.json").write_text(json.dumps({"name": name, "state": "planned"}))
    created = False
    try:
        command(
            [
                "docker",
                "create",
                "--name",
                name,
                "--pull=never",
                "--platform",
                f"linux/{architecture()}",
                "--cpus=2",
                "--memory=4g",
                "--pids-limit=256",
                "--mount",
                f"type=bind,src={source_archive.resolve()},dst=/source.tar,readonly",
                "--mount",
                f"type=bind,src={output.resolve()},dst=/output",
                manifest["build_images"][architecture()],
                "sh",
                "-ec",
                "apk add --no-cache build-base; mkdir /source; "
                "tar -xf /source.tar -C /source --strip-components=1; cd /source; "
                "cargo build --release --locked --bin cortana --jobs 2; "
                "cp target/release/cortana /output/cortana",
            ]
        )
        created = True
        command(["docker", "start", "--attach", name], timeout=1800, log_path=cache / "build.log")
        (output / "build-receipt.json").write_text(
            json.dumps(
                {
                    "source_sha": source_sha,
                    "source_archive_sha256": file_digest(source_archive),
                    "architecture": architecture(),
                    "cli_sha256": file_digest(output / "cortana"),
                }
            )
        )
    finally:
        if created:
            command(["docker", "rm", "--force", name])
        (cache / "build-container.json").write_text(
            json.dumps({"name": name, "state": "removed" if created else "not_created"})
        )


def verified_cli(cache: Path, source_sha: str, arch: str) -> Path:
    executable = cache / "build/cortana"
    receipt = json.loads((cache / "build/build-receipt.json").read_text())
    if (
        executable.is_symlink()
        or not executable.is_file()
        or receipt.get("source_sha") != source_sha
        or receipt.get("architecture") != arch
        or receipt.get("cli_sha256") != file_digest(executable)
    ):
        raise ValueError("The CLI does not match the built acceptance candidate")
    return executable


def assert_network_isolated(
    mode: str, interface_flags: dict[str, int], ipv4_routes: str, ipv6_routes: str
) -> None:
    if mode != "none" or interface_flags.get("lo", 0) & 0x9 != 0x9:
        raise ValueError("Offline acceptance requires a loopback-only network namespace")
    if any(flags & 0x1 for name, flags in interface_flags.items() if name != "lo"):
        raise ValueError("Offline acceptance has an active external network interface")
    route_interfaces = [
        line.split()[0]
        for line in ipv4_routes.splitlines()
        if line.split() and line.split()[0] != "Iface"
    ]
    route_interfaces += [line.split()[-1] for line in ipv6_routes.splitlines() if line.split()]
    if any(name != "lo" for name in route_interfaces):
        raise ValueError("Offline acceptance has an external network route")


def host_container_user() -> str:
    if not hasattr(os, "getuid") or not hasattr(os, "getgid"):
        raise ValueError("Offline acceptance requires a POSIX Docker host")
    return f"{os.getuid()}:{os.getgid()}"


def run_acceptance(manifest: dict[str, Any], cache: Path, source_sha: str) -> dict[str, Any]:
    import uuid

    from offline_acceptance_contract import (
        DOCUMENT,
        MEMORY_CONTENT,
        MEMORY_QUERY,
        MEMORY_TITLE,
        PROJECT,
        QUERY,
        TOKEN_BUDGET,
        assert_offline_results,
    )

    if not re.fullmatch(r"[0-9a-f]{40}", source_sha):
        raise ValueError("An exact source SHA is required")
    verify_model(manifest, cache / "model")
    cli = verified_cli(cache, source_sha, architecture())
    name = f"cortana-offline-run-{uuid.uuid4().hex}"
    image = manifest["runtime_images"][architecture()]
    container_user = host_container_user()
    started = time.monotonic()
    with tempfile.TemporaryDirectory(prefix="cortana-offline-work-") as temporary:
        work = Path(temporary)
        router = [
            "text-embeddings-router",
            "--model-id",
            "/model",
            "--dtype",
            "float32",
            "--hostname",
            "127.0.0.1",
            "--port",
            "6999",
            "--max-batch-tokens",
            "2048",
            "--max-concurrent-requests",
            "8",
            "--tokenization-workers",
            "2",
        ]
        (work / "config.toml").write_text(
            'data_dir = "/work/data"\n[embedding]\nbase_url = "http://127.0.0.1:6999/v1"\n'
            f'model = "/model"\ndimension = {manifest["dimensions"]}\nrequest_timeout_seconds = 5\n'
            f"[embedding.service]\ncommand = {json.dumps(router)}\nstartup_timeout_seconds = 120\n"
        )
        (cache / "acceptance-container.json").write_text(
            json.dumps({"name": name, "state": "planned"})
        )
        created = False
        try:
            command(
                [
                    "docker",
                    "create",
                    "--name",
                    name,
                    "--pull=never",
                    "--network=none",
                    "--user",
                    container_user,
                    "--platform",
                    f"linux/{architecture()}",
                    "--cpus=2",
                    "--memory=2g",
                    "--pids-limit=256",
                    "--env",
                    "HF_HUB_OFFLINE=1",
                    "--env",
                    "RAYON_NUM_THREADS=2",
                    "--env",
                    "OMP_NUM_THREADS=2",
                    "--env",
                    "OPENBLAS_NUM_THREADS=2",
                    "--mount",
                    f"type=bind,src={cli.resolve()},dst=/cortana,readonly",
                    "--mount",
                    f"type=bind,src={(cache / 'model').resolve()},dst=/model,readonly",
                    "--mount",
                    f"type=bind,src={work.resolve()},dst=/work",
                    "--entrypoint",
                    "/cortana",
                    image,
                    "--config",
                    "/work/config.toml",
                    "embedding-service",
                ]
            )
            created = True
            command(["docker", "start", name])
            network_mode = json.loads(command(["docker", "inspect", name]))[0]["HostConfig"][
                "NetworkMode"
            ]
            interfaces = command(["docker", "exec", name, "cat", "/proc/net/dev"])
            interface_names = [
                line.split(":", 1)[0].strip() for line in interfaces.splitlines() if ":" in line
            ]
            interface_flags = {
                interface: int(
                    command(
                        ["docker", "exec", name, "cat", f"/sys/class/net/{interface}/flags"]
                    ).strip(),
                    16,
                )
                for interface in interface_names
            }
            ipv4_routes = command(["docker", "exec", name, "cat", "/proc/net/route"])
            ipv6_routes = command(["docker", "exec", name, "cat", "/proc/net/ipv6_route"])
            network = {
                "mode": network_mode,
                "interfaces": interface_flags,
                "ipv4_routes": ipv4_routes,
                "ipv6_routes": ipv6_routes,
            }
            (cache / "network-proof.json").write_text(json.dumps(network, indent=2) + "\n")
            assert_network_isolated(network_mode, interface_flags, ipv4_routes, ipv6_routes)

            def app(*arguments: str, input_text: str | None = None) -> str:
                return command(
                    [
                        "docker",
                        "exec",
                        "-i",
                        name,
                        "/cortana",
                        "--config",
                        "/work/config.toml",
                        *arguments,
                    ],
                    input_text=input_text,
                    timeout=180,
                )

            ingested = app("ingest", "-", input_text=json.dumps(DOCUMENT) + "\n")
            if "changed=1" not in ingested:
                raise RuntimeError("Synthetic document ingestion did not change one document")
            search = json.loads(app("search", QUERY, "--project", PROJECT))
            context = json.loads(
                app("context", QUERY, "--project", PROJECT, "--max-tokens", str(TOKEN_BUDGET))
            )
            remembered = json.loads(
                app(
                    "memory",
                    "remember",
                    "--kind",
                    "preference",
                    "--content-type",
                    "preference",
                    "--retention-tier",
                    "durable",
                    "--scope",
                    "workspace",
                    "--project",
                    PROJECT,
                    "--title",
                    MEMORY_TITLE,
                    "--content",
                    MEMORY_CONTENT,
                    "--source",
                    "offline-fixture",
                    "--source-id",
                    "preference-1",
                    "--dedupe-key",
                    "m1-164:preference-1",
                )
            )
            recalled = json.loads(app("memory", "recall", MEMORY_QUERY, "--project", PROJECT))
            memory_context = json.loads(
                app(
                    "context", MEMORY_QUERY, "--project", PROJECT, "--max-tokens", str(TOKEN_BUDGET)
                )
            )
            verdict = assert_offline_results(search, context, remembered, recalled, memory_context)
            return {
                "schema": 1,
                "source_sha": source_sha,
                "cli_sha256": file_digest(cli),
                "model_id": manifest["model_id"],
                "model_revision": manifest["revision"],
                "runtime_image": image,
                "architecture": architecture(),
                "container_user": container_user,
                "network": network,
                "harness_sha256": file_digest(Path(__file__)),
                "contract_sha256": file_digest(
                    ROOT / "scripts/eval/offline_acceptance_contract.py"
                ),
                "deterministic_offline_flag": False,
                "result": verdict,
                "duration_seconds": round(time.monotonic() - started, 3),
            }
        finally:
            if created:
                try:
                    command(
                        ["docker", "logs", "--tail", "100", name], log_path=cache / "acceptance.log"
                    )
                finally:
                    command(["docker", "rm", "--force", name])
            (cache / "acceptance-container.json").write_text(
                json.dumps({"name": name, "state": "removed"})
            )


def main() -> None:
    import argparse

    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("action", choices=["prepare", "build", "run"])
    parser.add_argument("--cache", type=Path, required=True)
    parser.add_argument("--source-archive", type=Path)
    parser.add_argument("--source-sha")
    parser.add_argument("--report", type=Path)
    args = parser.parse_args()
    cache = args.cache.resolve()
    cache.mkdir(parents=True, exist_ok=True)
    manifest = json.loads(MANIFEST.read_text())
    if args.action == "prepare":
        prepare(manifest, cache)
    elif args.action == "build":
        if args.source_archive is None or args.source_sha is None:
            parser.error("build requires --source-archive and --source-sha")
        if not re.fullmatch(r"[0-9a-f]{40}", args.source_sha):
            parser.error("build requires an exact source SHA")
        build_cli(manifest, cache, args.source_archive, args.source_sha)
    else:
        if args.report is None or args.source_sha is None:
            parser.error("run requires --report and --source-sha")
        report = run_acceptance(manifest, cache, args.source_sha)
        args.report.parent.mkdir(parents=True, exist_ok=True)
        args.report.write_text(json.dumps(report, indent=2) + "\n")
        print(json.dumps(report))


if __name__ == "__main__":
    main()
