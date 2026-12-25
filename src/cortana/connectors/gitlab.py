"""Bounded GitLab.com snapshots of explicitly selected project branches."""

from __future__ import annotations

import hashlib
import itertools
import json
import re
import sqlite3
import time
from collections.abc import Iterator
from datetime import UTC, date, datetime
from pathlib import Path
from typing import Any, TypedDict
from urllib.parse import quote

import httpx

from .github import (
    _BLOB_SHA,
    _TRANSIENT_STATUSES,
    _TRANSIENT_TRANSPORT_ERRORS,
    MAX_BLOB_BYTES,
    MAX_REPOSITORIES,
    MAX_REQUEST_ATTEMPTS,
    MAX_RETRY_WAIT_SECONDS,
    MAX_TREE_ENTRIES,
    _access_token,
    _blob_text,
    _BlobCache,
    _git_blob_sha,
    _is_indexable_path,
    _parse_timestamp,
)
from .http import retry_after_seconds
from .model import Document

_ORIGIN = "https://gitlab.com"
_PROJECT_PART = re.compile(r"[A-Za-z0-9_.-]+")
_MAX_BRANCHES = 8
_PAGE_SIZE = 100
_JSON_LIMIT = 2 * 1024 * 1024
_MAX_CACHE_TREE_BYTES = 32 * 1024 * 1024
_MAX_MEMBER_PAGES = 100


class ProjectMember(TypedDict):
    user_id: int
    expires_at: str | None


class ProjectMembership(TypedDict):
    issuer: str
    project_id: int
    visibility: str
    members: list[ProjectMember]


def project_membership(
    repository: str,
    project_id: int,
    *,
    token_env: str = "GITLAB_TOKEN",
    token_path: Path | None = None,
    client: httpx.Client | None = None,
) -> ProjectMembership:
    selected = _selectors([repository])
    path = next(iter(selected))
    if type(project_id) is not int or project_id <= 0:
        raise RuntimeError("GitLab permission refresh requires a positive numeric project identity")
    token = _access_token(token_path, token_env, "GitLab")
    if not token or not token.isascii():
        raise RuntimeError("GitLab permission refresh requires a valid read_api token")
    if client is not None:
        return _project_membership(client, token, path, project_id)
    with httpx.Client(timeout=30, follow_redirects=False, trust_env=False) as transport:
        return _project_membership(transport, token, path, project_id)


def _project_membership(
    client: httpx.Client, token: str, path: str, project_id: int
) -> ProjectMembership:
    identity, _ = _get_json(client, token, "/user")
    reader_id = identity.get("id") if isinstance(identity, dict) else None
    if type(reader_id) is not int or reader_id <= 0:
        raise RuntimeError("GitLab permission reader identity is invalid")
    project, _ = _get_json(client, token, f"/projects/{quote(path, safe='')}")
    if (
        not isinstance(project, dict)
        or type(project.get("id")) is not int
        or project["id"] != project_id
    ):
        raise RuntimeError(
            "GitLab project identity does not match the registered permission source"
        )
    visibility = project.get("visibility")
    if visibility not in ("private", "internal", "public"):
        raise RuntimeError("GitLab project visibility is invalid")

    users: set[int] = set()
    members: list[ProjectMember] = []
    authorized_reader = False
    today = datetime.now(UTC).date()
    for page in range(1, _MAX_MEMBER_PAGES + 1):
        rows, following = _get_json(
            client,
            token,
            f"/projects/{project_id}/members/all",
            {"page": page, "per_page": _PAGE_SIZE},
        )
        if not isinstance(rows, list) or len(rows) > _PAGE_SIZE or (not rows and following):
            raise RuntimeError("GitLab membership page is invalid")
        for row in rows:
            if not isinstance(row, dict):
                raise RuntimeError("GitLab member is invalid")
            user_id, level, state = row.get("id"), row.get("access_level"), row.get("state")
            if (
                type(user_id) is not int
                or user_id <= 0
                or user_id in users
                or type(level) is not int
                or not isinstance(state, str)
                or "expires_at" not in row
            ):
                raise RuntimeError("GitLab member identity, access level or expiry is invalid")
            users.add(user_id)
            expires_at = row["expires_at"]
            try:
                expiry = None if expires_at is None else date.fromisoformat(expires_at)
            except (TypeError, ValueError):
                raise RuntimeError("GitLab member expiry is invalid") from None
            if (
                state != "active"
                or row.get("membership_state", "active") != "active"
                or (expiry is not None and expiry <= today)
            ):
                continue
            if level in {20, 30, 40, 50}:
                members.append(
                    {"user_id": user_id, "expires_at": expiry.isoformat() if expiry else None}
                )
                authorized_reader |= user_id == reader_id and level in {40, 50}
        if following is not None and following != str(page + 1):
            raise RuntimeError("GitLab membership pagination did not advance")
        if following is None and len(rows) < _PAGE_SIZE:
            if not authorized_reader:
                raise RuntimeError("GitLab permission reader must be an active project maintainer")
            return {
                "issuer": _ORIGIN,
                "project_id": project_id,
                "visibility": visibility,
                "members": sorted(members, key=lambda entry: entry["user_id"]),
            }
    raise RuntimeError("GitLab project membership exceeds the page limit")


