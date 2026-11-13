from __future__ import annotations

import base64
import datetime as dt
import hashlib
import json
import os
import re
import time
import unicodedata
from collections.abc import Iterable
from pathlib import Path
from typing import Any
from urllib.parse import quote

import httpx

from . import _token_path
from .http import json_payload, retry_after_seconds
from .model import Document

_REPOSITORY = re.compile(r"^[A-Za-z0-9_.-]+/[A-Za-z0-9_.-]+$")
_TEXT_SUFFIXES = {
    ".c",
    ".cc",
    ".cfg",
    ".cpp",
    ".cs",
    ".css",
    ".dart",
    ".ex",
    ".exs",
    ".go",
    ".h",
    ".hpp",
    ".html",
    ".ini",
    ".java",
    ".js",
    ".json",
    ".jsx",
    ".kt",
    ".kts",
    ".less",
    ".md",
    ".mjs",
    ".php",
    ".py",
    ".rb",
    ".rs",
    ".sass",
    ".scss",
    ".sh",
    ".sql",
    ".swift",
    ".toml",
    ".ts",
    ".tsx",
    ".vue",
    ".xml",
    ".yaml",
    ".yml",
    ".zsh",
}
_TEXT_NAMES = {"Dockerfile", "Makefile", "Procfile", "LICENSE", "NOTICE"}
_EXCLUDED_PARTS = {
    ".git",
    ".github",
    "__pycache__",
    "build",
    "coverage",
    "dist",
    "node_modules",
    "target",
    "vendor",
}
MAX_BLOB_BYTES = 512 * 1024
MAX_TREE_ENTRIES = 100_000
MAX_REPOSITORIES = 32
MAX_TOKEN_FILE_BYTES = _token_path.MAX_TOKEN_FILE_BYTES
MAX_REQUEST_ATTEMPTS = 4
MAX_RETRY_WAIT_SECONDS = 30.0
_TRANSIENT_STATUSES = {500, 502, 503, 504}


