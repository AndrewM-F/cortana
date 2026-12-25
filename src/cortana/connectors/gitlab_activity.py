"""GitLab issues, merge requests, and notes in the connector JSONL contract."""

from __future__ import annotations

import datetime as dt
import itertools
import sqlite3
from collections.abc import Iterator
from pathlib import Path
from typing import Any
from urllib.parse import quote

import httpx

from ._cache_dir import open_private_database
from .github import _access_token
from .gitlab import _ORIGIN, _get_json, _selectors
from .model import Document

_ACTIVITY_LIMIT = 10_000
_NOTES_LIMIT = 500
_DIFF_LIMIT = 200
_PAGE_SIZE = 25
# Reading every item's notes takes minutes, and people keep working meanwhile.
# In this order an edit moves nothing and new items join at the end, so pages
# neither repeat an item nor skip one.
_STABLE_ORDER = {"order_by": "created_at", "sort": "asc"}


def fetch(
    repositories: list[str],
    project: str,
    token_env: str = "GITLAB_TOKEN",
    token_path: Path | None = None,
    max_documents: int | None = None,
    client: httpx.Client | None = None,
    cache_dir: Path | None = None,
) -> Iterator[Document]:
    # Re-read currently visible issues, merge requests and notes on each
    # snapshot. An edited/deleted note or changed access must not resurrect a
    # stored response. Only numeric MR diff statistics are cached.
    selectors = _selectors(repositories)
    if any(selectors.values()):
        raise RuntimeError("GitLab activity selectors do not accept a branch")
    if max_documents is not None and max_documents <= 0:
        raise ValueError("max_documents must be greater than zero")
    token = _access_token(token_path, token_env, "GitLab")
    if not token or not token.isascii():
        raise RuntimeError("GitLab source requires a valid read_api token")
    own_client = client is None
    client = client or httpx.Client(timeout=30, follow_redirects=False, trust_env=False)
    cache = None
    try:
        if cache_dir is not None:
            cache = open_private_database(cache_dir / "gitlab-activity.sqlite3", "GitLab")
            cache.execute(
                "CREATE TABLE IF NOT EXISTS diff_stats("
                "project INTEGER NOT NULL, iid INTEGER NOT NULL, updated TEXT NOT NULL,"
                "files INTEGER NOT NULL, additions INTEGER NOT NULL, deletions INTEGER NOT NULL,"
                "complete INTEGER NOT NULL, PRIMARY KEY(project,iid))"
            )
        documents = _documents(client, token, selectors, project, cache)
        yield from (
            documents if max_documents is None else itertools.islice(documents, max_documents)
        )
    finally:
        if own_client:
            client.close()
        if cache is not None:
            cache.close()


def _documents(
    client: httpx.Client,
    token: str,
    selectors: dict[str, list[str]],
    project: str,
    cache: sqlite3.Connection | None,
) -> Iterator[Document]:
    for repository in selectors:
        metadata, _ = _get_json(client, token, f"/projects/{quote(repository, safe='')}")
        if not isinstance(metadata, dict):
            raise RuntimeError("GitLab project metadata is invalid")
        project_id = _identifier(metadata.get("id"))
        remote = f"{_ORIGIN}/{quote(repository, safe='/')}"
        for kind, endpoint in (("issue", "issues"), ("merge_request", "merge_requests")):
            path = f"/projects/{project_id}/{endpoint}"
            entries = _pages(client, token, path, state="all", scope="all", **_STABLE_ORDER)
            seen: set[int] = set()
            for entry in entries:
                iid = _identifier(entry.get("iid"))
                if iid in seen or len(seen) >= _ACTIVITY_LIMIT:
                    raise RuntimeError("GitLab activity inventory repeated or exceeded its limit")
                seen.add(iid)
                entry_path = f"{path}/{iid}"
                uri = f"{remote}/-/{endpoint}/{iid}"
                identity = f"{project_id}:{kind}:{iid}"
                updated = _timestamp(entry.get("updated_at"))
                title = _text(entry.get("title"))
                state = _text(entry.get("state"))
                if not title.strip() or not state:
                    raise RuntimeError("GitLab activity title or state is missing")
                labels = entry.get("labels")
                fields: dict[str, Any] = {
                    "repository": repository,
                    "kind": kind,
                    "iid": iid,
                    "state": state,
                    "labels": [label for label in labels if isinstance(label, str)]
                    if isinstance(labels, list)
                    else [],
                    "milestone": _milestone(entry.get("milestone")),
                }
                if kind == "merge_request":
                    fields["diff_stats"] = _diff_stats(
                        client, token, entry_path, project_id, iid, updated, cache
                    )
                body = _text(entry.get("description"))
                yield Document(
                    source="gitlab-activity",
                    source_id=identity,
                    title=title,
                    content=f"{title}\n\n{body}" if body.strip() else title,
                    uri=uri,
                    updated_at=updated,
                    project=project,
                    metadata=fields,
                )
                notes = _pages(client, token, f"{entry_path}/notes", **_STABLE_ORDER)
                seen_notes: set[int] = set()
                for note in notes:
                    note_id = _identifier(note.get("id"))
                    if note_id in seen_notes or len(seen_notes) >= _NOTES_LIMIT:
                        raise RuntimeError("GitLab notes repeated or exceeded their limit")
                    seen_notes.add(note_id)
                    body = _text(note.get("body"))
                    if note.get("system") is True or not body.strip():
                        continue
                    yield Document(
                        source="gitlab-activity",
                        source_id=f"{identity}:note:{note_id}",
                        title=f"{title} (comment)",
                        content=body,
                        uri=f"{uri}#note_{note_id}",
                        updated_at=_timestamp(note.get("updated_at") or note.get("created_at")),
                        project=project,
                        metadata={**fields, "kind": "note", "parent": identity},
                    )