def fetch(
    repositories: list[str],
    project: str,
    token_env: str = "GITLAB_TOKEN",
    token_path: Path | None = None,
    max_documents: int | None = None,
    client: httpx.Client | None = None,
    cache_dir: Path | None = None,
) -> Iterator[Document]:
    """Emit a full logical snapshot, while retrieving only new immutable blobs.

    Each allowlisted repository always includes its default branch. A selector
    `namespace/project@branch` adds an explicit branch. The ingest reconciler
    handles deletions after a complete result, including when a selector is removed.
    """
    selectors = _selectors(repositories)
    if max_documents is not None and max_documents <= 0:
        raise ValueError("max_documents must be greater than zero")
    token = _access_token(token_path, token_env, "GitLab")
    if not token or not token.isascii():
        raise RuntimeError("GitLab source requires a valid read_api token")
    own_client = client is None
    client = client or httpx.Client(timeout=30, follow_redirects=False, trust_env=False)
    cache = (
        _SnapshotCache.open(cache_dir, provider="GitLab", filename="gitlab-snapshots.sqlite3")
        if cache_dir is not None
        else None
    )
    complete = False
    try:
        documents = _documents(client, token, selectors, project, cache)
        yield from (
            documents if max_documents is None else itertools.islice(documents, max_documents)
        )
        complete = max_documents is None
    finally:
        if own_client:
            client.close()
        if cache is not None:
            cache.close(prune=complete)


def _selectors(repositories: list[str]) -> dict[str, list[str]]:
    selected: dict[str, list[str]] = {}
    for value in repositories:
        repository, separator, branch = value.strip().partition("@")
        parts = repository.split("/")
        if (
            len(repository) > 1024
            or len(parts) < 2
            or any(part in {".", ".."} or not _PROJECT_PART.fullmatch(part) for part in parts)
        ):
            raise RuntimeError("GitLab projects must use namespace/project form")
        branches = selected.setdefault(repository, [])
        if separator:
            if not _valid_branch(branch):
                raise RuntimeError("GitLab project selector has an invalid branch")
            if branch not in branches:
                branches.append(branch)
        if len(branches) >= _MAX_BRANCHES:
            raise RuntimeError("GitLab project selects too many extra branches")
    if not 1 <= len(selected) <= MAX_REPOSITORIES:
        raise RuntimeError(f"GitLab source requires 1 to {MAX_REPOSITORIES} projects")
    return selected


def _valid_branch(value: object) -> bool:
    return (
        isinstance(value, str)
        and 0 < len(value) <= 250
        and ".." not in value
        and "@{" not in value
        and not re.search(r"[\x00-\x20\x7f~^:?*\[\\]", value)
        and all(
            part and not part.startswith(".") and not part.endswith(".lock")
            for part in value.split("/")
        )
    )