def fetch(
    repositories: list[str],
    project: str,
    token_env: str = "GITHUB_TOKEN",
    token_path: Path | None = None,
    max_documents: int | None = None,
    client: httpx.Client | None = None,
) -> Iterable[Document]:
    """Fetch bounded, text-only snapshots from explicitly selected repositories.

    Repository selection is intentionally an allowlist. The connector never
    searches a user's account or follows links supplied by repository content.
    A complete snapshot fails closed when GitHub reports a truncated tree.
    """

    normalized = _normalize_repositories(repositories)
    if not normalized:
        raise RuntimeError("GitHub source requires at least one repository")
    if len(normalized) > MAX_REPOSITORIES:
        raise RuntimeError(f"GitHub source supports at most {MAX_REPOSITORIES} repositories")
    if max_documents is not None and max_documents <= 0:
        raise ValueError("max_documents must be greater than zero")
    token = _access_token(token_path, token_env)
    if not token:
        if token_path is not None:
            raise RuntimeError(f"GitHub token file has no access token: {token_path}")
        raise RuntimeError(f"GitHub token environment variable is not configured: {token_env}")

    owns_client = client is None
    # Authentication travels per request (see _get_json) so an injected
    # client gets the same headers as the owned one.
    session = client or httpx.Client(
        base_url="https://api.github.com", timeout=60, follow_redirects=False
    )
    try:
        emitted = 0
        for repository in normalized:
            if max_documents is not None and emitted >= max_documents:
                return
            metadata = _get_json(session, f"/repos/{repository}", token)
            if not isinstance(metadata, dict):
                raise RuntimeError(f"GitHub repository metadata is invalid: {repository}")
            branch = str(metadata.get("default_branch") or "").strip()
            if not branch or not _safe_ref(branch):
                raise RuntimeError(f"GitHub repository has no safe default branch: {repository}")
            updated_at = _parse_timestamp(metadata.get("pushed_at") or metadata.get("updated_at"))
            tree = _get_json(
                session,
                f"/repos/{repository}/git/trees/{quote(branch, safe='')}?recursive=1",
                token,
            )
            if not isinstance(tree, dict):
                raise RuntimeError(f"GitHub repository tree is invalid: {repository}")
            entries = tree.get("tree")
            if not isinstance(entries, list):
                raise RuntimeError(
                    f"GitHub repository tree has an invalid entry list: {repository}"
                )
            if len(entries) > MAX_TREE_ENTRIES:
                raise RuntimeError(f"GitHub repository tree is too large: {repository}")
            if tree.get("truncated") is True:
                raise RuntimeError(f"GitHub repository tree is truncated: {repository}")
            if tree.get("truncated") is not False:
                raise RuntimeError(
                    f"GitHub repository tree has an invalid truncation flag: {repository}"
                )
            seen_paths: set[str] = set()
            for entry in entries:
                if max_documents is not None and emitted >= max_documents:
                    return
                if not isinstance(entry, dict) or entry.get("type") not in (
                    "blob",
                    "tree",
                    "commit",
                ):
                    raise RuntimeError(f"GitHub repository tree has an invalid entry: {repository}")
                path = entry.get("path")
                if not isinstance(path, str) or not path:
                    raise RuntimeError(f"GitHub repository tree has an invalid path: {repository}")
                if path in seen_paths:
                    raise RuntimeError(f"GitHub repository tree has a duplicate path: {repository}")
                seen_paths.add(path)
                if entry["type"] != "blob" or not _is_indexable_path(path):
                    continue
                blob_sha = entry.get("sha")
                size = _positive_int(entry.get("size"))
                if (
                    not isinstance(blob_sha, str)
                    or re.fullmatch(r"[0-9a-f]{40}", blob_sha) is None
                    or size is None
                ):
                    raise RuntimeError(
                        f"GitHub repository tree has invalid blob metadata: {repository}:{path}"
                    )
                if size > MAX_BLOB_BYTES:
                    continue
                payload = _get_json(
                    session,
                    f"/repos/{repository}/git/blobs/{quote(blob_sha, safe='')}",
                    token,
                )
                content = _decode_blob(payload, repository, path, size, blob_sha)
                if content is None or not content.strip():
                    continue
                owner, repo = repository.split("/", 1)
                yield Document(
                    source="github",
                    source_id=f"{repository}:{path}:{blob_sha}",
                    title=f"{repository}: {path}",
                    content=content,
                    uri=f"https://github.com/{owner}/{repo}/blob/{quote(branch, safe='')}/{quote(path, safe='/')}",
                    updated_at=updated_at,
                    project=project,
                    metadata={
                        "repository": repository,
                        "path": path,
                        "blob_sha": blob_sha,
                        "default_branch": branch,
                    },
                )
                emitted += 1
    finally:
        if owns_client:
            session.close()


def _normalize_repositories(repositories: list[str]) -> list[str]:
    result: list[str] = []
    for value in repositories:
        repository = value.strip().strip("/")
        if not _REPOSITORY.fullmatch(repository):
            raise RuntimeError(f"GitHub repository must use owner/name form: {value}")
        normalized = repository.lower()
        if normalized not in result:
            result.append(normalized)
    return result


def _access_token(token_path: Path | None, token_env: str) -> str:
    if token_path is not None:
        path = validate_token_path(token_path)
        try:
            payload = json.loads(path.read_text(encoding="utf-8"))
        except (OSError, UnicodeError, json.JSONDecodeError) as error:
            raise RuntimeError(f"GitHub token file is not valid JSON: {path}") from error
        if not isinstance(payload, dict):
            raise RuntimeError(f"GitHub token file must contain a JSON object: {path}")
        token_value = payload.get("access_token") or payload.get("token")
        if not isinstance(token_value, str) or not token_value:
            raise RuntimeError(f"GitHub token file has no access token: {path}")
        token = token_value
        if len(token) > 16 * 1024 or any(
            _invalid_token_character(character) for character in token
        ):
            raise RuntimeError(f"GitHub token file contains an invalid access token: {path}")
        return token
    token = os.environ.get(token_env, "")
    if len(token) > 16 * 1024 or any(_invalid_token_character(character) for character in token):
        raise RuntimeError("GitHub token environment value is invalid")
    return token


def _invalid_token_character(character: str) -> bool:
    """Keep Python token validation aligned with Rust's ``char::is_control``."""

    return character.isspace() or unicodedata.category(character) == "Cc"


def validate_token_path(path: Path) -> Path:
    return _token_path.validate_token_file_path(path, "GitHub", MAX_TOKEN_FILE_BYTES)