def _pages(client: httpx.Client, token: str, path: str, **filters: str) -> Iterator[dict[str, Any]]:
    for page in range(1, _ACTIVITY_LIMIT // _PAGE_SIZE + 2):
        payload, next_page = _get_json(
            client, token, path, {**filters, "per_page": _PAGE_SIZE, "page": page}
        )
        if not isinstance(payload, list) or len(payload) > _PAGE_SIZE:
            raise RuntimeError("GitLab activity response page is invalid")
        for item in payload:
            if not isinstance(item, dict):
                raise RuntimeError("GitLab activity record is invalid")
            yield item
        if next_page is None and len(payload) < _PAGE_SIZE:
            return
        if next_page is not None and (not payload or next_page != str(page + 1)):
            raise RuntimeError("GitLab activity pagination did not advance")
    raise RuntimeError("GitLab activity page budget exceeded")


def _diff_stats(
    client: httpx.Client,
    token: str,
    path: str,
    project_id: int,
    iid: int,
    updated: dt.datetime,
    cache: sqlite3.Connection | None,
) -> dict[str, int | bool]:
    fields = ("files", "additions", "deletions", "complete")
    timestamp = updated.isoformat()
    if cache is not None:
        row = cache.execute(
            "SELECT files,additions,deletions,complete FROM diff_stats "
            "WHERE project=? AND iid=? AND updated=?",
            (project_id, iid, timestamp),
        ).fetchone()
        if row is not None:
            return dict(zip(fields, (*row[:3], bool(row[3])), strict=True))

    files = additions = deletions = 0
    complete = True
    for diff in itertools.islice(_pages(client, token, f"{path}/diffs"), _DIFF_LIMIT + 1):
        if files >= _DIFF_LIMIT:
            complete = False
            break
        files += 1
        if diff.get("collapsed") is True or diff.get("too_large") is True:
            complete = False
            continue
        patch = diff.get("diff")
        if not isinstance(patch, str):
            complete = False
            continue
        hunk = False
        for line in patch.splitlines():
            if line.startswith("@@ "):
                hunk = True
            elif hunk:
                additions += line.startswith("+")
                deletions += line.startswith("-")
    stats = (files, additions, deletions, complete)
    if cache is not None:
        cache.execute(
            "INSERT INTO diff_stats VALUES(?,?,?,?,?,?,?) ON CONFLICT(project,iid) "
            "DO UPDATE SET updated=excluded.updated,files=excluded.files,"
            "additions=excluded.additions,deletions=excluded.deletions,complete=excluded.complete",
            (project_id, iid, timestamp, *stats),
        )
        cache.commit()
    return dict(zip(fields, stats, strict=True))


def _identifier(value: Any) -> int:
    if type(value) is not int or not 0 < value < 2**63:
        raise RuntimeError("GitLab activity identity is invalid")
    return value


def _timestamp(value: Any) -> dt.datetime:
    try:
        if isinstance(value, str):
            timestamp = dt.datetime.fromisoformat(value)
            if timestamp.tzinfo is not None:
                return timestamp.astimezone(dt.UTC)
    except (OverflowError, ValueError):
        pass
    raise RuntimeError("GitLab activity timestamp is invalid")


def _text(value: Any) -> str:
    return value if isinstance(value, str) else ""


def _milestone(value: Any) -> str | None:
    title = value.get("title") if isinstance(value, dict) else None
    return title if isinstance(title, str) else None