def _documents(
    client: httpx.Client,
    token: str,
    selectors: dict[str, list[str]],
    project: str,
    cache: _SnapshotCache | None,
) -> Iterator[Document]:
    for repository, extra_branches in selectors.items():
        metadata, _ = _get_json(client, token, f"/projects/{quote(repository, safe='')}")
        if not isinstance(metadata, dict):
            raise RuntimeError("GitLab project metadata is invalid")
        project_id, default = metadata.get("id"), metadata.get("default_branch")
        if type(project_id) is not int or project_id <= 0:
            raise RuntimeError("GitLab project identity is invalid")
        if metadata.get("empty_repo") is True:
            # The default branch of an empty project is a name without a ref.
            continue
        if not isinstance(default, str) or not _valid_branch(default):
            raise RuntimeError("GitLab project has no valid default branch")
        remote = f"{_ORIGIN}/{quote(repository, safe='/')}"
        repository_id = hashlib.sha256(remote.encode()).hexdigest()
        prefix = f"/projects/{project_id}/repository"
        for branch in dict.fromkeys([default, *extra_branches]):
            ref, _ = _get_json(client, token, f"{prefix}/branches/{quote(branch, safe='')}")
            if not isinstance(ref, dict) or ref.get("name") != branch:
                raise RuntimeError("GitLab branch metadata is invalid")
            commit = ref.get("commit")
            if not isinstance(commit, dict):
                raise RuntimeError("GitLab branch has no valid commit")
            revision = commit.get("id")
            if not isinstance(revision, str) or not _BLOB_SHA.fullmatch(revision):
                raise RuntimeError("GitLab branch commit identity is invalid")
            updated_at = _parse_timestamp(commit.get("committed_date"))
            for path, sha in _tree(client, token, prefix, branch, revision, cache):
                raw = cache.get(sha) if cache is not None else None
                if raw is None:
                    raw, _ = _get(client, token, f"{prefix}/blobs/{sha}/raw", limit=MAX_BLOB_BYTES)
                    if raw is None:
                        continue
                    if _git_blob_sha(raw) != sha:
                        raise RuntimeError("GitLab blob does not match its immutable identity")
                    if cache is not None:
                        cache.put(sha, raw)
                elif cache is not None:
                    cache.touch(sha)
                content = _blob_text(raw)
                if not content or content.isspace():
                    continue
                yield Document(
                    source="gitlab",
                    source_id=f"{project_id}:{branch}:{path}",
                    title=f"{repository}: {path}",
                    content=content,
                    uri=f"{remote}/-/blob/{revision}/{quote(path, safe='/')}",
                    updated_at=updated_at,
                    project=project,
                    metadata={
                        "path": path,
                        "blob_sha": sha,
                        "code": {
                            "repository": repository,
                            "repository_id": repository_id,
                            "canonical_remote": remote,
                            "branch": branch,
                            "default_branch": default,
                            "commit_sha": revision,
                            "revision": f"{revision}:{branch}:committed",
                        },
                    },
                )


def _tree(
    client: httpx.Client,
    token: str,
    prefix: str,
    branch: str,
    revision: str,
    cache: _SnapshotCache | None,
) -> Iterator[tuple[str, str]]:
    if cache is not None and (stored := cache.snapshot(prefix, branch, revision)) is not None:
        yield from stored
        return
    found: list[tuple[str, str]] = []
    seen: set[str] = set()
    path_bytes = 0
    pagination: set[str] = set()
    params: dict[str, str | int] = {
        "ref": revision,
        "recursive": "true",
        "pagination": "keyset",
        "per_page": _PAGE_SIZE,
    }
    while True:
        entries, next_page = _get_json(client, token, f"{prefix}/tree", params)
        if not isinstance(entries, list) or len(entries) > _PAGE_SIZE:
            raise RuntimeError("GitLab repository tree page is invalid")
        for entry in entries:
            if not isinstance(entry, dict) or entry.get("type") not in {"tree", "blob", "commit"}:
                raise RuntimeError("GitLab repository tree entry is invalid")
            path = entry.get("path")
            if not isinstance(path, str) or not path or path in seen:
                raise RuntimeError("GitLab repository tree path is invalid or repeated")
            path_bytes += len(path.encode())
            seen.add(path)
            if len(seen) > MAX_TREE_ENTRIES or path_bytes > _MAX_CACHE_TREE_BYTES:
                raise RuntimeError("GitLab repository tree exceeds its entry limit")
            if entry["type"] != "blob":
                continue
            mode = entry.get("mode")
            if mode == "120000":
                continue
            if mode not in {"100644", "100755"}:
                raise RuntimeError("GitLab repository tree blob mode is invalid")
            if not _is_indexable_path(path):
                continue
            sha = entry.get("id")
            if not isinstance(sha, str) or not _BLOB_SHA.fullmatch(sha):
                raise RuntimeError("GitLab repository tree blob identity is invalid")
            found.append((path, sha))
            yield path, sha
        if next_page is None:
            break
        if (
            not entries
            or next_page in pagination
            or len(pagination) >= MAX_TREE_ENTRIES // _PAGE_SIZE
        ):
            raise RuntimeError("GitLab repository tree pagination did not advance")
        pagination.add(next_page)
        params["page_token"] = next_page
    if cache is not None:
        cache.save_snapshot(prefix, branch, revision, found)


