#!/usr/bin/env python3
"""Evaluate retrieval against three bounded, pinned public Adea corpora."""

from __future__ import annotations

import argparse
import concurrent.futures
import json
import os
import re
import subprocess
import tempfile
import time
from pathlib import Path
from typing import Any

MANIFEST = Path(__file__).with_name("adea-retrieval-v1.json")
MAX_BLOB_BYTES = 256 * 1024
FETCH_WAITS = (5, 15, 45)
REPOSITORIES = {
    "adea-ai/ade/adea": 88672280,
    "adea-ai/ade/control-plane": 88668305,
    "adea-ai/misc/docs": 88877040,
}


def fetch_blobs(repository: str, revision: str, paths: set[str], workspace: Path) -> None:
    """Fetch the pinned files of one public project in two requests.

    GitLab limits anonymous requests per address, so one request per file made the gate fail at random.
    """
    checkout = workspace / repository.removeprefix("adea-ai/")
    git = ["git", "-C", str(checkout)]
    fetch = [*git, "fetch", "--quiet", "--depth=1"]
    url = f"https://gitlab.com/{repository}.git"

    def download(*arguments: str) -> None:
        for wait in (*FETCH_WAITS, None):
            result = subprocess.run(
                [*fetch, *arguments],
                capture_output=True,
                encoding="utf-8",
                check=False,
                env={**os.environ, "GIT_TERMINAL_PROMPT": "0"},
            )
            if result.returncode == 0:
                return
            if wait is not None:
                time.sleep(wait)
        raise ValueError(f"cannot fetch {repository} at {revision}: {result.stderr.strip()}")

    subprocess.run(["git", "init", "--quiet", str(checkout)], check=True)
    download("--filter=blob:none", url, revision)
    names = subprocess.run(
        [*git, "rev-parse", *(f"{revision}:{path}" for path in sorted(paths))],
        capture_output=True,
        encoding="utf-8",
        check=False,
    )
    if names.returncode != 0:
        raise ValueError(f"a pinned file of {repository} is missing at {revision}")
    download(url, *sorted(set(names.stdout.split())))


def read_blob(repository: str, revision: str, path: str, workspace: Path | None) -> dict[str, Any]:
    if workspace is None:
        with tempfile.TemporaryDirectory(prefix="cortana-adea-blob-") as directory:
            fetch_blobs(repository, revision, {path}, Path(directory))
            return read_blob(repository, revision, path, Path(directory))
    checkout = workspace / repository.removeprefix("adea-ai/")
    with subprocess.Popen(
        ["git", "-C", checkout, "show", f"{revision}:{path}"],
        stdout=subprocess.PIPE,
    ) as process:
        assert process.stdout is not None
        data = process.stdout.read(MAX_BLOB_BYTES + 1)
        if len(data) > MAX_BLOB_BYTES:
            process.terminate()
        elif process.wait() != 0:
            raise ValueError(f"cannot read {repository}:{path} at {revision}")
    if not 0 < len(data) <= MAX_BLOB_BYTES:
        raise ValueError(f"{repository}:{path} is empty or exceeds {MAX_BLOB_BYTES} bytes")
    is_documentation = path.endswith((".md", ".mdx"))
    metadata: dict[str, Any] = (
        {"format": "markdown"}
        if is_documentation
        else {"code": {"repository_id": repository, "revision": revision}}
    )
    return {
        "source": repository.rsplit("/", 1)[1],
        "source_id": f"{repository}:{path}",
        "title": path,
        "content": data.decode("utf-8"),
        "uri": f"https://gitlab.com/{repository}/-/blob/{revision}/{path}",
        "updated_at": "2026-01-01T00:00:00Z",
        "project": "public-adea-evaluation",
        "acl": [],
        "metadata": metadata,
    }


def materialize(manifest: dict[str, Any], workspace: Path | None) -> dict[str, Any]:
    cases = []
    targets = set()
    blobs = set()
    if len(manifest["corpora"]) != len(REPOSITORIES):
        raise ValueError("all three public projects must be represented")
    for corpus in manifest["corpora"]:
        repository = corpus["repository"]
        project_id = corpus["project_id"]
        revision = corpus["revision"]
        if REPOSITORIES.get(repository) != project_id or repository in targets:
            raise ValueError(f"invalid or duplicate public project {repository}")
        if not re.fullmatch(r"[0-9a-f]{40}", revision):
            raise ValueError(f"{repository} must pin a full Git revision")
        targets.add(repository)
        for case in corpus["cases"]:
            path = case["expected_path"]
            blobs.add((repository, revision, path))
            cases.append(
                {
                    "name": case["name"],
                    "query": case["query"],
                    "top_k": manifest["top_k"],
                    "expected_source_ids": [f"{repository}:{path}"],
                }
            )
        blobs.update((repository, revision, path) for path in corpus["distractor_paths"])
    if len(cases) < 50 or len({case["name"] for case in cases}) != len(cases):
        raise ValueError("evaluation requires at least 50 uniquely named cases")
    if len(blobs) > 80:
        raise ValueError("evaluation corpus exceeds 80 public blobs")
    answer = next(case for case in cases if case["name"] == manifest["answer_case"])
    with tempfile.TemporaryDirectory(prefix="cortana-adea-corpus-") as directory:
        if workspace is None:
            workspace = Path(directory)
            for repository, revision in sorted({blob[:2] for blob in blobs}):
                paths = {path for name, _, path in blobs if name == repository}
                fetch_blobs(repository, revision, paths, workspace)
        with concurrent.futures.ThreadPoolExecutor(max_workers=4) as pool:
            futures = [pool.submit(read_blob, *blob, workspace) for blob in sorted(blobs)]
            documents = [future.result() for future in futures]
    return {
        "version": manifest["version"],
        "thresholds": manifest["thresholds"],
        "structured_chunks": True,
        "heuristic_rerank": manifest["heuristic_rerank"],
        "documents": documents,
        "retrieval_cases": cases,
        "answer_case": {
            "query": answer["query"],
            "expected_source_id": answer["expected_source_ids"][0],
        },
    }


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--workspace",
        type=Path,
        help="use already-cloned pinned Git objects from the Adea group checkout",
    )
    parser.add_argument(
        "--cortana",
        type=Path,
        default=Path(os.environ.get("CARGO_TARGET_DIR", "target")) / "debug/cortana",
    )
    parser.add_argument("--baseline", action="store_true", help="disable heuristic reranking")
    arguments = parser.parse_args()
    manifest = json.loads(MANIFEST.read_text(encoding="utf-8"))
    if arguments.baseline:
        manifest["heuristic_rerank"] = False
    with tempfile.TemporaryDirectory(prefix="cortana-adea-eval-") as directory:
        fixture = Path(directory) / "fixture.json"
        fixture.write_text(json.dumps(materialize(manifest, arguments.workspace)), encoding="utf-8")
        result = subprocess.run(
            [arguments.cortana, "--offline", "eval", "--fixture", fixture],
            check=False,
            timeout=120,
        )
        return result.returncode


if __name__ == "__main__":
    raise SystemExit(main())
