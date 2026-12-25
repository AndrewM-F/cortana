from __future__ import annotations

import base64
import datetime as dt
import hashlib
import json
import os
import re
import sqlite3
import time
import unicodedata
from collections.abc import Iterable
from pathlib import Path
from typing import Any, Self
from urllib.parse import quote

import httpx

from . import _cache_dir, _token_path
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
_BLOB_CACHE_NAME = "github-blobs.sqlite3"
_BLOB_CACHE_COMMIT_EVERY = 256
_SYMLINK_MODE = "120000"
_BLOB_SHA = re.compile(r"[0-9a-f]{40}")
# Failures where the request may never have reached GitHub, or the reply was
# lost; a GET is safe to repeat. Configuration errors (bad URL, proxy) are not.
_TRANSIENT_TRANSPORT_ERRORS = (
    httpx.TimeoutException,
    httpx.NetworkError,
    httpx.RemoteProtocolError,
)


class _EmptyRepository(RuntimeError):
    """GitHub reports a default branch before the first push creates it."""


def fetch(
    repositories: list[str],
    project: str,
    token_env: str = "GITHUB_TOKEN",
    token_path: Path | None = None,
    max_documents: int | None = None,
    client: httpx.Client | None = None,
    cache_dir: Path | None = None,
) -> Iterable[Document]:
    """Fetch bounded, text-only snapshots from explicitly selected repositories.

    Repository selection is intentionally an allowlist. The connector never
    searches a user's account or follows links supplied by repository content.
    A complete snapshot fails closed when GitHub reports a truncated tree.

    With ``cache_dir``, blob bodies are cached by their Git object id. A blob
    id names its exact content, so an unchanged file is never downloaded
    again; every cached body is re-verified against that id before use.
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
    blobs = _BlobCache.open(cache_dir) if cache_dir is not None else None
    complete = False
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
            try:
                tree = _get_json(
                    session,
                    f"/repos/{repository}/git/trees/{quote(branch, safe='')}?recursive=1",
                    token,
                )
            except _EmptyRepository:
                # Nothing has been pushed yet, so there is nothing to index.
                continue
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
                if entry.get("mode") == _SYMLINK_MODE:
                    # Its content is the path of the target, not a document.
                    continue
                blob_sha = entry.get("sha")
                size = _positive_int(entry.get("size"))
                if (
                    not isinstance(blob_sha, str)
                    or _BLOB_SHA.fullmatch(blob_sha) is None
                    or size is None
                ):
                    raise RuntimeError(
                        f"GitHub repository tree has invalid blob metadata: {repository}:{path}"
                    )
                if size > MAX_BLOB_BYTES:
                    continue
                raw = blobs.get(blob_sha, size) if blobs is not None else None
                if raw is None:
                    payload = _get_json(
                        session,
                        f"/repos/{repository}/git/blobs/{quote(blob_sha, safe='')}",
                        token,
                    )
                    raw = _blob_bytes(payload, repository, path, size, blob_sha)
                    if blobs is not None:
                        blobs.put(blob_sha, raw)
                elif blobs is not None:
                    blobs.touch(blob_sha)
                content = _blob_text(raw)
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
        complete = max_documents is None
    finally:
        if owns_client:
            session.close()
        if blobs is not None:
            # Only a complete snapshot proves which blobs are still referenced;
            # a bounded or failed run keeps every cached body.
            blobs.close(prune=complete)


class _BlobCache:
    """Content-addressed blob bodies, keyed and verified by Git object id."""

    def __init__(self, connection: sqlite3.Connection) -> None:
        self._db = connection
        self._pending = 0

    @classmethod
    def open(
        cls, cache_dir: Path, *, provider: str = "GitHub", filename: str = _BLOB_CACHE_NAME
    ) -> Self:
        _cache_dir.prepare_private_cache_directory(cache_dir, provider)
        path = cache_dir / filename
        if path.is_symlink():
            raise RuntimeError(f"{provider} cache path must not be a symlink: {path}")
        flags = os.O_CREAT | os.O_RDWR | getattr(os, "O_CLOEXEC", 0)
        flags |= getattr(os, "O_NOFOLLOW", 0)
        os.close(os.open(path, flags, 0o600))
        _cache_dir.restrict_private_path(path)
        connection = sqlite3.connect(path, timeout=30)
        try:
            connection.execute("PRAGMA synchronous=NORMAL")
            connection.execute(
                "CREATE TABLE IF NOT EXISTS blobs(sha TEXT PRIMARY KEY,raw BLOB NOT NULL)"
            )
            connection.execute("CREATE TEMP TABLE IF NOT EXISTS used(sha TEXT PRIMARY KEY)")
            return cls(connection)
        except sqlite3.DatabaseError as error:
            connection.close()
            raise RuntimeError(f"{provider} blob cache is unreadable; remove {path}") from error

    def get(self, sha: str, size: int | None = None) -> bytes | None:
        row = self._db.execute("SELECT raw FROM blobs WHERE sha=?", (sha,)).fetchone()
        if row is None:
            return None
        raw = bytes(row[0])
        if (size is not None and len(raw) != size) or _git_blob_sha(raw) != sha:
            # A damaged row is dropped and the blob is downloaded again.
            self._db.execute("DELETE FROM blobs WHERE sha=?", (sha,))
            return None
        return raw

    def touch(self, sha: str) -> None:
        self._db.execute("INSERT OR IGNORE INTO used(sha) VALUES(?)", (sha,))

    def put(self, sha: str, raw: bytes) -> None:
        self._db.execute("INSERT OR REPLACE INTO blobs(sha,raw) VALUES(?,?)", (sha, raw))
        self.touch(sha)
        self._pending += 1
        if self._pending >= _BLOB_CACHE_COMMIT_EVERY:
            self._db.commit()
            self._pending = 0

    def close(self, *, prune: bool) -> None:
        try:
            if prune:
                self._db.execute("DELETE FROM blobs WHERE sha NOT IN (SELECT sha FROM used)")
            self._db.commit()
        finally:
            self._db.close()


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


def _access_token(token_path: Path | None, token_env: str, provider: str = "GitHub") -> str:
    if token_path is not None:
        path = _token_path.validate_token_file_path(token_path, provider, MAX_TOKEN_FILE_BYTES)
        try:
            payload = json.loads(path.read_text(encoding="utf-8"))
        except (OSError, UnicodeError, json.JSONDecodeError) as error:
            raise RuntimeError(f"{provider} token file is not valid JSON: {path}") from error
        if not isinstance(payload, dict):
            raise RuntimeError(f"{provider} token file must contain a JSON object: {path}")
        token_value = payload.get("access_token") or payload.get("token")
        if not isinstance(token_value, str) or not token_value:
            raise RuntimeError(f"{provider} token file has no access token: {path}")
        token = token_value
        if len(token) > 16 * 1024 or any(
            _invalid_token_character(character) for character in token
        ):
            raise RuntimeError(f"{provider} token file contains an invalid access token: {path}")
        return token
    token = os.environ.get(token_env, "")
    if len(token) > 16 * 1024 or any(_invalid_token_character(character) for character in token):
        raise RuntimeError(f"{provider} token environment value is invalid")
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
        try:
            response = client.get(path, headers=headers)
        except _TRANSIENT_TRANSPORT_ERRORS:
            if attempt >= MAX_REQUEST_ATTEMPTS - 1:
                raise
            time.sleep(min(MAX_RETRY_WAIT_SECONDS, 0.5 * float(2**attempt)))
            continue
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
            if response.status_code == 409 and b"Git Repository is empty" in response.content:
                raise _EmptyRepository("GitHub repository is empty") from error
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
        # Without Retry-After, an exhausted limit resets at this epoch second;
        # retrying sooner only spends attempts on the same refusal.
        reset = retry_after_seconds(response.headers.get("x-ratelimit-reset"))
        if reset is not None:
            delay = reset - time.time()
    if delay is not None:
        return max(0.1, delay) if delay <= MAX_RETRY_WAIT_SECONDS else None
    return min(MAX_RETRY_WAIT_SECONDS, 0.5 * float(2**attempt))


def _decode_blob(
    payload: Any, repository: str, path: str, expected_size: int, expected_sha: str
) -> str | None:
    return _blob_text(_blob_bytes(payload, repository, path, expected_size, expected_sha))


def _git_blob_sha(raw: bytes) -> str:
    # nosemgrep: python.lang.security.insecure-hash-algorithms.insecure-hash-algorithm-sha1 -- Git's blob id is SHA-1 by format; checks integrity, not a security boundary
    digest = hashlib.sha1(f"blob {len(raw)}\0".encode("ascii"), usedforsecurity=False)
    digest.update(raw)
    return digest.hexdigest()


def _blob_bytes(
    payload: Any, repository: str, path: str, expected_size: int, expected_sha: str
) -> bytes:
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
    if _git_blob_sha(raw) != expected_sha:
        raise RuntimeError(f"GitHub blob identity does not match tree: {repository}:{path}")
    return raw


def _blob_text(raw: bytes) -> str | None:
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
    if name in _TEXT_NAMES:
        return True
    # Every suffix is a single extension, so this is one set lookup instead of
    # an endswith() per suffix (the scan runs for every tree entry).
    dot = name.rfind(".")
    return dot >= 0 and name[dot:].lower() in _TEXT_SUFFIXES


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