class _SnapshotCache(_BlobCache):
    def __init__(self, connection: sqlite3.Connection) -> None:
        super().__init__(connection)
        self._db.execute(
            "CREATE TABLE IF NOT EXISTS trees("
            "project TEXT, branch TEXT, head TEXT, entries TEXT, PRIMARY KEY(project,branch))"
        )
        self._db.execute(
            "CREATE TEMP TABLE IF NOT EXISTS used_trees("
            "project TEXT, branch TEXT, PRIMARY KEY(project,branch))"
        )

    def snapshot(self, prefix: str, branch: str, revision: str) -> list[tuple[str, str]] | None:
        row = self._db.execute(
            "SELECT entries FROM trees WHERE project=? AND branch=? AND head=? "
            "AND length(CAST(entries AS BLOB)) <= ?",
            (prefix, branch, revision, _MAX_CACHE_TREE_BYTES),
        ).fetchone()
        if row is None:
            return None
        try:
            items = json.loads(row[0])
        except (TypeError, ValueError):
            return None
        if not isinstance(items, list) or len(items) > MAX_TREE_ENTRIES:
            return None
        decoded: list[tuple[str, str]] = []
        seen: set[str] = set()
        for item in items:
            if not isinstance(item, list) or len(item) != 2:
                return None
            path, sha = item
            if (
                not isinstance(path, str)
                or not _is_indexable_path(path)
                or path in seen
                or not isinstance(sha, str)
                or not _BLOB_SHA.fullmatch(sha)
            ):
                return None
            decoded.append((path, sha))
            seen.add(path)
        self._touch_tree(prefix, branch)
        return decoded

    def _touch_tree(self, prefix: str, branch: str) -> None:
        self._db.execute("INSERT OR IGNORE INTO used_trees VALUES(?,?)", (prefix, branch))

    def save_snapshot(
        self, prefix: str, branch: str, revision: str, entries: list[tuple[str, str]]
    ) -> None:
        self._db.execute(
            "INSERT OR REPLACE INTO trees VALUES(?,?,?,?)",
            (
                prefix,
                branch,
                revision,
                json.dumps(entries, ensure_ascii=False, separators=(",", ":")),
            ),
        )
        self._touch_tree(prefix, branch)

    def close(self, *, prune: bool) -> None:
        try:
            if prune:
                self._db.execute(
                    "DELETE FROM trees WHERE (project,branch) NOT IN "
                    "(SELECT project,branch FROM used_trees)"
                )
        finally:
            super().close(prune=prune)


def _get_json(
    client: httpx.Client, token: str, path: str, params: dict[str, str | int] | None = None
) -> tuple[Any, str | None]:
    body, next_page = _get(client, token, path, params, limit=_JSON_LIMIT)
    if body is None:
        raise RuntimeError("GitLab JSON response exceeds its byte limit")
    try:
        return json.loads(body), next_page
    except (ValueError, UnicodeError):
        raise RuntimeError("GitLab API returned invalid JSON") from None


def _get(
    client: httpx.Client,
    token: str,
    path: str,
    params: dict[str, str | int] | None = None,
    *,
    limit: int,
) -> tuple[bytes | None, str | None]:
    headers = {"Private-Token": token, "Accept-Encoding": "identity"}
    for attempt in range(MAX_REQUEST_ATTEMPTS):
        delay = 0.5 * (2**attempt)
        try:
            with client.stream(
                "GET",
                f"{_ORIGIN}/api/v4{path}",
                headers=headers,
                params=params,
                follow_redirects=False,
            ) as response:
                if response.status_code in _TRANSIENT_STATUSES or response.status_code == 429:
                    hinted = retry_after_seconds(response.headers.get("retry-after"))
                    delay = max(delay, hinted) if hinted is not None else delay
                    if attempt + 1 == MAX_REQUEST_ATTEMPTS or delay > MAX_RETRY_WAIT_SECONDS:
                        raise RuntimeError(f"GitLab API request failed ({response.status_code})")
                elif not response.is_success:
                    raise RuntimeError(f"GitLab API request failed ({response.status_code})")
                else:
                    if response.headers.get("content-encoding", "identity") != "identity":
                        raise RuntimeError("GitLab API returned an unexpected content encoding")
                    body = bytearray()
                    for chunk in response.iter_bytes(chunk_size=64 * 1024):
                        if len(body) + len(chunk) > limit:
                            return None, None
                        body.extend(chunk)
                    link = response.links.get("next")
                    next_page = None
                    if link is not None:
                        # Only reuse the pagination cursor. Provider links never select our host or path.
                        field = (
                            "page_token"
                            if params and params.get("pagination") == "keyset"
                            else "page"
                        )
                        next_page = httpx.URL(link["url"]).params.get(field)
                        if not next_page or len(next_page) > 4096:
                            raise RuntimeError("GitLab API pagination cursor is invalid")
                    return bytes(body), next_page
        except _TRANSIENT_TRANSPORT_ERRORS:
            if attempt + 1 == MAX_REQUEST_ATTEMPTS:
                raise RuntimeError("GitLab API transport failed") from None
        time.sleep(delay)
    raise RuntimeError("GitLab API retry budget exhausted")