def _get_json(client: httpx.Client, path: str, token: str) -> Any:
    headers = {
        "Accept": "application/vnd.github+json",
        "Authorization": f"Bearer {token}",
        "X-GitHub-Api-Version": "2022-11-28",
    }
    for attempt in range(MAX_REQUEST_ATTEMPTS):
        response = client.get(path, headers=headers)
        rate_limited = _rate_limited(response)
        if (rate_limited or response.status_code in _TRANSIENT_STATUSES) and (
            attempt < MAX_REQUEST_ATTEMPTS - 1
        ):
            delay = _retry_after(response, attempt)
            if delay is not None:
                time.sleep(delay)
                continue
        if rate_limited:
            raise RuntimeError(f"GitHub API request failed ({response.status_code}: rate limited)")
        try:
            response.raise_for_status()
        except httpx.HTTPStatusError as error:
            raise RuntimeError(f"GitHub API request failed ({response.status_code})") from error
        return json_payload(response)
    raise RuntimeError("GitHub API request retry budget exhausted")  # pragma: no cover


def _rate_limited(response: httpx.Response) -> bool:
    """GitHub signals primary and secondary rate limits with 429 or a marked 403."""
    if response.status_code == 429:
        return True
    return response.status_code == 403 and (
        response.headers.get("x-ratelimit-remaining") == "0" or "retry-after" in response.headers
    )


def _retry_after(response: httpx.Response, attempt: int) -> float | None:
    """Return None when a server-directed wait exceeds the per-retry budget."""
    delay = retry_after_seconds(response.headers.get("retry-after"))
    if delay is None and response.headers.get("x-ratelimit-remaining") == "0":
        # A primary rate limit names the epoch second its window resets.
        try:
            delay = float(response.headers.get("x-ratelimit-reset", "")) - time.time()
        except ValueError:
            delay = None
    if delay is not None:
        return max(0.1, delay) if delay <= MAX_RETRY_WAIT_SECONDS else None
    return min(MAX_RETRY_WAIT_SECONDS, 0.5 * float(2**attempt))


def _decode_blob(
    payload: Any, repository: str, path: str, expected_size: int, expected_sha: str
) -> str | None:
    if not isinstance(payload, dict) or payload.get("encoding") != "base64":
        raise RuntimeError(f"GitHub blob has an unsupported encoding: {repository}:{path}")
    encoded = payload.get("content")
    if not isinstance(encoded, str):
        raise RuntimeError(f"GitHub blob content is missing: {repository}:{path}")
    try:
        # GitHub wraps base64 content in lines; reject other extraneous characters.
        raw = base64.b64decode(encoded.replace("\n", "").replace("\r", ""), validate=True)
    except ValueError as error:
        raise RuntimeError(f"GitHub blob has invalid base64: {repository}:{path}") from error
    if len(raw) != expected_size:
        raise RuntimeError(f"GitHub blob size does not match tree: {repository}:{path}")
    header = f"blob {len(raw)}\0".encode("ascii")
    # nosemgrep: python.lang.security.insecure-hash-algorithms.insecure-hash-algorithm-sha1 -- Git's blob id is SHA-1 by format; checks integrity, not a security boundary
    if hashlib.sha1(header + raw, usedforsecurity=False).hexdigest() != expected_sha:
        raise RuntimeError(f"GitHub blob identity does not match tree: {repository}:{path}")
    if b"\x00" in raw:
        return None
    try:
        content = raw.decode("utf-8")
    except UnicodeDecodeError:
        return None
    return content


def _is_indexable_path(path: str) -> bool:
    if not path or path.startswith("/") or "\\" in path:
        return False
    parts = path.split("/")
    if any(not part or part in {".", ".."} or part in _EXCLUDED_PARTS for part in parts):
        return False
    name = parts[-1]
    return name in _TEXT_NAMES or any(name.lower().endswith(suffix) for suffix in _TEXT_SUFFIXES)


def _safe_ref(value: str) -> bool:
    return bool(value) and ".." not in value and "\x00" not in value and "\\" not in value


def _positive_int(value: Any) -> int | None:
    return value if isinstance(value, int) and not isinstance(value, bool) and value >= 0 else None


def _parse_timestamp(value: Any) -> dt.datetime:
    if isinstance(value, str):
        try:
            parsed = dt.datetime.fromisoformat(value.replace("Z", "+00:00"))
            return parsed.astimezone(dt.UTC)
        except ValueError:
            pass
    return dt.datetime.now(dt.UTC)
