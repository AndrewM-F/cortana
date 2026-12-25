from __future__ import annotations

import base64
import binascii
import codecs
import datetime as dt
import email.utils
import hashlib
import html
import json
import re
import sqlite3
import sys
import tempfile
import threading
import time
from collections import deque
from collections.abc import Iterable, Iterator
from concurrent.futures import ThreadPoolExecutor
from contextlib import ExitStack, contextmanager, suppress
from pathlib import Path
from typing import IO, Any, SupportsIndex
from urllib.parse import quote

import httpx

from . import _cache_dir, _token_path
from .http import json_payload, retry_after_seconds
from .model import Document

DRIVE_FIELDS = (
    "nextPageToken,incompleteSearch,"
    "files(id,name,mimeType,size,modifiedTime,webViewLink,owners(displayName),"
    "trashed,shortcutDetails(targetId,targetMimeType))"
)
DRIVE_DEFAULT_QUERY = "trashed = false"
# Sharing, as listed with each file when permission ACLs are on. Shared-drive
# files omit ``permissions`` from listings; those are read per file.
DRIVE_PERMISSION_FIELDS = "permissions(type,role,emailAddress,domain,deleted)"
DRIVE_PERMISSIONS_PAGE_FIELDS = "nextPageToken,permissions(type,role,emailAddress,domain,deleted)"
DRIVE_ACL_PREFIX = "google-drive:"
# Granted to nobody by default: a file whose sharing could not be read, or
# that lists no reader Cortana can map, stays hidden from every principal
# except the local owner instead of becoming public.
DRIVE_RESTRICTED_ACL = "google-drive:restricted"
DRIVE_MAX_PERMISSIONS = 1_000
DRIVE_READ_ROLES = frozenset(
    {"owner", "organizer", "fileOrganizer", "writer", "commenter", "reader"}
)
DRIVE_CHANGES_FIELDS = (
    "nextPageToken,newStartPageToken,"
    "changes(fileId,removed,file(id,name,mimeType,size,modifiedTime,webViewLink,"
    "owners(displayName),trashed,shortcutDetails(targetId,targetMimeType)))"
)
GOOGLE_EXPORTS = {
    "application/vnd.google-apps.document": ("text/plain", "txt"),
    "application/vnd.google-apps.presentation": ("text/plain", "txt"),
    "application/vnd.google-apps.spreadsheet": ("text/csv", "csv"),
}
GOOGLE_DRIVE_FOLDER_MIME_TYPE = "application/vnd.google-apps.folder"
GOOGLE_DRIVE_SHORTCUT_MIME_TYPE = "application/vnd.google-apps.shortcut"
TEXT_MIME_TYPES = {
    "application/json",
    "application/rtf",
    "application/xml",
    "text/csv",
    "text/html",
    "text/markdown",
    "text/plain",
}
DOCX_MIME_TYPE = "application/vnd.openxmlformats-officedocument.wordprocessingml.document"
DEFAULT_MAX_DRIVE_CONTENT_CHARS = 50_000
# Drive listing pages hold up to 1000 files; downloaded bodies are fetched,
# emitted, and cached in fixed batches of this size so a full page never keeps
# every body in memory at once (a 1000-file page would otherwise retain the
# whole page's downloaded content before yielding anything).
DRIVE_BATCH_SIZE = 32
# Keep a connector response bounded even when a provider returns a very large
# text export. The fetch layer applies the user-configured limit afterwards.
MAX_DRIVE_STREAM_CHARS = 256_000
# PDFs are spooled to disk before parsing; this cap prevents an untrusted
# provider response from filling the temporary volume.
MAX_DRIVE_PDF_BYTES = 64 * 1024 * 1024
# Parsing every page of a very large PDF is expensive in the pure-Python
# fallback. Keep the full-text path for ordinary documents, but use a fixed
# head/tail page budget for larger page trees so a low-text, high-page-count
# document cannot monopolize a source validation run.
MAX_DRIVE_FULL_PDF_PAGES = 32
MAX_DRIVE_SAMPLE_PAGES = 32
UNKNOWN_CONTENT_CHARS = -1
DRIVE_CACHE_VERSION = 1
PDF_SAMPLE_MARKER = "\n\n[Cortana omitted middle PDF pages]\n\n"
PDF_NO_TEXT_MARKER = (
    "[Cortana PDF contains no extractable text; open the original Drive item for visual content.]"
)
DOCX_NO_TEXT_MARKER = (
    "[Cortana Word document contains no extractable text; open the original Drive item.]"
)
DRIVE_NO_TEXT_MARKER = (
    "[Cortana Drive item has no supported text content; open the original Drive item.]"
)
_DRIVE_UNAVAILABLE_MARKERS = (PDF_NO_TEXT_MARKER, DOCX_NO_TEXT_MARKER, DRIVE_NO_TEXT_MARKER)
MAX_DRIVE_ZIP_UNCOMPRESSED_BYTES = 128 * 1024 * 1024
# A normal-sized PDF can still contain more text than the bounded extraction
# payload. Once that bound is reached, stop asking pypdf to parse later pages;
# the retained prefix is explicitly marked as incomplete and is never treated
# as a complete source snapshot by the validation gate.
PDF_EARLY_STOP_MARKER = "\n\n[Cortana stopped PDF extraction at the bounded text limit]\n\n"
MAX_TOKEN_FILE_BYTES = _token_path.MAX_TOKEN_FILE_BYTES
GOOGLE_REQUEST_RETRIES = 3
# Exponential backoff base for transient failures without a Retry-After hint:
# 0.25 s, 0.5 s, 1 s. A server-directed wait is honoured up to the cap; a longer
# one is not slept through, so the caller sees the throttle immediately.
GOOGLE_RETRY_BASE_SECONDS = 0.25
GOOGLE_MAX_RETRY_AFTER_SECONDS = 30.0
# Refresh an access token this long before its recorded expiry so a request
# never starts with a token that lapses in flight.
GOOGLE_TOKEN_REFRESH_MARGIN = dt.timedelta(seconds=60)
GOOGLE_RETRY_STATUSES = {408, 429, 500, 502, 503, 504}
# Failures where the request may never have reached Google, or the reply was
# lost. Configuration errors (bad URL, proxy) are not retried.
_TRANSIENT_TRANSPORT_ERRORS = (
    httpx.TimeoutException,
    httpx.NetworkError,
    httpx.RemoteProtocolError,
)
GOOGLE_OAUTH_ERROR_CODES = {
    "invalid_client",
    "invalid_grant",
    "invalid_request",
    "unauthorized_client",
    "unsupported_grant_type",
}
GOOGLE_TRANSIENT_403_REASONS = {
    "rateLimitExceeded",
    "userRateLimitExceeded",
    "backendError",
}
# A file with one of these reasons cannot be downloaded however often it is
# tried: its owner turned downloads off, or its export is over Google's limit.
DRIVE_PERMANENT_403_REASONS = {
    "cannotDownloadAbusiveFile",
    "cannotDownloadFile",
    "cannotExportFile",
    "exportSizeLimitExceeded",
    "fileNotDownloadable",
    "fileNotExportable",
}
# messages.list omits these by default (includeSpamTrash=false), so the history
# delta treats a message carrying either label as deleted.
GMAIL_EXCLUDED_LABELS = frozenset({"TRASH", "SPAM"})
GMAIL_DETAIL_RETRIES = 4
GMAIL_DETAIL_RETRY_BACKOFF_SECONDS = (0.25, 0.75, 1.5, 3.0)
# A throttled detail fetch has to outlast a quota window rather than a blip:
# these requests run four at a time, the session's short retries happen
# inside that burst, and a 403 that is really a throttle must never be
# mistaken for a permanently unavailable message; that misread skip fails the
# whole source closed as a partial snapshot.
GMAIL_THROTTLE_BACKOFF_SECONDS = (1.0, 2.0, 4.0, 8.0)
# A whole-burst denial is the account-level quota window, not one message. Wait
# once between the concurrent pass and the sequential retry pass so a strict
# run recovers instead of refusing the snapshot on the first denied detail.
GMAIL_SECOND_PASS_PAUSE_SECONDS = 2.0
GMAIL_DETAIL_CONCURRENCY = 4
# Drive body fetches are independent after the metadata page is bounded. Keep
# this deliberately small so PDF/DOCX extraction cannot exhaust memory or
# provider quotas while avoiding a serialized full-corpus validation when one
# large document is slow to download or parse.
DRIVE_CONTENT_CONCURRENCY = 4
# A malformed or unusually expensive page parser must not hold a Drive source
# open until its entire connector deadline. The timeout is applied only to PDF
# text extraction; the downloaded bytes remain bounded separately.
DRIVE_PDF_EXTRACTION_SECONDS = 30.0
_HTML_RAW_TEXT_OPEN = re.compile(r"<(script|style)", re.IGNORECASE | re.ASCII)
_HTML_RAW_TEXT_CLOSE = {
    "script": re.compile(r"</script>", re.IGNORECASE | re.ASCII),
    "style": re.compile(r"</style>", re.IGNORECASE | re.ASCII),
}
_HTML_TAG = re.compile(r"<[^>]+>")
_BLANK_LINE_RUN = re.compile(r"\n{3,}")
_CHARSET = re.compile(r"charset\s*=\s*[\"']?([\w.:-]+)", re.IGNORECASE)
_GMAIL_BASE64URL = re.compile(r"[A-Za-z0-9_-]*={0,2}")


class _DriveContentUnreadable(RuntimeError):
    """This version of a file can never be read, so trying again cannot help."""


class _DrivePdfExtractionTimeout(RuntimeError):
    """A PDF parser exceeded the cooperative extraction budget."""


class _GmailHistoryExpired(Exception):
    """The provider no longer retains the cursor; rebuild the snapshot."""


class _DriveChangesExpired(Exception):
    """The provider no longer accepts the stored Drive changes cursor."""


class _DriveContent(str):
    """Bounded Drive content with the provider-size metadata kept separately."""

    original_chars: int | None
    truncated: bool

    def __new__(
        cls, value: str, original_chars: int | None, truncated: bool = False
    ) -> _DriveContent:
        result = str.__new__(cls, value)
        result.original_chars = original_chars
        result.truncated = truncated
        return result

    def __reduce_ex__(self, _protocol: SupportsIndex) -> tuple[Any, tuple[str, int | None, bool]]:
        # dataclasses.asdict deep-copies Document.content before emitting JSON.
        # A plain str subclass would call __new__ without the metadata args and
        # fail closed during a real connector run.
        return (_restore_drive_content, (str(self), self.original_chars, self.truncated))


def _restore_drive_content(
    value: str, original_chars: int | None, truncated: bool
) -> _DriveContent:
    return _DriveContent(value, original_chars, truncated)


class _BoundedTextAccumulator:
    """Retain a head/tail sample while counting the complete text stream."""

    def __init__(self, maximum: int) -> None:
        if maximum <= 0:
            raise ValueError("maximum must be greater than zero")
        self.maximum = maximum
        self.total_chars = 0
        self._full_parts: list[str] = []
        self._full_chars = 0
        self._overflowed = False
        self._head_limit = maximum // 2
        self._tail_limit = maximum - self._head_limit
        self._head = ""
        self._tail: deque[str] = deque()
        self._tail_chars = 0

    def append(self, value: str) -> None:
        if not value:
            return
        self.total_chars += len(value)
        if not self._overflowed:
            if self._full_chars + len(value) <= self.maximum:
                self._full_parts.append(value)
                self._full_chars += len(value)
                return
            # One join builds the overflowing text; joining the retained
            # parts first and then adding ``value`` copied it twice.
            self._full_parts.append(value)
            combined = "".join(self._full_parts)
            self._head = combined[: self._head_limit]
            self._append_tail(combined[-self._tail_limit :])
            self._full_parts.clear()
            self._full_chars = 0
            self._overflowed = True
            return
        self._append_tail(value)

    def _append_tail(self, value: str) -> None:
        if not value:
            return
        if len(value) > self._tail_limit:
            value = value[-self._tail_limit :]
        self._tail.append(value)
        self._tail_chars += len(value)
        while self._tail_chars > self._tail_limit:
            excess = self._tail_chars - self._tail_limit
            first = self._tail[0]
            if len(first) <= excess:
                self._tail.popleft()
                self._tail_chars -= len(first)
            else:
                self._tail[0] = first[excess:]
                self._tail_chars -= excess

    @property
    def truncated(self) -> bool:
        return self._overflowed

    def text(self) -> str:
        """The retained text as a plain ``str``.

        Callers that post-process the text use this and build one
        ``_DriveContent`` at the end: every ``_DriveContent(...)`` and
        ``str(content)`` is a full copy of the body.
        """
        if not self._overflowed:
            return "".join(self._full_parts)
        return self._head + "".join(self._tail)

    def finish(self) -> _DriveContent:
        return _DriveContent(self.text(), self.total_chars, self._overflowed)


def validate_token_path(path: Path) -> Path:
    """Validate a Google token path before reading or replacing credentials."""
    return _token_path.validate_token_file_path(path, "Google", MAX_TOKEN_FILE_BYTES)


def _google_403_should_retry(response: httpx.Response) -> bool:
    """True when a 403 carries a reason Google documents as transient.

    Gmail reports per-user throttling as a 403 with a rate-limit reason, so
    callers that fetch one record at a time must distinguish that from a
    message the token genuinely cannot read.
    """
    return not GOOGLE_TRANSIENT_403_REASONS.isdisjoint(_google_error_reasons(response))


def _google_error_reasons(response: httpx.Response) -> set[str]:
    try:
        error = response.json()
    except (json.JSONDecodeError, ValueError):
        return set()
    error_payload = error.get("error") if isinstance(error, dict) else None
    errors = error_payload.get("errors") if isinstance(error_payload, dict) else None
    if not isinstance(errors, list):
        return set()
    return {
        entry["reason"]
        for entry in errors
        if isinstance(entry, dict) and isinstance(entry.get("reason"), str)
    }


class GoogleSession:
    """Small OAuth REST client compatible with Google token JSON files."""

    def __init__(self, token_path: Path, client: httpx.Client | None = None) -> None:
        self.token_path = validate_token_path(token_path)
        try:
            token_bytes = self.token_path.read_bytes()
            credentials = json.loads(token_bytes.decode("utf-8"))
        except (OSError, UnicodeError, json.JSONDecodeError) as error:
            raise RuntimeError(f"Google token file is not valid JSON: {self.token_path}") from error
        if not isinstance(credentials, dict):
            raise RuntimeError(f"Google token file must contain a JSON object: {self.token_path}")
        self.credentials = credentials
        # Keep the initial bytes immutable: cache identity must describe the
        # same credentials this session loaded, even if the file is replaced.
        self._credential_snapshot = token_bytes
        self.client = client or httpx.Client(timeout=60, follow_redirects=False)
        self._owns_client = client is None
        self._refresh_lock = threading.Lock()

    def __enter__(self) -> GoogleSession:
        return self

    def __exit__(self, *_args: object) -> None:
        if self._owns_client:
            self.client.close()

    def request(self, method: str, url: str, **kwargs: Any) -> httpx.Response:
        token = self._access_token()
        headers = dict(kwargs.pop("headers", {}))
        headers["Authorization"] = f"Bearer {token}"
        retryable = method.upper() in {"GET", "HEAD"}
        attempt = 0
        refreshed = False
        # One loop covers the token refresh too, so the request replayed with
        # the refreshed token keeps the same transient-failure retries (and a
        # throttled replay no longer fails the whole source). The refresh is
        # attempted once and does not consume a retry.
        while True:
            try:
                response = self.client.request(method, url, headers=headers, **kwargs)
            except _TRANSIENT_TRANSPORT_ERRORS:
                if not retryable or attempt >= GOOGLE_REQUEST_RETRIES:
                    raise
                time.sleep(_google_backoff_seconds(attempt))
                attempt += 1
                continue
            if (
                response.status_code == 401
                and not refreshed
                and self.credentials.get("refresh_token")
            ):
                headers["Authorization"] = f"Bearer {self._refresh_rejected_token(token)}"
                refreshed = True
                continue
            delay = _google_retry_delay_for(response, retryable, attempt)
            if delay is None:
                response.raise_for_status()
                return response
            time.sleep(delay)
            attempt += 1

    @contextmanager
    def stream(self, method: str, url: str, **kwargs: Any) -> Iterator[httpx.Response]:
        """Open an authenticated streaming response.

        Retries the same transient failures as ``request`` (timeouts and dropped
        connections while opening, 408/429/5xx and rate-limit 403s) before any byte is handed to
        the caller, and refreshes the token once on 401. Without this a single
        throttled Drive download failed the whole strict snapshot.
        """
        token = self._access_token()
        headers = dict(kwargs.pop("headers", {}))
        headers["Authorization"] = f"Bearer {token}"
        retryable = method.upper() in {"GET", "HEAD"}
        attempt = 0
        refreshed = False
        while True:
            opened = ExitStack()
            try:
                response = opened.enter_context(
                    self.client.stream(method, url, headers=headers, **kwargs)
                )
            except _TRANSIENT_TRANSPORT_ERRORS:
                opened.close()
                if not retryable or attempt >= GOOGLE_REQUEST_RETRIES:
                    raise
                time.sleep(_google_backoff_seconds(attempt))
                attempt += 1
                continue
            refresh = False
            delay: float | None = None
            with opened:
                if (
                    response.status_code == 401
                    and not refreshed
                    and self.credentials.get("refresh_token")
                ):
                    refresh = True
                else:
                    if response.status_code == 403:
                        # The rate-limit reason is in the (small) error body.
                        response.read()
                    delay = _google_retry_delay_for(response, retryable, attempt)
                    if delay is None:
                        response.raise_for_status()
                        yield response
                        return
            if refresh:
                headers["Authorization"] = f"Bearer {self._refresh_rejected_token(token)}"
                refreshed = True
                continue
            assert delay is not None
            time.sleep(delay)
            attempt += 1

    def _stored_token(self) -> str:
        return str(self.credentials.get("token") or self.credentials.get("access_token") or "")

    def _token_expiring(self) -> bool:
        """True when the stored expiry is near and the session can refresh."""
        if not (self.credentials.get("refresh_token") and self.credentials.get("client_id")):
            return False
        raw = self.credentials.get("expiry")
        if not isinstance(raw, str) or not raw.strip():
            return False
        try:
            expiry = dt.datetime.fromisoformat(raw.strip())
        except ValueError:
            return False
        if expiry.tzinfo is None:
            expiry = expiry.replace(tzinfo=dt.UTC)
        return expiry - GOOGLE_TOKEN_REFRESH_MARGIN <= dt.datetime.now(dt.UTC)

    def _access_token(self) -> str:
        token = self._stored_token()
        if not token or self._token_expiring():
            # Detail fetches run on a thread pool; one thread refreshes while
            # the others wait and then reuse the token it stored.
            with self._refresh_lock:
                token = self._stored_token()
                if not token or self._token_expiring():
                    self._refresh()
                    token = self._stored_token()
        if not token:
            raise RuntimeError(f"Google token file has no access token: {self.token_path}")
        return token

    def _refresh_rejected_token(self, rejected: str) -> str:
        """Refresh after a 401 unless another thread already replaced ``rejected``."""
        with self._refresh_lock:
            if self._stored_token() == rejected:
                self._refresh()
            return self._stored_token()

    def _refresh(self) -> None:
        """Exchange the refresh token; callers hold ``_refresh_lock``."""
        required = ("refresh_token", "client_id")
        missing = [key for key in required if not self.credentials.get(key)]
        if missing:
            raise RuntimeError(f"Google credentials cannot refresh; missing {', '.join(missing)}")
        token_uri = str(self.credentials.get("token_uri") or "https://oauth2.googleapis.com/token")
        _validate_token_uri(token_uri)
        data = {
            "grant_type": "refresh_token",
            "refresh_token": self.credentials["refresh_token"],
            "client_id": self.credentials["client_id"],
        }
        if self.credentials.get("client_secret"):
            data["client_secret"] = self.credentials["client_secret"]
        response = self._post_refresh(token_uri, data)
        if response.is_error:
            code = _google_oauth_error_code(response)
            if code == "invalid_grant":
                raise RuntimeError(
                    f"Google OAuth refresh failed ({response.status_code}: invalid_grant); "
                    "reauthorize the Google source"
                )
            detail = f": {code}" if code else ""
            raise RuntimeError(f"Google OAuth refresh failed ({response.status_code}{detail})")
        refreshed = json_payload(response)
        access_token = refreshed.get("access_token") if isinstance(refreshed, dict) else None
        if not isinstance(access_token, str) or not access_token.strip():
            raise RuntimeError("Google OAuth provider returned an invalid response")
        try:
            expires_in = int(refreshed.get("expires_in", 3600))
        except (TypeError, ValueError, OverflowError) as error:
            raise RuntimeError("Google OAuth provider returned an invalid expiry") from error
        self.credentials["token"] = access_token
        self.credentials["access_token"] = access_token
        self.credentials["expiry"] = (
            dt.datetime.now(dt.UTC) + dt.timedelta(seconds=expires_in)
        ).isoformat()
        body = json.dumps(self.credentials, indent=2, sort_keys=True) + "\n"
        _cache_dir.write_private_text(self.token_path, body, prefix=f".{self.token_path.name}.")

    def _post_refresh(self, token_uri: str, data: dict[str, Any]) -> httpx.Response:
        """POST the refresh grant, retrying transport failures and transient statuses.

        Replaying a refresh-token grant is safe: Google does not rotate the
        refresh token, so a duplicate exchange only mints another access
        token. Without this one throttled or timed-out token request failed
        the whole source. OAuth errors (400/401) are returned unretried so the
        caller reports them.
        """
        attempt = 0
        while True:
            try:
                response = self.client.post(token_uri, data=data)
            except _TRANSIENT_TRANSPORT_ERRORS:
                if attempt >= GOOGLE_REQUEST_RETRIES:
                    raise
                time.sleep(_google_backoff_seconds(attempt))
                attempt += 1
                continue
            delay = _google_retry_delay_for(response, True, attempt)
            if delay is None:
                return response
            time.sleep(delay)
            attempt += 1


def _google_backoff_seconds(attempt: int) -> float:
    return GOOGLE_RETRY_BASE_SECONDS * float(2**attempt)


def _google_retry_delay_for(
    response: httpx.Response, retryable: bool, attempt: int
) -> float | None:
    """Seconds to wait before retrying ``response``, or None to stop.

    Shared by ``GoogleSession.request`` and ``GoogleSession.stream``: only
    idempotent methods are retried, only for transient statuses and
    rate-limit 403s, and only within the retry budget.
    """
    if not retryable or attempt >= GOOGLE_REQUEST_RETRIES:
        return None
    transient = response.status_code in GOOGLE_RETRY_STATUSES or (
        response.status_code == 403 and _google_403_should_retry(response)
    )
    if not transient:
        return None
    return _google_retry_delay(response, attempt)


def _google_retry_delay(response: httpx.Response, attempt: int) -> float | None:
    """Return the wait before retrying, or None when Retry-After exceeds the cap."""
    server_delay = retry_after_seconds(response.headers.get("retry-after"))
    if server_delay is None:
        return _google_backoff_seconds(attempt)
    if server_delay > GOOGLE_MAX_RETRY_AFTER_SECONDS:
        return None
    return max(server_delay, _google_backoff_seconds(attempt))


def _google_oauth_error_code(response: httpx.Response) -> str | None:
    """Return only a small allowlisted OAuth error code from a failed refresh."""

    try:
        payload = json_payload(response, max_bytes=8 * 1024)
    except RuntimeError:
        return None
    if not isinstance(payload, dict):
        return None
    code = payload.get("error")
    if isinstance(code, str) and code in GOOGLE_OAUTH_ERROR_CODES:
        return code
    return None


def _validate_token_uri(value: str) -> None:
    try:
        parsed = httpx.URL(value)
    except (TypeError, ValueError) as error:
        raise RuntimeError("Google token URI is invalid") from error
    host = (parsed.host or "").lower()
    if (
        parsed.scheme != "https"
        or parsed.username
        or parsed.password
        or parsed.query
        or parsed.fragment
        or host not in {"oauth2.googleapis.com", "www.googleapis.com", "accounts.google.com"}
    ):
        raise RuntimeError("Google token URI must use an HTTPS Google OAuth endpoint")


def _is_drive_container(item: dict[str, Any]) -> bool:
    mime_type = item.get("mimeType")
    if mime_type == GOOGLE_DRIVE_FOLDER_MIME_TYPE:
        return True
    if mime_type != GOOGLE_DRIVE_SHORTCUT_MIME_TYPE:
        return False
    details = item.get("shortcutDetails")
    return isinstance(details, dict) and details.get("targetMimeType") == (
        GOOGLE_DRIVE_FOLDER_MIME_TYPE
    )


def fetch_drive(
    token_path: Path,
    project: str,
    query: str = "trashed = false",
    client: httpx.Client | None = None,
    cache_dir: Path | None = None,
    max_content_chars: int = DEFAULT_MAX_DRIVE_CONTENT_CHARS,
    max_documents: int | None = None,
    permission_acl: bool = False,
) -> Iterable[Document]:
    """Yield Drive files as documents.

    With ``permission_acl`` each document's ACL is the file's Drive sharing,
    mapped by :func:`drive_permission_acl`, so a shared store shows a file
    only to principals granted one of its labels.
    """
    if max_content_chars <= 0:
        raise ValueError("max_content_chars must be greater than zero")
    if max_documents is not None and max_documents <= 0:
        raise ValueError("max_documents must be greater than zero")
    strict = max_documents is None
    cache_lock: sqlite3.Connection | None = None
    cache: sqlite3.Connection | None = None
    drive_scope: str | None = None
    drive_start_page_token: str | None = None
    drive_cursor_eligible = (
        strict and cache_dir is not None and query.strip() == DRIVE_DEFAULT_QUERY
    )
    content_deferred = False
    staged_rebind = False
    preserve_previous_binding = False
    try:
        if cache_dir is not None:
            cache_lock = _google_cache_lock(cache_dir, "drive")
        cache = _drive_cache(cache_dir)
        with GoogleSession(token_path, client) as session:
            cached_page_token: str | None = None
            if cache is not None:
                drive_scope = _drive_scope_fingerprint(
                    session._credential_snapshot, project, query, permission_acl
                )
                binding = cache.execute("SELECT scope FROM sync_state LIMIT 1").fetchone()
                if binding is None or str(binding[0]) != drive_scope:
                    preserve_previous_binding = (
                        binding is not None
                        or cache.execute("SELECT 1 FROM files LIMIT 1").fetchone() is not None
                    )
                    if preserve_previous_binding:
                        # Keep the previous cache and cursor durable until the
                        # new scope has produced a successful listing.
                        cache.execute("SAVEPOINT drive_rebind")
                        staged_rebind = True
                    # A first sync has nothing to protect. Binding it now lets a
                    # run that fails later keep the files it downloaded.
                    _drive_reset_cache(cache, drive_scope, commit=not staged_rebind)
                else:
                    cached_page_token = _drive_cached_page_token(cache, drive_scope)
            if drive_cursor_eligible:
                assert cache is not None and drive_scope is not None
                if cached_page_token is not None:
                    try:
                        yield from _fetch_drive_changes_delta(
                            session,
                            cache,
                            project,
                            drive_scope,
                            cached_page_token,
                            max_content_chars,
                            permission_acl,
                        )
                        return
                    except _DriveChangesExpired:
                        # Preserve the expired snapshot and cursor until a
                        # complete replacement has been fetched.
                        cache.execute("SAVEPOINT drive_rebind")
                        staged_rebind = True
                        preserve_previous_binding = True
                        _drive_reset_cache(cache, drive_scope, commit=False)
                drive_start_page_token = _drive_start_page_token(session)
            page_token: str | None = None
            seen_page_tokens: set[str] = set()
            listed_ids: set[str] = set()
            pending_writes = 0
            emitted = 0
            while True:
                remaining = None if max_documents is None else max_documents - emitted
                if remaining is not None and remaining <= 0:
                    break
                params = {
                    "q": query,
                    "pageSize": min(1000, remaining) if remaining is not None else 1000,
                    "fields": _drive_fields(DRIVE_FIELDS, "files", permission_acl),
                    "supportsAllDrives": "true",
                    "includeItemsFromAllDrives": "true",
                }
                if page_token:
                    params["pageToken"] = page_token
                response = session.request(
                    "GET", "https://www.googleapis.com/drive/v3/files", params=params
                )
                payload = json_payload(response)
                if not isinstance(payload, dict):
                    if strict:
                        raise RuntimeError(
                            "Drive listing is not an object; refusing partial snapshot"
                        )
                    print(
                        "Drive listing skipped: provider returned a non-object value",
                        file=sys.stderr,
                    )
                    break
                if strict and payload.get("incompleteSearch"):
                    raise RuntimeError("Drive listing is incomplete; refusing partial snapshot")
                items = _first_listings(
                    _google_records(payload.get("files"), "Drive file", strict=strict),
                    listed_ids,
                    "Drive file",
                )
                listed_ids.update(str(item["id"]) for item in items)
                if permission_acl:
                    for item in items:
                        if not _is_drive_container(item):
                            _resolve_drive_permissions(session, item)
                # Download and emit one bounded batch at a time. A Drive page can
                # contain 1000 metadata records; retaining all response bodies
                # until the page completes caused multi-gigabyte RSS spikes.
                for batch_start in range(0, len(items), DRIVE_BATCH_SIZE):
                    batch_items = items[batch_start : batch_start + DRIVE_BATCH_SIZE]
                    bodies: dict[str, str] = {}
                    cached_items: dict[str, str] = {}
                    missing_items: list[dict[str, Any]] = []
                    downloaded_ids: set[str] = set()
                    stale_ids: set[str] = set()
                    for item in batch_items:
                        file_id = item["id"]
                        if _is_drive_container(item):
                            # Folder records are containers, not documents. The
                            # listing remains complete while their children are
                            # emitted as ordinary files on this and later pages.
                            continue
                        modified_time = _drive_modified_time(item, file_id, strict)
                        if modified_time is None:
                            continue
                        cached = _cached_drive_version(cache, file_id, modified_time)
                        if cached is None:
                            missing_items.append(item)
                        else:
                            bodies[file_id], cached_items[file_id] = cached
                    if missing_items:
                        with ThreadPoolExecutor(
                            max_workers=min(DRIVE_CONTENT_CONCURRENCY, len(missing_items)),
                            thread_name_prefix="cortana-drive",
                        ) as pool:
                            downloaded = pool.map(
                                lambda item: _safe_drive_content(session, item),
                                missing_items,
                            )
                            for item, (body, error_name) in zip(
                                missing_items, downloaded, strict=True
                            ):
                                file_id = item["id"]
                                if error_name is None:
                                    downloaded_ids.add(file_id)
                                else:
                                    stale = _cached_drive_content(cache, file_id)
                                    if stale is not None:
                                        body = stale
                                        stale_ids.add(file_id)
                                    elif strict:
                                        raise RuntimeError(
                                            f"Drive file content unavailable: id={file_id} "
                                            f"error={error_name}; refusing incomplete snapshot"
                                        )
                                    # Either way the degraded body never blesses
                                    # the cursor: the next run retries the fetch.
                                    # Bounded trials keep the empty body and skip
                                    # the record below.
                                    content_deferred = True
                                    print(
                                        "drive file content unavailable: "
                                        f"id={file_id} error={error_name} "
                                        f"using_stale_cache={stale is not None}",
                                        file=sys.stderr,
                                    )
                                bodies[file_id] = body
                    for item in batch_items:
                        file_id = str(item["id"])
                        if _is_drive_container(item):
                            continue
                        modified_time = _drive_modified_time(item, file_id, strict)
                        if modified_time is None:
                            continue
                        body = bodies[file_id]
                        if cache is not None and file_id not in stale_ids:
                            if file_id in downloaded_ids:
                                cache.execute(
                                    "INSERT OR REPLACE INTO files("
                                    "id,modified_time,body,original_chars,truncated,item) "
                                    "VALUES(?,?,?,?,?,?)",
                                    _drive_cache_values(file_id, modified_time, body, item),
                                )
                                pending_writes += 1
                            else:
                                # Rewriting an unchanged row still dirties its
                                # pages under a FULL-sync rollback journal.
                                item_json = _drive_item_json(item)
                                if item_json != cached_items.get(file_id):
                                    cache.execute(
                                        "UPDATE files SET item=? WHERE id=?",
                                        (item_json, file_id),
                                    )
                                    pending_writes += 1
                        if cache is not None:
                            cache.execute("INSERT OR IGNORE INTO seen(id) VALUES(?)", (file_id,))
                            if pending_writes >= 100 and not staged_rebind:
                                cache.commit()
                                pending_writes = 0
                        # Same test as ``not body.strip()`` without copying the body.
                        if (not body or body.isspace()) and not strict:
                            # Bounded trials skip empty bodies; a strict run
                            # keeps the item's metadata with an explicit
                            # no-text marker (_drive_document adds it) instead
                            # of aborting an otherwise complete snapshot.
                            continue
                        try:
                            document = _drive_document(
                                item,
                                body,
                                project,
                                max_content_chars,
                                content_stale=file_id in stale_ids,
                                permission_acl=permission_acl,
                            )
                        except RuntimeError as error:
                            if strict:
                                raise
                            _warn_skipped_record("Drive file", file_id, error.__cause__ or error)
                            continue
                        yield document
                        emitted += 1
                        if max_documents is not None and emitted >= max_documents:
                            break
                    if max_documents is not None and emitted >= max_documents:
                        break
                if max_documents is not None and emitted >= max_documents:
                    break
                if cache is not None and pending_writes and not staged_rebind:
                    cache.commit()
                    pending_writes = 0
                raw_next_page_token = payload.get("nextPageToken")
                if raw_next_page_token is None:
                    break
                if isinstance(raw_next_page_token, str) and raw_next_page_token:
                    page_token = _fresh_page_token(
                        raw_next_page_token, seen_page_tokens, "Drive listing"
                    )
                    continue
                if strict:
                    raise RuntimeError(
                        "Drive listing has invalid nextPageToken; refusing partial snapshot"
                    )
                print(
                    "Drive listing skipped: nextPageToken is not a non-empty string",
                    file=sys.stderr,
                )
                break
        if cache is not None:
            if max_documents is None:
                # A capped run is a partial snapshot: it must never prune cached
                # bodies it did not list, or every bounded sync would invalidate
                # the whole derived cache. Additive writes above are safe.
                cache.execute("DELETE FROM files WHERE id NOT IN (SELECT id FROM seen)")
                if drive_cursor_eligible and drive_scope is not None and not content_deferred:
                    cache.execute("DELETE FROM sync_state")
                    cache.execute(
                        "INSERT INTO sync_state(scope,page_token) VALUES(?,?)",
                        (drive_scope, drive_start_page_token or ""),
                    )
            # Small bounded probes must persist additive cache writes too.
            # A bounded run cannot prove that a new scope was listed fully;
            # even warning paths must leave the prior cache untouched.
            if staged_rebind and (content_deferred or (not strict and preserve_previous_binding)):
                cache.rollback()
            else:
                cache.commit()
    finally:
        try:
            if cache is not None:
                cache.close()
        finally:
            if cache_lock is not None:
                cache_lock.close()


def fetch_gmail(
    token_path: Path,
    project: str,
    query: str = "",
    labels: list[str] | None = None,
    client: httpx.Client | None = None,
    cache_dir: Path | None = None,
    max_documents: int | None = None,
) -> Iterable[Document]:
    strict = max_documents is None
    cache_lock: sqlite3.Connection | None = None
    cache: sqlite3.Connection | None = None
    scope: str | None = None
    try:
        if cache_dir is not None:
            cache_lock = _gmail_cache_lock(cache_dir)
        cache = _gmail_cache(cache_dir)
        with GoogleSession(token_path, client) as session:
            if cache is not None:
                scope = _gmail_scope_fingerprint(session._credential_snapshot, project)
                cached_history_id = _gmail_cached_history_id(cache, scope)
                if strict and (query or labels):
                    # A filtered full listing will replace the cached set. It
                    # must not leave a cursor that certifies an unfiltered
                    # snapshot, even if the filtered run later fails.
                    cache.execute(
                        "UPDATE sync_state SET history_id='', unfiltered_snapshot=0 WHERE scope=?",
                        (scope,),
                    )
                    cache.commit()
                history_id = cached_history_id if strict and not query and not labels else None
                if history_id is not None:
                    try:
                        yield from _fetch_gmail_history_delta(
                            session, cache, project, scope, history_id
                        )
                        return
                    except _GmailHistoryExpired:
                        # Gmail history cursors expire. Clearing the derived
                        # snapshot forces the ordinary full listing below;
                        # no stale cursor can advance a partial reconciliation.
                        cache.execute("DELETE FROM messages")
                        cache.execute(
                            "UPDATE sync_state SET history_id='', unfiltered_snapshot=0 WHERE scope=?",
                            (scope,),
                        )
                        cache.commit()
            page_token: str | None = None
            seen_page_tokens: set[str] = set()
            listed_ids: set[str] = set()
            pending_writes = 0
            emitted = 0
            limit_reached = False
            history_ids: list[int] = []
            history_id_missing = False
            listing_history_id: str | None = None
            if strict and cache is not None and scope is not None and not query and not labels:
                listing_history_id = _gmail_listing_history_id(session, cache, scope)
            while True:
                params: dict[str, Any] = {
                    "maxResults": min(500, max_documents or 500),
                    "q": query,
                }
                if labels:
                    params["labelIds"] = labels
                if page_token:
                    params["pageToken"] = page_token
                response = session.request(
                    "GET",
                    "https://gmail.googleapis.com/gmail/v1/users/me/messages",
                    params=params,
                )
                listing = json_payload(response)
                if not isinstance(listing, dict):
                    if strict:
                        raise RuntimeError(
                            "Gmail listing is not an object; refusing partial snapshot"
                        )
                    print(
                        "Gmail listing skipped: provider returned a non-object value",
                        file=sys.stderr,
                    )
                    break
                messages: dict[str, dict[str, Any]] = {}
                # Cached messages are converted once to prove they are still
                # valid; keep that Document (and the history id) for emission
                # instead of converting the message a second time, and drop
                # the larger raw message right away.
                validated: dict[str, tuple[int | None, Document]] = {}
                missing_ids: list[str] = []
                references = _first_listings(
                    _google_records(listing.get("messages"), "Gmail message", strict=strict),
                    listed_ids,
                    "Gmail message",
                )
                if max_documents is not None:
                    references = references[: max_documents - emitted]
                listed_ids.update(str(reference["id"]) for reference in references)
                for reference in references:
                    message_id = reference["id"]
                    message = _cached_gmail_message(cache, message_id)
                    if message is None:
                        missing_ids.append(message_id)
                    elif message.get("id") != message_id:
                        _warn_skipped_record("Gmail message", message_id, "cached id mismatch")
                        if cache is not None:
                            cache.execute("DELETE FROM messages WHERE id=?", (message_id,))
                        missing_ids.append(message_id)
                    else:
                        try:
                            cached_document = _gmail_document(message, project)
                        except (AttributeError, TypeError, ValueError, KeyError):
                            # Keep the old cached bytes until a replacement has
                            # been fetched and validated successfully.
                            missing_ids.append(message_id)
                        else:
                            validated[message_id] = (
                                _gmail_message_history_id(message),
                                cached_document,
                            )
                if missing_ids:
                    with ThreadPoolExecutor(
                        max_workers=min(GMAIL_DETAIL_CONCURRENCY, len(missing_ids)),
                        thread_name_prefix="cortana-gmail",
                    ) as pool:
                        fetched = list(
                            pool.map(
                                lambda message_id: _fetch_gmail_message(
                                    session, message_id, announce_skip=False
                                ),
                                missing_ids,
                            )
                        )
                    retry_ids = [
                        message_id
                        for message_id, message in zip(missing_ids, fetched, strict=True)
                        if message is None
                    ]
                    if retry_ids:
                        # Denied details are usually account-level throttling
                        # that outlasts the per-request backoff. A second pass
                        # after a pause rides out short windows before a strict
                        # run refuses the snapshot; it announces the skips that
                        # survive it.
                        time.sleep(GMAIL_SECOND_PASS_PAUSE_SECONDS)
                        with ThreadPoolExecutor(
                            max_workers=min(GMAIL_DETAIL_CONCURRENCY, len(retry_ids)),
                            thread_name_prefix="cortana-gmail-retry",
                        ) as pool:
                            retried = pool.map(
                                lambda message_id: _fetch_gmail_message(session, message_id),
                                retry_ids,
                            )
                            recovered = {
                                message_id: message
                                for message_id, message in zip(retry_ids, retried, strict=True)
                                if message is not None
                            }
                        fetched = [
                            recovered.get(message_id, message)
                            for message_id, message in zip(missing_ids, fetched, strict=True)
                        ]
                    unavailable = 0
                    for message_id, message in zip(missing_ids, fetched, strict=True):
                        if message is None:
                            if strict:
                                raise RuntimeError(
                                    "Gmail message detail unavailable: "
                                    f"id={message_id}; refusing partial snapshot"
                                )
                            unavailable += 1
                        else:
                            if message.get("id") != message_id:
                                if strict:
                                    raise RuntimeError(
                                        "Gmail message detail id mismatch: "
                                        f"requested={message_id} received={message.get('id')}"
                                    )
                                _warn_skipped_record(
                                    "Gmail message",
                                    message_id,
                                    "detail id mismatch",
                                )
                            else:
                                messages[message_id] = message
                    maximum_unavailable = max(10, len(missing_ids) // 10)
                    if unavailable > maximum_unavailable:
                        raise RuntimeError(
                            "Gmail denied too many message details "
                            f"({unavailable}/{len(missing_ids)}); refusing partial snapshot"
                        )
                missing_set = set(missing_ids)
                for reference in references:
                    message_id = reference["id"]
                    prepared = validated.get(message_id)
                    message = None
                    if prepared is None:
                        message = messages.get(message_id)
                        if message is None:
                            continue
                        message_history_id = _gmail_message_history_id(message)
                    else:
                        message_history_id = prepared[0]
                    if message_history_id is None:
                        history_id_missing = True
                    else:
                        history_ids.append(message_history_id)
                    try:
                        if message is None:
                            assert prepared is not None
                            document = prepared[1]
                        else:
                            document = _gmail_document(message, project)
                        if message is not None and message_id in missing_set and cache is not None:
                            cache.execute(
                                "INSERT OR REPLACE INTO messages(id,body) VALUES(?,?)",
                                (message_id, json.dumps(message, separators=(",", ":"))),
                            )
                            pending_writes += 1
                        if cache is not None:
                            cache.execute("INSERT OR IGNORE INTO seen(id) VALUES(?)", (message_id,))
                            if pending_writes >= 100:
                                cache.commit()
                                pending_writes = 0
                        yield document
                        emitted += 1
                        if max_documents is not None and emitted >= max_documents:
                            limit_reached = True
                            break
                    except (AttributeError, TypeError, ValueError, KeyError) as error:
                        if strict:
                            raise RuntimeError(
                                f"Gmail message conversion failed: id={message_id}"
                            ) from error
                        _warn_skipped_record("Gmail message", message_id, error)
                if limit_reached:
                    break
                raw_next_page_token = listing.get("nextPageToken")
                if raw_next_page_token is None:
                    break
                if isinstance(raw_next_page_token, str) and raw_next_page_token:
                    page_token = _fresh_page_token(
                        raw_next_page_token, seen_page_tokens, "Gmail listing"
                    )
                    continue
                if strict:
                    raise RuntimeError(
                        "Gmail listing has invalid nextPageToken; refusing partial snapshot"
                    )
                print(
                    "Gmail listing skipped: nextPageToken is not a non-empty string",
                    file=sys.stderr,
                )
                break
        if cache is not None:
            if max_documents is None:
                # A capped run is a partial snapshot and must not prune cached
                # messages it never listed; only a complete run reconciles the
                # persistent message cache.
                cache.execute("DELETE FROM messages WHERE id NOT IN (SELECT id FROM seen)")
                if listing_history_id is None and history_ids and not history_id_missing:
                    listing_history_id = str(min(history_ids))
                if not query and not labels and listing_history_id is not None:
                    assert scope is not None
                    cache.execute("DELETE FROM sync_state")
                    cache.execute(
                        "INSERT INTO sync_state(scope,history_id,unfiltered_snapshot) VALUES(?,?,1)",
                        (scope, listing_history_id),
                    )
            cache.commit()
    finally:
        try:
            if cache is not None:
                cache.close()
        finally:
            if cache_lock is not None:
                cache_lock.close()


def _google_cache_identity(token_bytes: bytes) -> bytes:
    """Use stable account fields only when they identify an account."""
    try:
        credentials = json.loads(token_bytes)
    except (UnicodeDecodeError, json.JSONDecodeError):
        credentials = None
    if isinstance(credentials, dict) and any(
        isinstance(credentials.get(key), str) and credentials[key].strip()
        for key in ("refresh_token", "sub", "email")
    ):
        identity = {
            key: credentials.get(key)
            for key in ("refresh_token", "client_id", "token_uri", "sub", "email")
            if credentials.get(key)
        }
        return json.dumps(identity, sort_keys=True).encode()
    # An application identifier alone cannot distinguish accounts.
    return token_bytes


def _gmail_scope_fingerprint(token_bytes: bytes, project: str) -> str:
    """Bind a Gmail cursor to the session credentials and source scope."""
    digest = hashlib.sha256()
    digest.update(_google_cache_identity(token_bytes))
    digest.update(b"\0")
    digest.update(project.encode())
    return digest.hexdigest()


def _gmail_cached_history_id(cache: sqlite3.Connection, scope: str) -> str | None:
    row = cache.execute(
        "SELECT scope,history_id,unfiltered_snapshot FROM sync_state LIMIT 1"
    ).fetchone()
    if row is None or str(row[0]) != scope:
        # Legacy cache entries without a binding cannot be attributed safely.
        # A source may also be reauthorized to a different account. Clear the
        # disposable derived cache before any bounded or full run can reuse it.
        cache.execute("DELETE FROM messages")
        cache.execute("DELETE FROM sync_state")
        cache.execute("INSERT INTO sync_state(scope,history_id) VALUES(?, '')", (scope,))
        cache.commit()
        return None
    history_id = str(row[1]).strip()
    return history_id if row[2] == 1 and history_id.isdigit() and int(history_id) > 0 else None


def _gmail_listing_history_id(
    session: GoogleSession, cache: sqlite3.Connection, scope: str
) -> str | None:
    """The mailbox history id a full listing starts from, or ``None`` if unknown.

    Every later change has a higher id, so this is the cursor the finished
    listing continues from. The ids on the messages are not usable for that:
    each names the last change to its own message, and Gmail keeps history for
    about a week, so the oldest one in a real mailbox is already expired.

    The id is stored with ``unfiltered_snapshot`` unset. A listing that is
    interrupted and resumed reuses it, because the bodies cached by the first
    attempt are only current as of that id. Without such an id, bodies cached
    by a trial or filtered run may have changed since, so they are read again.
    """
    row = cache.execute(
        "SELECT history_id FROM sync_state WHERE scope=? AND unfiltered_snapshot=0", (scope,)
    ).fetchone()
    pending = str(row[0]).strip() if row is not None else ""
    if pending.isdigit() and int(pending) > 0:
        return pending
    try:
        response = session.request("GET", "https://gmail.googleapis.com/gmail/v1/users/me/profile")
    except httpx.HTTPStatusError as error:
        print(
            f"Gmail profile unavailable: status={error.response.status_code}; "
            "using message history ids",
            file=sys.stderr,
        )
        return None
    profile = json_payload(response)
    history_id = _gmail_message_history_id(profile) if isinstance(profile, dict) else None
    if history_id is None:
        return None
    cache.execute("DELETE FROM messages")
    cache.execute(
        "UPDATE sync_state SET history_id=?, unfiltered_snapshot=0 WHERE scope=?",
        (str(history_id), scope),
    )
    cache.commit()
    return str(history_id)


def _gmail_message_history_id(message: dict[str, Any]) -> int | None:
    value = message.get("historyId")
    if isinstance(value, bool):
        return None
    try:
        parsed = int(str(value).strip())
    except (TypeError, ValueError):
        return None
    return parsed if parsed > 0 else None


def _gmail_history_message_ids(
    payload: dict[str, Any],
) -> tuple[set[str], set[str], str]:
    raw_history_id = payload.get("historyId")
    if isinstance(raw_history_id, bool) or not str(raw_history_id or "").strip().isdigit():
        raise RuntimeError("Gmail history has invalid historyId")
    history_id = str(raw_history_id).strip()
    changed: set[str] = set()
    deleted: set[str] = set()
    history = payload.get("history", [])
    if history is None:
        history = []
    if not isinstance(history, list):
        raise RuntimeError("Gmail history is not a list; refusing partial snapshot")
    for index, entry in enumerate(history):
        if not isinstance(entry, dict):
            raise RuntimeError(f"Gmail history record={index} is not an object")
        for field in ("messagesAdded", "messagesDeleted", "labelsAdded", "labelsRemoved"):
            records = entry.get(field, [])
            if records is None:
                continue
            if not isinstance(records, list):
                raise RuntimeError(f"Gmail history {field} is not a list")
            for record_index, record in enumerate(records):
                if not isinstance(record, dict):
                    raise RuntimeError(
                        f"Gmail history {field} record={record_index} is not an object"
                    )
                message = record.get("message")
                if not isinstance(message, dict):
                    raise RuntimeError(
                        f"Gmail history {field} record={record_index} has no message"
                    )
                message_id = message.get("id")
                if not isinstance(message_id, str) or not message_id.strip():
                    raise RuntimeError(
                        f"Gmail history {field} record={record_index} has invalid id"
                    )
                message_id = message_id.strip()
                if field == "messagesDeleted":
                    deleted.add(message_id)
                    changed.discard(message_id)
                elif message_id not in deleted:
                    changed.add(message_id)
    return changed, deleted, history_id


class _InvalidCachedGmailMessage(Exception):
    pass


def _fetch_gmail_history_delta(
    session: GoogleSession,
    cache: sqlite3.Connection,
    project: str,
    scope: str,
    start_history_id: str,
) -> Iterable[Document]:
    changed: set[str] = set()
    deleted: set[str] = set()
    next_page_token: str | None = None
    seen_page_tokens: set[str] = set()
    latest_history_id: str | None = None
    while True:
        params: dict[str, Any] = {
            "startHistoryId": start_history_id,
            "historyTypes": [
                "messageAdded",
                "messageDeleted",
                "labelAdded",
                "labelRemoved",
            ],
        }
        if next_page_token:
            params["pageToken"] = next_page_token
        try:
            response = session.request(
                "GET",
                "https://gmail.googleapis.com/gmail/v1/users/me/history",
                params=params,
            )
        except httpx.HTTPStatusError as error:
            if error.response.status_code in {404, 410}:
                raise _GmailHistoryExpired from error
            raise
        payload = json_payload(response)
        if not isinstance(payload, dict):
            raise RuntimeError("Gmail history is not an object; refusing partial snapshot")
        page_changed, page_deleted, page_history_id = _gmail_history_message_ids(payload)
        changed.update(page_changed)
        deleted.update(page_deleted)
        changed.difference_update(deleted)
        latest_history_id = page_history_id
        raw_next_page_token = payload.get("nextPageToken")
        if raw_next_page_token is None:
            break
        if isinstance(raw_next_page_token, str) and raw_next_page_token.strip():
            next_page_token = _fresh_page_token(
                raw_next_page_token.strip(), seen_page_tokens, "Gmail history"
            )
            continue
        raise RuntimeError("Gmail history has invalid nextPageToken; refusing partial snapshot")
    if latest_history_id is None:
        raise RuntimeError("Gmail history returned no cursor")

    updates: dict[str, dict[str, Any]] = {}
    if changed:
        with ThreadPoolExecutor(
            max_workers=min(GMAIL_DETAIL_CONCURRENCY, len(changed)),
            thread_name_prefix="cortana-gmail-history",
        ) as pool:
            fetched = pool.map(
                lambda message_id: _fetch_gmail_message(session, message_id),
                sorted(changed),
            )
            for message_id, message in zip(sorted(changed), fetched, strict=True):
                if message is None:
                    raise RuntimeError(
                        f"Gmail history message detail unavailable: id={message_id}; "
                        "refusing incomplete delta"
                    )
                if message.get("id") != message_id:
                    raise RuntimeError(
                        f"Gmail history message detail id mismatch: requested={message_id}; "
                        "refusing incomplete delta"
                    )
                if _gmail_excluded(message):
                    # The full listing omits trash and spam; a delta that saw
                    # the message move there must drop it the same way.
                    deleted.add(message_id)
                else:
                    updates[message_id] = message

    cache.execute("BEGIN")
    try:
        for message_id in deleted:
            cache.execute("DELETE FROM messages WHERE id=?", (message_id,))
        for message_id, message in updates.items():
            cache.execute(
                "INSERT OR REPLACE INTO messages(id,body) VALUES(?,?)",
                (message_id, json.dumps(message, separators=(",", ":"))),
            )
        cache.execute("DELETE FROM sync_state")
        cache.execute(
            "INSERT INTO sync_state(scope,history_id,unfiltered_snapshot) VALUES(?,?,1)",
            (scope, latest_history_id),
        )
        # Convert and emit the resulting snapshot in one streamed pass; the
        # cache changes and history cursor commit only once every row,
        # including older cached entries, has converted. A failed run emits a
        # partial stream that the host discards with the failed snapshot.
        for message_id, body in cache.execute("SELECT id,body FROM messages ORDER BY id"):
            try:
                message = updates.get(message_id) or json.loads(body)
                if not isinstance(message, dict) or message.get("id") != message_id:
                    raise ValueError("cached id mismatch")
                document = _gmail_document(message, project)
            except (AttributeError, TypeError, ValueError, KeyError, json.JSONDecodeError) as error:
                if message_id in updates:
                    raise RuntimeError(
                        f"Gmail history message conversion failed: id={message_id}"
                    ) from error
                raise _InvalidCachedGmailMessage(message_id) from error
            yield document
        cache.commit()
    except _InvalidCachedGmailMessage as error:
        cache.rollback()
        # Preserve cached bodies and their account/project binding. An empty
        # cursor forces a full listing without losing the scope needed to
        # invalidate these bodies if the account changes before recovery.
        cache.execute(
            "UPDATE sync_state SET history_id='', unfiltered_snapshot=0 WHERE scope=?", (scope,)
        )
        cache.commit()
        raise RuntimeError(f"Gmail cached message conversion failed: id={error}") from error
    except Exception:
        cache.rollback()
        raise


def _gmail_excluded(message: dict[str, Any]) -> bool:
    """True for messages in trash or spam, which the full listing never returns."""
    labels = message.get("labelIds")
    return isinstance(labels, list) and any(
        label in GMAIL_EXCLUDED_LABELS for label in labels if isinstance(label, str)
    )


def _fetch_gmail_message(
    session: GoogleSession, message_id: str, *, announce_skip: bool = True
) -> dict[str, Any] | None:
    response: httpx.Response | None = None
    for attempt in range(GMAIL_DETAIL_RETRIES + 1):
        try:
            response = session.request(
                "GET",
                f"https://gmail.googleapis.com/gmail/v1/users/me/messages/{message_id}",
                params={"format": "full"},
            )
            break
        except httpx.HTTPStatusError as error:
            status = error.response.status_code
            if status == 400 and attempt < GMAIL_DETAIL_RETRIES:
                time.sleep(GMAIL_DETAIL_RETRY_BACKOFF_SECONDS[attempt])
                continue
            throttled = status == 429 or (
                status == 403 and _google_403_should_retry(error.response)
            )
            if throttled and attempt < GMAIL_DETAIL_RETRIES:
                time.sleep(GMAIL_THROTTLE_BACKOFF_SECONDS[attempt])
                continue
            if status not in {403, 404}:
                raise
            if announce_skip:
                print(
                    f"gmail message skipped: id={message_id} status={error.response.status_code}",
                    file=sys.stderr,
                )
            return None
    if response is None:  # pragma: no cover - loop always breaks or returns above.
        return None
    message = json_payload(response)
    if not isinstance(message, dict) or not str(message.get("id") or "").strip():
        _warn_skipped_record(
            "Gmail message",
            message.get("id") if isinstance(message, dict) else None,
            "missing id",
        )
        return None
    message["id"] = str(message["id"]).strip()
    return message


def _google_cache_lock(cache_dir: Path, kind: str) -> sqlite3.Connection:
    """Serialize each connector cache's scope check, reads and writes."""
    try:
        lock = _private_cache(cache_dir / f"{kind}-lock.sqlite3")
    except sqlite3.Error as error:
        raise RuntimeError(f"failed to open {kind} cache lock") from error
    try:
        lock.execute("BEGIN IMMEDIATE")
    except sqlite3.Error as error:
        lock.close()
        raise RuntimeError(f"failed to acquire {kind} cache lock") from error
    return lock


def _gmail_cache_lock(cache_dir: Path) -> sqlite3.Connection:
    return _google_cache_lock(cache_dir, "gmail")


def _gmail_cache(cache_dir: Path | None) -> sqlite3.Connection | None:
    if cache_dir is None:
        return None
    connection = _private_cache(cache_dir / "gmail.sqlite3")
    connection.execute(
        "CREATE TABLE IF NOT EXISTS messages(id TEXT PRIMARY KEY,body TEXT NOT NULL)"
    )
    connection.execute(
        "CREATE TABLE IF NOT EXISTS sync_state("
        "scope TEXT PRIMARY KEY,history_id TEXT NOT NULL,"
        "unfiltered_snapshot INTEGER NOT NULL DEFAULT 0)"
    )
    columns = {row[1] for row in connection.execute("PRAGMA table_info(sync_state)")}
    if "unfiltered_snapshot" not in columns:
        # Old cursors cannot prove whether their cached snapshot was filtered.
        connection.execute(
            "ALTER TABLE sync_state ADD COLUMN unfiltered_snapshot INTEGER NOT NULL DEFAULT 0"
        )
    connection.execute("CREATE TEMP TABLE seen(id TEXT PRIMARY KEY)")
    return connection


def _calendar_cache(cache_dir: Path | None) -> sqlite3.Connection | None:
    if cache_dir is None:
        return None
    connection = _private_cache(cache_dir / "calendar.sqlite3")
    connection.execute(
        "CREATE TABLE IF NOT EXISTS events("
        "calendar_id TEXT NOT NULL,event_id TEXT NOT NULL,body TEXT NOT NULL,"
        "PRIMARY KEY(calendar_id,event_id))"
    )
    connection.execute(
        "CREATE TABLE IF NOT EXISTS sync_tokens("
        "calendar_id TEXT PRIMARY KEY,scope TEXT NOT NULL,token TEXT NOT NULL)"
    )
    # The cache was introduced after the connector shipped. Keep a future
    # schema change from silently reusing a token under a different account or
    # source configuration.
    try:
        connection.execute("ALTER TABLE sync_tokens ADD COLUMN scope TEXT NOT NULL DEFAULT ''")
    except sqlite3.OperationalError as error:
        if "duplicate column name" not in str(error).lower():
            raise
    connection.execute(
        "CREATE TABLE IF NOT EXISTS cache_scope(id INTEGER PRIMARY KEY CHECK(id=1), scope TEXT NOT NULL)"
    )
    return connection


def _calendar_scope_fingerprint(token_bytes: bytes, project: str, query: str) -> str:
    digest = hashlib.sha256()
    digest.update(_google_cache_identity(token_bytes))
    digest.update(b"\0")
    digest.update(project.encode())
    digest.update(b"\0")
    digest.update(query.encode())
    return digest.hexdigest()


def _bind_calendar_cache(cache: sqlite3.Connection, scope: str) -> None:
    row = cache.execute("SELECT scope FROM cache_scope WHERE id=1").fetchone()
    if row is None or str(row[0]) != scope:
        # Old caches have no provable binding, including calendars without a
        # sync token. They are derived and must be refetched before reuse.
        cache.execute("DELETE FROM events")
        cache.execute("DELETE FROM sync_tokens")
        cache.execute("INSERT OR REPLACE INTO cache_scope(id,scope) VALUES(1,?)", (scope,))
        cache.commit()


def _cached_calendar_token(cache: sqlite3.Connection, calendar_id: str, scope: str) -> str | None:
    row = cache.execute(
        "SELECT scope,token FROM sync_tokens WHERE calendar_id=?", (calendar_id,)
    ).fetchone()
    if row is None:
        return None
    if str(row[0]) != scope:
        cache.execute("DELETE FROM events WHERE calendar_id=?", (calendar_id,))
        cache.execute("DELETE FROM sync_tokens WHERE calendar_id=?", (calendar_id,))
        return None
    token = str(row[1]).strip()
    return token or None


def _iter_cached_calendar_documents(
    cache: sqlite3.Connection,
    calendar_id: str,
    calendar: dict[str, Any],
    project: str,
) -> Iterable[Document]:
    recurring_series: dict[str, dict[str, Any]] = {}
    rows = cache.execute(
        "SELECT body FROM events WHERE calendar_id=? ORDER BY event_id", (calendar_id,)
    )
    for (body,) in rows:
        event: Any = None
        try:
            event = json.loads(str(body))
            if not isinstance(event, dict) or not str(event.get("id") or "").strip():
                raise ValueError("missing event id")
            if event.get("status") == "cancelled":
                continue
            recurring_id = str(event.get("recurringEventId") or "")
            if recurring_id:
                _add_calendar_occurrence(recurring_series, recurring_id, event)
            else:
                yield _calendar_document(event, calendar, project)
        except (AttributeError, TypeError, ValueError, KeyError, json.JSONDecodeError) as error:
            raise RuntimeError(
                f"cached Calendar event conversion failed: id={event.get('id') if isinstance(event, dict) else 'unknown'}"
            ) from error
    for recurring_id, series in recurring_series.items():
        yield _calendar_series_document(recurring_id, series, calendar, project)


def _apply_calendar_pages(
    session: GoogleSession,
    cache: sqlite3.Connection,
    calendar_id: str,
    query: str,
    sync_token: str | None,
) -> str | None:
    page_token: str | None = None
    seen_page_tokens: set[str] = set()
    next_sync_token: str | None = None
    # Page tokens belong to a fixed query. Keep the cutoff stable while
    # fetching every page, including when the clock advances mid-listing.
    cutoff = (dt.datetime.now(dt.UTC) - dt.timedelta(days=365 * 5)).isoformat()
    while True:
        if sync_token:
            params: dict[str, Any] = {
                "singleEvents": "true",
                "showDeleted": "true",
                "maxResults": 2500,
                "syncToken": sync_token,
            }
        else:
            params = {
                "singleEvents": "true",
                "showDeleted": "false",
                "orderBy": "startTime",
                "timeMin": cutoff,
                "maxResults": 2500,
            }
            if query:
                params["q"] = query
        if page_token:
            params["pageToken"] = page_token
        response = session.request(
            "GET",
            f"https://www.googleapis.com/calendar/v3/calendars/{quote(calendar_id, safe='')}/events",
            params=params,
        )
        payload = json_payload(response)
        if not isinstance(payload, dict):
            raise RuntimeError("Calendar events are not an object; refusing partial snapshot")
        events = _google_records(payload.get("items"), "Calendar event", strict=True)
        for event in events:
            event_id = str(event.get("id") or "").strip()
            if not event_id:
                raise RuntimeError("Calendar event is missing an id; refusing partial snapshot")
            if event.get("status") == "cancelled":
                cache.execute(
                    "DELETE FROM events WHERE calendar_id=? AND event_id=?",
                    (calendar_id, event_id),
                )
            else:
                cache.execute(
                    "INSERT OR REPLACE INTO events(calendar_id,event_id,body) VALUES(?,?,?)",
                    (calendar_id, event_id, json.dumps(event, sort_keys=True)),
                )
        raw_next_page_token = payload.get("nextPageToken")
        if raw_next_page_token is None:
            raw_sync_token = payload.get("nextSyncToken")
            if raw_sync_token is not None:
                if not isinstance(raw_sync_token, str) or not raw_sync_token.strip():
                    raise RuntimeError("Calendar events have invalid nextSyncToken")
                next_sync_token = raw_sync_token.strip()
            break
        if isinstance(raw_next_page_token, str) and raw_next_page_token:
            page_token = _fresh_page_token(raw_next_page_token, seen_page_tokens, "Calendar events")
            continue
        raise RuntimeError("Calendar events have invalid nextPageToken; refusing partial snapshot")
    return next_sync_token


def _fetch_calendar_cached(
    token_path: Path,
    project: str,
    query: str,
    client: httpx.Client | None,
    cache_dir: Path,
) -> Iterable[Document]:
    cache_lock: sqlite3.Connection | None = None
    cache: sqlite3.Connection | None = None
    try:
        cache_lock = _google_cache_lock(cache_dir, "calendar")
        cache = _calendar_cache(cache_dir)
        assert cache is not None
        with GoogleSession(token_path, client) as session:
            scope = _calendar_scope_fingerprint(session._credential_snapshot, project, query)
            _bind_calendar_cache(cache, scope)
            calendar_records: list[dict[str, Any]] = []
            page_token: str | None = None
            seen_page_tokens: set[str] = set()
            while True:
                params = {"pageToken": page_token} if page_token else {}
                response = session.request(
                    "GET",
                    "https://www.googleapis.com/calendar/v3/users/me/calendarList",
                    params=params,
                )
                payload = json_payload(response)
                if not isinstance(payload, dict):
                    raise RuntimeError(
                        "Calendar listing is not an object; refusing partial snapshot"
                    )
                calendar_records.extend(
                    _google_records(payload.get("items"), "Calendar", strict=True)
                )
                raw_next_page_token = payload.get("nextPageToken")
                if raw_next_page_token is None:
                    break
                if isinstance(raw_next_page_token, str) and raw_next_page_token:
                    page_token = _fresh_page_token(
                        raw_next_page_token, seen_page_tokens, "Calendar listing"
                    )
                    continue
                raise RuntimeError(
                    "Calendar listing has invalid nextPageToken; refusing partial snapshot"
                )

            active_ids: set[str] = set()
            active_calendars: list[tuple[str, dict[str, Any]]] = []
            for calendar in calendar_records:
                calendar_id = str(calendar.get("id") or "").strip()
                if not calendar_id or calendar.get("deleted") or calendar.get("hidden"):
                    continue
                active_ids.add(calendar_id)
                active_calendars.append((calendar_id, calendar))

            # One source snapshot may span many calendars. Keep all event
            # mutations and cursor updates in one transaction so a later
            # calendar failure cannot advance an earlier calendar's token.
            cache.execute("BEGIN")
            try:
                for calendar_id, calendar in active_calendars:
                    sync_token = _cached_calendar_token(cache, calendar_id, scope)
                    # Google does not support combining a free-text query and
                    # syncToken, so filtered sources must request a fresh
                    # provider-filtered snapshot on every run.
                    if query:
                        sync_token = None
                    if not sync_token:
                        # A full listing replaces this calendar's cached set.
                        # The enclosing transaction restores it if any page or
                        # another calendar fails before the snapshot completes.
                        cache.execute("DELETE FROM events WHERE calendar_id=?", (calendar_id,))
                    try:
                        next_sync_token = _apply_calendar_pages(
                            session, cache, calendar_id, query, sync_token
                        )
                    except httpx.HTTPStatusError as error:
                        if not sync_token or error.response.status_code != 410:
                            raise
                        # Google invalidates tokens after history expiration or
                        # account changes. Rebuild this calendar atomically.
                        cache.execute("DELETE FROM events WHERE calendar_id=?", (calendar_id,))
                        next_sync_token = _apply_calendar_pages(
                            session, cache, calendar_id, query, None
                        )
                    # Convert and emit every cached row in one streamed pass.
                    # The tokens commit only after every calendar converted, so
                    # a malformed record never blesses a partial snapshot; a
                    # failed run's partial stream is discarded by the host.
                    yield from _iter_cached_calendar_documents(
                        cache, calendar_id, calendar, project
                    )
                    if next_sync_token and not query:
                        cache.execute(
                            "INSERT OR REPLACE INTO sync_tokens(calendar_id,scope,token) VALUES(?,?,?)",
                            (calendar_id, scope, next_sync_token),
                        )
                    else:
                        cache.execute("DELETE FROM sync_tokens WHERE calendar_id=?", (calendar_id,))

                if active_ids:
                    placeholders = ",".join("?" for _ in active_ids)
                    values = tuple(sorted(active_ids))
                    # nosemgrep: python.sqlalchemy.security.sqlalchemy-execute-raw-query.sqlalchemy-execute-raw-query -- sqlite3 cache: placeholders or fixed names only, no SQLAlchemy and values are bound
                    cache.execute(
                        f"DELETE FROM events WHERE calendar_id NOT IN ({placeholders})", values
                    )
                    # nosemgrep: python.sqlalchemy.security.sqlalchemy-execute-raw-query.sqlalchemy-execute-raw-query -- sqlite3 cache: placeholders or fixed names only, no SQLAlchemy and values are bound
                    cache.execute(
                        f"DELETE FROM sync_tokens WHERE calendar_id NOT IN ({placeholders})", values
                    )
                else:
                    cache.execute("DELETE FROM events")
                    cache.execute("DELETE FROM sync_tokens")
                cache.commit()
            except Exception:
                cache.rollback()
                raise
    finally:
        try:
            if cache is not None:
                cache.close()
        finally:
            if cache_lock is not None:
                cache_lock.close()


def fetch_calendar(
    token_path: Path,
    project: str,
    query: str = "",
    client: httpx.Client | None = None,
    max_documents: int | None = None,
    cache_dir: Path | None = None,
) -> Iterable[Document]:
    # Bounded validation is intentionally cache-free: it is a sample, not a
    # complete snapshot, and must never advance or invalidate a provider cursor.
    if cache_dir is not None and max_documents is None:
        yield from _fetch_calendar_cached(token_path, project, query, client, cache_dir)
        return
    yield from _fetch_calendar_uncached(token_path, project, query, client, max_documents)


def _drive_cache(cache_dir: Path | None) -> sqlite3.Connection | None:
    if cache_dir is None:
        return None
    # A scope rebind can hold a transaction across network I/O. A disk
    # rollback journal protects the previous cache if the process is killed.
    connection = _cache_dir.open_private_database(
        cache_dir / "drive.sqlite3", "Google", durable=True
    )
    connection.execute(
        "CREATE TABLE IF NOT EXISTS files("
        "id TEXT PRIMARY KEY,modified_time TEXT NOT NULL,body TEXT NOT NULL,"
        "original_chars INTEGER NOT NULL DEFAULT 0,truncated INTEGER NOT NULL DEFAULT 0,"
        "item TEXT NOT NULL DEFAULT '{}')"
    )
    # Existing installations have the original three-column cache. Add the
    # metadata columns in place so upgrading does not discard cached content.
    for column, definition in (
        ("original_chars", "INTEGER NOT NULL DEFAULT 0"),
        ("truncated", "INTEGER NOT NULL DEFAULT 0"),
        ("item", "TEXT NOT NULL DEFAULT '{}'"),
    ):
        try:
            # nosemgrep: python.lang.security.audit.formatted-sql-query.formatted-sql-query,python.sqlalchemy.security.sqlalchemy-execute-raw-query.sqlalchemy-execute-raw-query -- column and definition come from a fixed in-code migration table; sqlite3 cache: placeholders or fixed names only, no SQLAlchemy and values are bound
            connection.execute(f"ALTER TABLE files ADD COLUMN {column} {definition}")
        except sqlite3.OperationalError as error:
            if "duplicate column name" not in str(error).lower():
                raise
    connection.execute(
        "CREATE TABLE IF NOT EXISTS sync_state(scope TEXT PRIMARY KEY,page_token TEXT NOT NULL)"
    )
    if connection.execute("PRAGMA user_version").fetchone()[0] < DRIVE_CACHE_VERSION:
        # Version 0 stored Word text with a space inside words. Forget which
        # version of the file those bodies came from and list again, so only
        # the Word documents are downloaded once more.
        stale = connection.execute(
            "UPDATE files SET modified_time='' WHERE instr(item,?)", (DOCX_MIME_TYPE,)
        )
        if stale.rowcount > 0:
            connection.execute("UPDATE sync_state SET page_token=''")
        # nosemgrep: python.lang.security.audit.formatted-sql-query.formatted-sql-query,python.sqlalchemy.security.sqlalchemy-execute-raw-query.sqlalchemy-execute-raw-query -- PRAGMA takes no bound value; the version is an in-code integer
        connection.execute(f"PRAGMA user_version={DRIVE_CACHE_VERSION}")
        connection.commit()
    connection.execute("CREATE TEMP TABLE seen(id TEXT PRIMARY KEY)")
    return connection


def _drive_scope_fingerprint(
    token_bytes: bytes, project: str, query: str, permission_acl: bool = False
) -> str:
    """Bind a Drive cursor to session credentials and the exact source query.

    Turning permission ACLs on rebinds the cache, so every file is listed
    again with its sharing instead of keeping cached records without it.
    """

    digest = hashlib.sha256()
    digest.update(_google_cache_identity(token_bytes))
    digest.update(b"\0")
    digest.update(project.encode())
    digest.update(b"\0")
    digest.update(query.encode())
    if permission_acl:
        digest.update(b"\0permission-acl")
    return digest.hexdigest()


def _drive_fields(fields: str, collection: str, permission_acl: bool) -> str:
    """``fields`` with the file permissions added to ``collection(...)``."""
    if not permission_acl:
        return fields
    marker = f"{collection}("
    head, separator, tail = fields.partition(marker)
    assert separator, f"{collection} is not in the Drive fields"
    return f"{head}{marker}{DRIVE_PERMISSION_FIELDS},{tail}"


def _resolve_drive_permissions(session: GoogleSession, item: dict[str, Any]) -> None:
    """Make ``item["permissions"]`` the file's complete sharing list.

    A listing that already carried the list is kept. Otherwise the file's
    permissions are read page by page; when they cannot be read the list is
    left out, and the file maps to the restricted label.
    """
    if isinstance(item.get("permissions"), list):
        return
    file_id = str(item.get("id") or "").strip()
    item.pop("permissions", None)
    if not file_id:
        return
    permissions: list[Any] = []
    page_token: str | None = None
    seen_page_tokens: set[str] = set()
    try:
        while True:
            params = {
                "supportsAllDrives": "true",
                "pageSize": "100",
                "fields": DRIVE_PERMISSIONS_PAGE_FIELDS,
            }
            if page_token:
                params["pageToken"] = page_token
            response = session.request(
                "GET",
                f"https://www.googleapis.com/drive/v3/files/{quote(file_id, safe='')}/permissions",
                params=params,
            )
            payload = json_payload(response)
            if not isinstance(payload, dict) or not isinstance(payload.get("permissions"), list):
                raise ValueError("permission listing is not a list")
            permissions.extend(payload["permissions"])
            if len(permissions) > DRIVE_MAX_PERMISSIONS:
                raise ValueError("too many permissions")
            raw_next = payload.get("nextPageToken")
            if raw_next is None:
                break
            if not isinstance(raw_next, str) or not raw_next:
                raise ValueError("invalid nextPageToken")
            page_token = _fresh_page_token(raw_next, seen_page_tokens, "Drive permissions")
    except (httpx.HTTPError, RuntimeError, ValueError) as error:
        print(
            f"drive file permissions unavailable: id={file_id} error={type(error).__name__}; "
            "the file is restricted",
            file=sys.stderr,
        )
        return
    item["permissions"] = permissions


def drive_permission_acl(item: dict[str, Any]) -> tuple[str, ...]:
    """Map a Drive file's sharing to ACL labels, failing closed.

    Each permission that can read the file becomes one label:
    ``google-drive:user:<email>``, ``google-drive:group:<email>``,
    ``google-drive:domain:<domain>`` or ``google-drive:anyone``. Emails and
    domains are lower-cased. A principal sees the file when it holds one of
    them. A file without a readable permission list, or whose list maps to no
    label, gets ``google-drive:restricted`` instead of the empty (public) ACL.
    """
    permissions = item.get("permissions")
    if not isinstance(permissions, list):
        return (DRIVE_RESTRICTED_ACL,)
    labels: set[str] = set()
    for permission in permissions[:DRIVE_MAX_PERMISSIONS]:
        if not isinstance(permission, dict) or permission.get("deleted") is True:
            continue
        if permission.get("role") not in DRIVE_READ_ROLES:
            continue
        kind = permission.get("type")
        if kind in {"user", "group"}:
            email = permission.get("emailAddress")
            if isinstance(email, str) and "@" in email.strip():
                labels.add(f"{DRIVE_ACL_PREFIX}{kind}:{email.strip().lower()}")
        elif kind == "domain":
            domain = permission.get("domain")
            if isinstance(domain, str) and domain.strip():
                labels.add(f"{DRIVE_ACL_PREFIX}domain:{domain.strip().lower()}")
        elif kind == "anyone":
            labels.add(f"{DRIVE_ACL_PREFIX}anyone")
    return tuple(sorted(labels)) or (DRIVE_RESTRICTED_ACL,)


def _drive_cached_page_token(cache: sqlite3.Connection, scope: str) -> str | None:
    row = cache.execute("SELECT scope,page_token FROM sync_state LIMIT 1").fetchone()
    if row is None or str(row[0]) != scope:
        _drive_reset_cache(cache, scope)
        return None
    token = str(row[1]).strip()
    return token or None


def _drive_reset_cache(cache: sqlite3.Connection, scope: str, *, commit: bool = True) -> None:
    cache.execute("DELETE FROM files")
    cache.execute("DELETE FROM sync_state")
    cache.execute("DELETE FROM seen")
    cache.execute("INSERT INTO sync_state(scope,page_token) VALUES(?, '')", (scope,))
    if commit:
        cache.commit()


def _drive_start_page_token(session: GoogleSession) -> str | None:
    response = session.request(
        "GET",
        "https://www.googleapis.com/drive/v3/changes/startPageToken",
        params={"supportsAllDrives": "true"},
    )
    try:
        payload = json_payload(response)
    except RuntimeError:
        # A provider that does not expose the changes endpoint can still be
        # synchronized safely with a complete files listing. Do not create a
        # cursor in that case; the next strict run will retry discovery.
        print(
            "Drive changes cursor unavailable; using a complete listing",
            file=sys.stderr,
        )
        return None
    if not isinstance(payload, dict):
        print(
            "Drive start page token unavailable; using a complete listing",
            file=sys.stderr,
        )
        return None
    token = payload.get("startPageToken")
    if not isinstance(token, str) or not token.strip():
        print(
            "Drive start page token unavailable; using a complete listing",
            file=sys.stderr,
        )
        return None
    return token.strip()


def _drive_item_json(item: dict[str, Any]) -> str:
    return json.dumps(item, separators=(",", ":"), sort_keys=True)


def _drive_cache_values(
    file_id: str, modified_time: str, body: str, item: dict[str, Any]
) -> tuple[str, str, str, int, int, str]:
    return (
        file_id,
        modified_time,
        body,
        (
            UNKNOWN_CONTENT_CHARS
            if getattr(body, "original_chars", len(body)) is None
            else getattr(body, "original_chars", len(body))
        ),
        int(bool(getattr(body, "truncated", False))),
        _drive_item_json(item),
    )


def _drive_document(
    item: dict[str, Any],
    body: str,
    project: str,
    max_content_chars: int,
    *,
    content_stale: bool = False,
    permission_acl: bool = False,
) -> Document:
    file_id = str(item.get("id") or "").strip()
    if not file_id:
        raise RuntimeError("Drive cached file has no id")
    if not body or body.isspace():
        body = _DriveContent(DRIVE_NO_TEXT_MARKER, None, True)
    try:
        updated_at = _timestamp(item.get("modifiedTime"))
    except (TypeError, ValueError, OverflowError, OSError) as error:
        raise RuntimeError(f"Drive file has invalid modifiedTime: id={file_id}") from error
    content, content_truncated = _bounded_content(body, max_content_chars)
    return Document(
        source="google-drive",
        source_id=file_id,
        title=str(item.get("name") or "Untitled Drive file"),
        content=content,
        uri=item.get("webViewLink"),
        updated_at=updated_at,
        project=project,
        acl=drive_permission_acl(item) if permission_acl else (),
        metadata={
            "mime_type": item.get("mimeType"),
            "owners": _drive_owner_names(item),
            "content_stale": content_stale,
            "content_truncated": content_truncated or bool(getattr(body, "truncated", False)),
            "content_unavailable": _drive_content_unavailable(body),
            "content_original_chars": getattr(body, "original_chars", len(body)),
        },
    )


def _drive_owner_names(item: dict[str, Any]) -> list[Any]:
    # ``owners`` is metadata only. A null or non-list value used to raise
    # TypeError while building the Document and abort the whole snapshot.
    owners = item.get("owners")
    if not isinstance(owners, list):
        return []
    return [
        owner.get("displayName")
        for owner in owners
        if isinstance(owner, dict) and owner.get("displayName")
    ]


def _drive_content_unavailable(body: str) -> bool:
    # ``in`` searches a ``_DriveContent`` directly; ``str(body)`` made a full
    # copy of the body for each of the three markers.
    return any(marker in body for marker in _DRIVE_UNAVAILABLE_MARKERS)


def _iter_cached_drive_documents(
    cache: sqlite3.Connection,
    project: str,
    max_content_chars: int,
    permission_acl: bool = False,
) -> Iterable[Document]:
    rows = cache.execute("SELECT id,body,original_chars,truncated,item FROM files ORDER BY id")
    for file_id, body, original_chars, truncated, item_body in rows:
        try:
            item = json.loads(str(item_body))
            if not isinstance(item, dict) or str(item.get("id") or "").strip() != str(file_id):
                raise ValueError("cached id mismatch")
            content = _cached_drive_body(body, original_chars, truncated)
            yield _drive_document(
                item, content, project, max_content_chars, permission_acl=permission_acl
            )
        except (AttributeError, TypeError, ValueError, KeyError, json.JSONDecodeError) as error:
            raise RuntimeError(f"Drive cached file conversion failed: id={file_id}") from error


def _fetch_drive_changes_delta(
    session: GoogleSession,
    cache: sqlite3.Connection,
    project: str,
    scope: str,
    page_token: str,
    max_content_chars: int,
    permission_acl: bool = False,
) -> Iterable[Document]:
    changed: dict[str, dict[str, Any]] = {}
    removed: set[str] = set()
    next_page_token: str | None = page_token
    seen_page_tokens: set[str] = set()
    new_start_page_token: str | None = None
    while next_page_token is not None:
        try:
            response = session.request(
                "GET",
                "https://www.googleapis.com/drive/v3/changes",
                params={
                    "pageToken": next_page_token,
                    "includeRemoved": "true",
                    "supportsAllDrives": "true",
                    "includeItemsFromAllDrives": "true",
                    "fields": _drive_fields(DRIVE_CHANGES_FIELDS, "file", permission_acl),
                },
            )
        except httpx.HTTPStatusError as error:
            if error.response.status_code in {400, 404, 410}:
                raise _DriveChangesExpired from error
            raise
        payload = json_payload(response)
        if not isinstance(payload, dict):
            raise RuntimeError("Drive changes listing is not an object; refusing partial snapshot")
        raw_changes = payload.get("changes")
        if raw_changes is None:
            raise RuntimeError("Drive change list is missing; refusing partial snapshot")
        if not isinstance(raw_changes, list):
            raise RuntimeError("Drive change list is not a list; refusing partial snapshot")
        changes: list[dict[str, Any]] = []
        for index, change in enumerate(raw_changes):
            if not isinstance(change, dict):
                raise RuntimeError(
                    f"Drive change record={index} is not an object; refusing partial snapshot"
                )
            changes.append(change)
        for index, change in enumerate(changes):
            raw_file_id = change.get("fileId")
            if not isinstance(raw_file_id, str) or not raw_file_id.strip():
                raise RuntimeError(f"Drive change record={index} has invalid fileId")
            file_id = raw_file_id.strip()
            removed_flag = change.get("removed", False)
            if not isinstance(removed_flag, bool):
                raise RuntimeError(f"Drive change record={index} has invalid removed flag")
            if removed_flag:
                changed.pop(file_id, None)
                removed.add(file_id)
                continue
            item = change.get("file")
            if not isinstance(item, dict):
                raise RuntimeError(f"Drive change record={index} is missing file metadata")
            item_id = item.get("id")
            if not isinstance(item_id, str) or item_id.strip() != file_id:
                raise RuntimeError(f"Drive change record={index} has mismatched file id")
            trashed = item.get("trashed", False)
            if not isinstance(trashed, bool):
                raise RuntimeError(f"Drive change record={index} has invalid trashed flag")
            if trashed or _is_drive_container(item):
                changed.pop(file_id, None)
                removed.add(file_id)
                continue
            removed.discard(file_id)
            changed[file_id] = item

        raw_next_page_token = payload.get("nextPageToken")
        if raw_next_page_token is None:
            raw_new_start_page_token = payload.get("newStartPageToken")
            if (
                not isinstance(raw_new_start_page_token, str)
                or not raw_new_start_page_token.strip()
            ):
                raise RuntimeError("Drive changes listing has no newStartPageToken")
            new_start_page_token = raw_new_start_page_token.strip()
            next_page_token = None
        elif isinstance(raw_next_page_token, str) and raw_next_page_token.strip():
            next_page_token = _fresh_page_token(
                raw_next_page_token.strip(), seen_page_tokens, "Drive changes listing"
            )
        else:
            raise RuntimeError("Drive changes listing has invalid nextPageToken")

    updates: dict[str, tuple[dict[str, Any], str]] = {}
    stale_items: dict[str, dict[str, Any]] = {}
    content_deferred = False
    if permission_acl:
        # A sharing change arrives as a change to the file, so the new
        # permissions apply within this sync.
        for item in changed.values():
            _resolve_drive_permissions(session, item)
    if changed:
        changed_ids = sorted(changed)
        changed_items = [changed[file_id] for file_id in changed_ids]
        with ThreadPoolExecutor(
            max_workers=min(DRIVE_CONTENT_CONCURRENCY, len(changed)),
            thread_name_prefix="cortana-drive-changes",
        ) as pool:
            fetched = pool.map(
                lambda item: _safe_drive_content(session, item),
                changed_items,
            )
            for file_id, item, (body, error_name) in zip(
                changed_ids, changed_items, fetched, strict=True
            ):
                if error_name is not None:
                    stale = _cached_drive_content(cache, file_id)
                    content_deferred = True
                    if stale is not None:
                        # Keep the cached row and its modified time untouched:
                        # the stale body stays indexed under the version it
                        # came from while the next run retries the fetch.
                        print(
                            "drive changed file content unavailable: "
                            f"id={file_id} error={error_name} using_stale_cache=True",
                            file=sys.stderr,
                        )
                        stale_items[file_id] = item
                        continue
                    raise RuntimeError(
                        f"Drive file content unavailable: id={file_id} "
                        f"error={error_name}; refusing incomplete snapshot"
                    )
                updates[file_id] = (item, body)

    cache.execute("BEGIN")
    try:
        for file_id in removed:
            cache.execute("DELETE FROM files WHERE id=?", (file_id,))
        for file_id, (item, body) in updates.items():
            modified_time = _drive_modified_time(item, file_id, strict=True)
            assert modified_time is not None
            cache.execute(
                "INSERT OR REPLACE INTO files("
                "id,modified_time,body,original_chars,truncated,item) VALUES(?,?,?,?,?,?)",
                _drive_cache_values(file_id, modified_time, body, item),
            )
        if permission_acl:
            # The old text stays, but not for people who lost access to it.
            for file_id, item in stale_items.items():
                _update_cached_drive_permissions(cache, file_id, item)
        assert new_start_page_token is not None
        if not content_deferred:
            cache.execute("DELETE FROM sync_state")
            cache.execute(
                "INSERT INTO sync_state(scope,page_token) VALUES(?,?)",
                (scope, new_start_page_token),
            )
        # Convert and emit every cached record in one streamed pass, so a large
        # cache never becomes a second in-memory corpus. The new cursor
        # commits only after every record converted; a failed run's partial
        # stream is discarded by the host.
        yield from _iter_cached_drive_documents(cache, project, max_content_chars, permission_acl)
        cache.commit()
    except Exception:
        cache.rollback()
        raise


def _update_cached_drive_permissions(
    cache: sqlite3.Connection, file_id: str, item: dict[str, Any]
) -> None:
    """Give the cached file the sharing in ``item``; without any it is restricted."""
    row = cache.execute("SELECT item FROM files WHERE id=?", (file_id,)).fetchone()
    cached = json.loads(str(row[0]))
    cached.pop("permissions", None)
    if "permissions" in item:
        cached["permissions"] = item["permissions"]
    cache.execute("UPDATE files SET item=? WHERE id=?", (_drive_item_json(cached), file_id))


def _private_cache(path: Path) -> sqlite3.Connection:
    return _cache_dir.open_private_database(path, "Google")


def _cached_drive_content(
    cache: sqlite3.Connection | None, file_id: str, modified_time: str | None = None
) -> str | None:
    """Return the cached body, limited to ``modified_time`` when it is given.

    Without a modified time this returns a stale body to fall back on when a
    fresh download fails.
    """
    if cache is None:
        return None
    if modified_time is None:
        row = cache.execute(
            "SELECT body,original_chars,truncated FROM files WHERE id=?", (file_id,)
        ).fetchone()
    else:
        row = cache.execute(
            "SELECT body,original_chars,truncated FROM files WHERE id=? AND modified_time=?",
            (file_id, modified_time),
        ).fetchone()
    return None if row is None else _cached_drive_body(row[0], row[1], row[2])


def _cached_drive_version(
    cache: sqlite3.Connection | None, file_id: str, modified_time: str
) -> tuple[_DriveContent, str] | None:
    """Return the cached body for this file version and its stored item JSON."""
    if cache is None:
        return None
    row = cache.execute(
        "SELECT body,original_chars,truncated,item FROM files WHERE id=? AND modified_time=?",
        (file_id, modified_time),
    ).fetchone()
    return None if row is None else (_cached_drive_body(row[0], row[1], row[2]), str(row[3]))


def _cached_drive_body(body: Any, original_chars: Any, truncated: Any) -> _DriveContent:
    text = str(body)
    stored_chars = int(original_chars or 0)
    original = None if stored_chars == UNKNOWN_CONTENT_CHARS else (stored_chars or len(text))
    return _DriveContent(text, original, bool(truncated))


def _cached_gmail_message(
    cache: sqlite3.Connection | None, message_id: str
) -> dict[str, Any] | None:
    if cache is None:
        return None
    row = cache.execute("SELECT body FROM messages WHERE id=?", (message_id,)).fetchone()
    if row is None:
        return None
    try:
        message = json.loads(str(row[0]))
    except json.JSONDecodeError:
        _warn_skipped_record("Cached Gmail message", message_id, "invalid cached JSON")
        return None
    if not isinstance(message, dict) or not str(message.get("id") or "").strip():
        _warn_skipped_record("Cached Gmail message", message_id, "missing id")
        return None
    message["id"] = str(message["id"]).strip()
    return message


def _fetch_calendar_uncached(
    token_path: Path,
    project: str,
    query: str = "",
    client: httpx.Client | None = None,
    max_documents: int | None = None,
) -> Iterable[Document]:
    strict = max_documents is None
    with GoogleSession(token_path, client) as session:
        calendar_records: list[dict[str, Any]] = []
        calendar_page_token: str | None = None
        seen_page_tokens: set[str] = set()
        while True:
            calendar_params: dict[str, Any] = {}
            if calendar_page_token:
                calendar_params["pageToken"] = calendar_page_token
            response = session.request(
                "GET",
                "https://www.googleapis.com/calendar/v3/users/me/calendarList",
                params=calendar_params,
            )
            calendars = json_payload(response)
            if not isinstance(calendars, dict):
                if strict:
                    raise RuntimeError(
                        "Calendar listing is not an object; refusing partial snapshot"
                    )
                print(
                    "Calendar listing skipped: provider returned a non-object value",
                    file=sys.stderr,
                )
                break
            calendar_records.extend(
                _google_records(calendars.get("items"), "Calendar", strict=strict)
            )
            raw_next_page_token = calendars.get("nextPageToken")
            if raw_next_page_token is None:
                break
            if isinstance(raw_next_page_token, str) and raw_next_page_token:
                calendar_page_token = _fresh_page_token(
                    raw_next_page_token, seen_page_tokens, "Calendar listing"
                )
                continue
            if strict:
                raise RuntimeError(
                    "Calendar listing has invalid nextPageToken; refusing partial snapshot"
                )
            print(
                "Calendar listing skipped: nextPageToken is not a non-empty string",
                file=sys.stderr,
            )
            break
        emitted = 0
        for calendar in calendar_records:
            calendar_id = str(calendar.get("id") or "")
            if not calendar_id or calendar.get("deleted") or calendar.get("hidden"):
                continue
            encoded_calendar_id = quote(calendar_id, safe="")
            recurring_series: dict[str, dict[str, Any]] = {}
            page_token: str | None = None
            seen_event_page_tokens: set[str] = set()
            cutoff = (dt.datetime.now(dt.UTC) - dt.timedelta(days=365 * 5)).isoformat()
            while True:
                params: dict[str, Any] = {
                    "singleEvents": "true",
                    "orderBy": "startTime",
                    "timeMin": cutoff,
                    "maxResults": min(2500, max_documents or 2500),
                }
                if query:
                    params["q"] = query
                if page_token:
                    params["pageToken"] = page_token
                response = session.request(
                    "GET",
                    f"https://www.googleapis.com/calendar/v3/calendars/{encoded_calendar_id}/events",
                    params=params,
                )
                payload = json_payload(response)
                if not isinstance(payload, dict):
                    if strict:
                        raise RuntimeError(
                            "Calendar events are not an object; refusing partial snapshot"
                        )
                    print(
                        "Calendar events skipped: provider returned a non-object value",
                        file=sys.stderr,
                    )
                    break
                events = _google_records(payload.get("items"), "Calendar event", strict=strict)
                for event in events:
                    if event.get("status") == "cancelled":
                        continue
                    recurring_id = str(event.get("recurringEventId") or "")
                    if recurring_id:
                        try:
                            _add_calendar_occurrence(recurring_series, recurring_id, event)
                        except (AttributeError, TypeError, ValueError, KeyError) as error:
                            if strict:
                                raise RuntimeError(
                                    f"Calendar event conversion failed: id={event.get('id')}"
                                ) from error
                            _warn_skipped_record("Calendar event", event.get("id"), error)
                    else:
                        try:
                            yield _calendar_document(event, calendar, project)
                            emitted += 1
                            if max_documents is not None and emitted >= max_documents:
                                return
                        except (AttributeError, TypeError, ValueError, KeyError) as error:
                            if strict:
                                raise RuntimeError(
                                    f"Calendar event conversion failed: id={event.get('id')}"
                                ) from error
                            _warn_skipped_record("Calendar event", event.get("id"), error)
                raw_next_page_token = payload.get("nextPageToken")
                if raw_next_page_token is None:
                    break
                if isinstance(raw_next_page_token, str) and raw_next_page_token:
                    page_token = _fresh_page_token(
                        raw_next_page_token, seen_event_page_tokens, "Calendar events"
                    )
                    continue
                if strict:
                    raise RuntimeError(
                        "Calendar events have invalid nextPageToken; refusing partial snapshot"
                    )
                print(
                    "Calendar events skipped: nextPageToken is not a non-empty string",
                    file=sys.stderr,
                )
                break
            for recurring_id, series in recurring_series.items():
                yield _calendar_series_document(recurring_id, series, calendar, project)
                emitted += 1
                if max_documents is not None and emitted >= max_documents:
                    return


def _calendar_document(event: dict[str, Any], calendar: dict[str, Any], project: str) -> Document:
    start = event.get("start", {}).get("dateTime") or event.get("start", {}).get("date") or ""
    end = event.get("end", {}).get("dateTime") or event.get("end", {}).get("date") or ""
    attendees = [
        str(attendee.get("email") or attendee.get("displayName") or "")
        for attendee in event.get("attendees", [])
        if attendee.get("email") or attendee.get("displayName")
    ]
    content = "\n".join(
        part
        for part in [
            f"Calendar: {calendar.get('summary') or calendar.get('id') or ''}",
            f"Start: {start}",
            f"End: {end}",
            f"Location: {event.get('location') or ''}",
            f"Organizer: {event.get('organizer', {}).get('email') or ''}",
            f"Attendees: {', '.join(attendees)}",
            "",
            str(event.get("description") or ""),
        ]
        if part
    ).strip()
    calendar_id = str(calendar.get("id") or "primary")
    return Document(
        source="google-calendar",
        source_id=f"{calendar_id}:{event['id']}",
        title=str(event.get("summary") or "(untitled event)"),
        content=content,
        uri=event.get("htmlLink"),
        updated_at=_timestamp(event.get("updated") or start),
        project=project,
        metadata={
            "calendar_id": calendar_id,
            "calendar": calendar.get("summary"),
            "attendees": attendees,
            "status": event.get("status"),
            "recurring_event_id": event.get("recurringEventId"),
        },
    )


def _add_calendar_occurrence(
    series: dict[str, dict[str, Any]],
    recurring_id: str,
    event: dict[str, Any],
) -> None:
    start = str(event.get("start", {}).get("dateTime") or event.get("start", {}).get("date") or "")
    updated_at = _timestamp(event.get("updated") or start)
    attendees = {
        str(attendee.get("email") or attendee.get("displayName") or "")
        for attendee in event.get("attendees", [])
        if attendee.get("email") or attendee.get("displayName")
    }
    current = series.get(recurring_id)
    if current is None:
        series[recurring_id] = {
            "event": event,
            "count": 1,
            "first_start": start,
            "last_start": start,
            "updated_at": updated_at,
            "attendees": attendees,
        }
        return
    current["count"] += 1
    if start and (not current["first_start"] or start < current["first_start"]):
        current["first_start"] = start
    if start > current["last_start"]:
        current["last_start"] = start
        current["event"] = event
    if updated_at > current["updated_at"]:
        current["updated_at"] = updated_at
    current["attendees"].update(attendees)


def _calendar_series_document(
    recurring_id: str,
    series: dict[str, Any],
    calendar: dict[str, Any],
    project: str,
) -> Document:
    event = series["event"]
    calendar_id = str(calendar.get("id") or "primary")
    attendees = sorted(series["attendees"])
    content = "\n".join(
        part
        for part in [
            f"Calendar: {calendar.get('summary') or calendar_id}",
            (
                f"Recurring series: {series['count']} occurrences from "
                f"{series['first_start']} through {series['last_start']}"
            ),
            f"Location: {event.get('location') or ''}",
            f"Organizer: {event.get('organizer', {}).get('email') or ''}",
            f"Attendees: {', '.join(attendees)}",
            "",
            str(event.get("description") or ""),
        ]
        if part
    ).strip()
    return Document(
        source="google-calendar",
        source_id=f"{calendar_id}:recurring:{recurring_id}",
        title=str(event.get("summary") or "(untitled recurring event)"),
        content=content,
        uri=event.get("htmlLink"),
        updated_at=series["updated_at"],
        project=project,
        metadata={
            "calendar_id": calendar_id,
            "calendar": calendar.get("summary"),
            "attendees": attendees,
            "status": event.get("status"),
            "recurring_event_id": recurring_id,
            "occurrence_count": series["count"],
            "first_start": series["first_start"],
            "last_start": series["last_start"],
        },
    )


def _drive_content(session: GoogleSession, item: dict[str, Any]) -> str:
    file_id = item["id"]
    mime_type = str(item.get("mimeType") or "")
    if mime_type in GOOGLE_EXPORTS:
        export_mime, _extension = GOOGLE_EXPORTS[mime_type]
        return _stream_drive_text(
            session,
            f"https://www.googleapis.com/drive/v3/files/{file_id}/export",
            params={"mimeType": export_mime},
        )
    if mime_type in TEXT_MIME_TYPES or mime_type.startswith("text/"):
        return _stream_drive_text(
            session,
            f"https://www.googleapis.com/drive/v3/files/{file_id}",
            params={"alt": "media"},
            mime_type=mime_type,
        )
    if mime_type == "application/pdf":
        # Drive exposes the byte size in the metadata listing. Reject an
        # oversized PDF before opening a streaming response so a strict
        # validation fails quickly instead of spending the whole source
        # deadline downloading a document that the parser must reject anyway.
        declared_size = item.get("size")
        if declared_size is not None:
            try:
                if int(declared_size) > MAX_DRIVE_PDF_BYTES:
                    raise _DriveContentUnreadable(
                        f"Drive PDF exceeds the {MAX_DRIVE_PDF_BYTES} byte safety limit"
                    )
            except (TypeError, ValueError) as error:
                raise RuntimeError(f"Drive PDF has invalid declared size: id={file_id}") from error
        try:
            from pypdf import PdfReader  # type: ignore[import-not-found,unused-ignore]
        except ImportError as error:
            raise RuntimeError("PDF ingestion requires `uv sync --extra ingestion`") from error
        with tempfile.NamedTemporaryFile(prefix="cortana-drive-", suffix=".pdf") as output:
            total_bytes = 0
            with session.stream(
                "GET",
                f"https://www.googleapis.com/drive/v3/files/{file_id}",
                params={"alt": "media"},
            ) as response:
                for chunk in response.iter_bytes():
                    total_bytes += len(chunk)
                    if total_bytes > MAX_DRIVE_PDF_BYTES:
                        raise _DriveContentUnreadable(
                            f"Drive PDF exceeds the {MAX_DRIVE_PDF_BYTES} byte safety limit"
                        )
                    output.write(chunk)
            output.flush()
            try:
                output.seek(0)
                return _extract_pdf_text(
                    PdfReader(output.file, strict=False),
                    deadline=time.monotonic() + DRIVE_PDF_EXTRACTION_SECONDS,
                )
            except _DrivePdfExtractionTimeout:
                # A timeout is transient, unlike a successfully extracted
                # empty or unsupported document. Do not replace indexed text.
                raise
            except Exception as error:
                # The download is complete, so the file itself is damaged or
                # needs a password. pypdf reports damage with many types.
                raise _DriveContentUnreadable(
                    f"Drive PDF could not be parsed: id={file_id}"
                ) from error
    if mime_type == DOCX_MIME_TYPE:
        import zipfile  # Word-only; see _extract_docx_text.

        with tempfile.NamedTemporaryFile(prefix="cortana-drive-", suffix=".docx") as output:
            total_bytes = 0
            with session.stream(
                "GET",
                f"https://www.googleapis.com/drive/v3/files/{file_id}",
                params={"alt": "media"},
            ) as response:
                for chunk in response.iter_bytes():
                    total_bytes += len(chunk)
                    if total_bytes > MAX_DRIVE_PDF_BYTES:
                        raise _DriveContentUnreadable(
                            f"Drive Word document exceeds {MAX_DRIVE_PDF_BYTES} bytes"
                        )
                    output.write(chunk)
            output.flush()
            output.seek(0)
            try:
                return _extract_docx_text(output.file)
            except zipfile.BadZipFile as error:
                raise _DriveContentUnreadable(
                    f"Drive Word document is not a valid DOCX: id={file_id}"
                ) from error
            except Exception as error:
                raise _DriveContentUnreadable(
                    f"Drive Word document could not be parsed: id={file_id}"
                ) from error
    return ""


def _stream_drive_text(
    session: GoogleSession,
    url: str,
    *,
    params: dict[str, str],
    mime_type: str | None = None,
) -> _DriveContent:
    accumulator = _BoundedTextAccumulator(MAX_DRIVE_STREAM_CHARS)
    with session.stream("GET", url, params=params) as response:
        for text in _iter_drive_text(response):
            accumulator.append(text)
    if mime_type is None:
        return accumulator.finish()
    cleaned = _plain_text(accumulator.text(), mime_type)
    return _DriveContent(cleaned, accumulator.total_chars, accumulator.truncated)


def _iter_drive_text(response: httpx.Response) -> Iterator[str]:
    """Decode a text download, letting a byte order mark choose the encoding.

    Google starts exported text with one, and Windows programs save UTF-16.
    Drive names no charset for either.
    """
    chunks = response.iter_bytes()
    head = b""
    for chunk in chunks:
        head += chunk
        if len(head) >= len(codecs.BOM_UTF8):
            break
    if head.startswith(codecs.BOM_UTF8):
        encoding = "utf-8-sig"
    elif head.startswith((codecs.BOM_UTF16_LE, codecs.BOM_UTF16_BE)):
        encoding = "utf-16"
    else:
        encoding = response.encoding or "utf-8"
    decoder = codecs.getincrementaldecoder(encoding)(errors="replace")
    yield decoder.decode(head)
    for chunk in chunks:
        yield decoder.decode(chunk)
    yield decoder.decode(b"", final=True)


def _safe_drive_content(session: GoogleSession, item: dict[str, Any]) -> tuple[str, str | None]:
    """The file's text and, when it may be readable later, the error's name.

    A file that can never be read gets the no-text marker, like an image, so
    one such file does not keep the rest of the Drive from syncing.
    """
    try:
        try:
            return _drive_content(session, item), None
        except _TRANSIENT_TRANSPORT_ERRORS:
            # Opening a download is retried by the session; a connection lost
            # while the body arrives needs the whole file again.
            return _drive_content(session, item), None
    except _DriveContentUnreadable as error:
        reason = str(error)
    except httpx.HTTPStatusError as error:
        reasons = DRIVE_PERMANENT_403_REASONS & (
            _google_error_reasons(error.response) if error.response.status_code == 403 else set()
        )
        if not reasons:
            return "", type(error).__name__
        reason = ", ".join(sorted(reasons))
    except Exception as error:
        return "", type(error).__name__
    print(
        f"drive file content unreadable: id={item.get('id')} reason={reason}",
        file=sys.stderr,
    )
    return _DriveContent(DRIVE_NO_TEXT_MARKER, None, True), None


def _check_pdf_deadline(deadline: float | None) -> None:
    if deadline is not None and time.monotonic() >= deadline:
        raise _DrivePdfExtractionTimeout("Drive PDF text extraction exceeded its time budget")


def _pdf_page_text(page: Any) -> str:
    text = page.extract_text() or ""
    return f"{text}\n\n" if text else ""


def _extract_pdf_text(reader: Any, *, deadline: float | None = None) -> _DriveContent:
    """Extract bounded PDF text without letting huge page trees monopolize a run."""

    _check_pdf_deadline(deadline)
    pages = reader.pages
    _check_pdf_deadline(deadline)
    page_count = len(pages)
    if page_count <= MAX_DRIVE_FULL_PDF_PAGES:
        accumulator = _BoundedTextAccumulator(MAX_DRIVE_STREAM_CHARS)
        for page in pages:
            _check_pdf_deadline(deadline)
            accumulator.append(page.extract_text() or "")
            _check_pdf_deadline(deadline)
            accumulator.append("\n\n")
            if accumulator.total_chars > MAX_DRIVE_STREAM_CHARS:
                # Parsing later pages cannot improve the bounded payload. Keep
                # the already-collected sample, mark its original length as
                # unknown, and avoid turning one text-heavy PDF into a
                # source-wide timeout.
                available = max(0, MAX_DRIVE_STREAM_CHARS - len(PDF_EARLY_STOP_MARKER))
                prefix = accumulator.text()[:available]
                return _DriveContent(
                    f"{prefix}{PDF_EARLY_STOP_MARKER}"[:MAX_DRIVE_STREAM_CHARS],
                    None,
                    truncated=True,
                )
        text = accumulator.text().strip()
        if not text:
            return _DriveContent(PDF_NO_TEXT_MARKER, None, truncated=True)
        return _DriveContent(text, accumulator.total_chars, accumulator.truncated)

    sample_limit = MAX_DRIVE_STREAM_CHARS - len(PDF_SAMPLE_MARKER)
    head_limit = sample_limit // 2
    tail_limit = sample_limit - head_limit

    sample_page_count = min(MAX_DRIVE_SAMPLE_PAGES // 2, page_count)

    head_parts: list[str] = []
    head_chars = 0
    for index in range(sample_page_count):
        _check_pdf_deadline(deadline)
        if head_chars >= head_limit:
            break
        text = _pdf_page_text(pages[index])
        _check_pdf_deadline(deadline)
        remaining = head_limit - head_chars
        chunk = text[:remaining]
        if chunk:
            head_parts.append(chunk)
            head_chars += len(chunk)

    tail_parts_reversed: list[str] = []
    tail_chars = 0
    for index in range(page_count - 1, page_count - sample_page_count - 1, -1):
        _check_pdf_deadline(deadline)
        if tail_chars >= tail_limit:
            break
        text = _pdf_page_text(pages[index])
        _check_pdf_deadline(deadline)
        remaining = tail_limit - tail_chars
        chunk = text[-remaining:]
        if chunk:
            tail_parts_reversed.append(chunk)
            tail_chars += len(chunk)

    head = "".join(head_parts)
    tail = "".join(reversed(tail_parts_reversed))
    if not head and not tail:
        return _DriveContent(PDF_NO_TEXT_MARKER, None, truncated=True)
    sampled = f"{head}{PDF_SAMPLE_MARKER}{tail}".strip()
    # The omitted middle is intentionally not parsed, so an exact character
    # count is unavailable. Persist an explicit sentinel rather than claiming
    # that the retained head/tail sample is the complete document.
    return _DriveContent(sampled, None, truncated=True)


def _extract_docx_text(source: str | Path | IO[bytes]) -> _DriveContent:
    """Extract bounded Word text from a path or open handle without trusting ZIP sizes."""
    # Imported here: only Word documents need them, and they add ~6 ms to
    # every connector process start (Calendar and Gmail never use them).
    import xml.etree.ElementTree as ET
    import zipfile

    with zipfile.ZipFile(source) as archive:
        members = archive.infolist()
        total_uncompressed = 0
        for member in members:
            name = member.filename.replace("\\", "/")
            if name.startswith("/") or ".." in name.split("/"):
                raise RuntimeError("Drive Word document contains an unsafe ZIP member")
            if member.file_size > MAX_DRIVE_ZIP_UNCOMPRESSED_BYTES:
                raise RuntimeError("Drive Word document contains an oversized ZIP member")
            total_uncompressed += member.file_size
            if total_uncompressed > MAX_DRIVE_ZIP_UNCOMPRESSED_BYTES:
                raise RuntimeError("Drive Word document exceeds the uncompressed safety limit")

        try:
            document = archive.open("word/document.xml")
        except KeyError as error:
            raise RuntimeError("Drive Word document is missing word/document.xml") from error

        accumulator = _BoundedTextAccumulator(MAX_DRIVE_STREAM_CHARS)
        with document:
            for _event, element in ET.iterparse(document, events=("end",)):
                # A run often ends in the middle of a word, so run texts are
                # joined as they are; Word stores the real spaces in them.
                if element.tag.endswith("}t") and element.text:
                    accumulator.append(element.text)
                elif element.tag.endswith("}tab") and not element.attrib:
                    # With attributes this is a tab stop definition.
                    accumulator.append("\t")
                elif element.tag.endswith(("}br", "}cr")):
                    accumulator.append("\n")
                elif element.tag.endswith("}p"):
                    accumulator.append("\n\n")
                element.clear()

        text = accumulator.text().strip()
        if not text:
            return _DriveContent(DOCX_NO_TEXT_MARKER, None, truncated=True)
        return _DriveContent(text, accumulator.total_chars, accumulator.truncated)


def _bounded_content(value: str, max_chars: int) -> tuple[str, bool]:
    if len(value) <= max_chars:
        return value, False
    marker = f"\n\n[Cortana omitted {len(value) - max_chars:,} middle characters]\n\n"
    available = max_chars - len(marker)
    if available <= 0:
        return value[:max_chars], True
    head = available // 2
    tail = available - head
    return f"{value[:head]}{marker}{value[-tail:]}", True


def _gmail_document(message: dict[str, Any], project: str) -> Document:
    payload = message.get("payload", {})
    if not isinstance(payload, dict):
        payload = {}
    headers = {
        str(item.get("name", "")).lower(): str(item.get("value", ""))
        for item in payload.get("headers", [])
        if isinstance(item, dict) and item.get("name")
    }
    body = _gmail_parts(payload)
    sent_at = _gmail_sent_at(message, headers.get("date"))
    participants = [headers.get(name, "") for name in ("from", "to", "cc") if headers.get(name)]
    content = "\n".join(
        part
        for part in [
            f"From: {headers.get('from', '')}",
            f"To: {headers.get('to', '')}",
            f"Subject: {headers.get('subject', '')}",
            "",
            body or str(message.get("snippet") or ""),
        ]
        if part or part == ""
    )
    thread_id = str(message.get("threadId") or "")
    return Document(
        source="gmail",
        source_id=str(message["id"]),
        title=headers.get("subject") or "(no subject)",
        content=content.strip(),
        uri=f"https://mail.google.com/mail/u/0/#all/{thread_id or message['id']}",
        updated_at=sent_at,
        project=project,
        metadata={
            "thread_id": thread_id,
            "labels": message.get("labelIds", []),
            "participants": participants,
        },
    )


def _decode_gmail_body(raw: bytes, payload: dict[str, Any]) -> str:
    """Decode a body as UTF-8, or as the charset its part declares when it is not."""
    try:
        return raw.decode("utf-8")
    except UnicodeDecodeError:
        pass
    for header in payload.get("headers") or []:
        if not isinstance(header, dict) or str(header.get("name")).lower() != "content-type":
            continue
        if (declared := _CHARSET.search(str(header.get("value")))) is not None:
            with suppress(LookupError, ValueError):
                return raw.decode(declared.group(1), errors="replace")
    return raw.decode("utf-8", errors="replace")


def _gmail_sent_at(message: dict[str, Any], date_header: str | None) -> dt.datetime:
    """Prefer Gmail's internalDate; the sender-controlled Date header is a fallback.

    A malformed header must never fail conversion: one bad message would
    otherwise refuse the whole strict snapshot.
    """
    internal_date = message.get("internalDate")
    if internal_date is not None:
        try:
            return dt.datetime.fromtimestamp(int(internal_date) / 1000, dt.UTC)
        except (TypeError, ValueError, OverflowError, OSError):
            _warn_skipped_record(
                "Gmail message timestamp", message.get("id"), "invalid internalDate"
            )
    try:
        return _timestamp(date_header)
    except (TypeError, ValueError, OverflowError):
        _warn_skipped_record("Gmail message timestamp", message.get("id"), "invalid Date header")
        return dt.datetime.now(dt.UTC)


def _join_gmail_parts(parts: Iterable[dict[str, Any]]) -> str:
    return "\n".join(filter(None, (_gmail_parts(part) for part in parts)))


def _gmail_parts(payload: dict[str, Any]) -> str:
    parts = [part for part in payload.get("parts") or [] if isinstance(part, dict)]
    if parts:
        if payload.get("mimeType") == "multipart/alternative":
            # The parts are versions of one text; the plain one needs no cleanup.
            plain = _join_gmail_parts(
                part for part in parts if part.get("mimeType") == "text/plain"
            )
            if plain:
                return plain
        # Every other container holds different content in each part, such as
        # an HTML message followed by a mailing list's plain-text footer.
        return _join_gmail_parts(
            part for part in parts if not part.get("filename")
        ) or _join_gmail_parts(parts)
    if not str(payload.get("mimeType") or "text/plain").startswith("text/"):
        return ""
    body_value = payload.get("body")
    encoded = body_value.get("data") if isinstance(body_value, dict) else None
    if encoded is None or encoded == "":
        return ""
    if not isinstance(encoded, str) or _GMAIL_BASE64URL.fullmatch(encoded) is None:
        raise ValueError("invalid Gmail body base64 payload")
    try:
        decoded = base64.b64decode(
            encoded + "=" * (-len(encoded) % 4), altchars=b"-_", validate=True
        )
    except (binascii.Error, ValueError) as error:
        raise ValueError("invalid Gmail body base64 payload") from error
    text = _decode_gmail_body(decoded, payload)
    return _plain_text(text, str(payload.get("mimeType") or "text/plain"))


def _plain_text(value: str, mime_type: str) -> str:
    if mime_type == "text/html":
        # ``value`` is already decoded text. Re-parsing it as a MIME body
        # re-encoded every non-ASCII character (``é`` became U+FFFD and CJK
        # became literal ``\\u4e2d`` escapes) and changed nothing else.
        value = _drop_html_raw_text(value)
        value = _drop_html_tags(value)
        value = html.unescape(value)
    # ``re.sub`` with no match returns the same string, but it still scans the
    # whole body; a substring test is a much faster scan for the common case.
    if "\n\n\n" in value:
        value = _BLANK_LINE_RUN.sub("\n\n", value)
    return value.strip()


def _drop_html_raw_text(value: str) -> str:
    """Replace each ``<script…</script>`` / ``<style…</style>`` span with a space.

    Same matches as ``re.sub(r"<(script|style).*?</\\1>", " ", value, re.I | re.S)``
    with ASCII case folding, in linear time: that regex rescans to the end of
    the text for every unclosed opening tag, so an untrusted body full of
    ``<style`` took seconds per 100 KB. Once a closing tag is missing after one
    opening tag, it is missing after every later one.
    """
    if "<" not in value:
        return value
    parts: list[str] = []
    position = 0
    search = 0
    unclosed: set[str] = set()
    while (opening := _HTML_RAW_TEXT_OPEN.search(value, search)) is not None:
        name = opening.group(1).lower()
        closing = (
            None if name in unclosed else _HTML_RAW_TEXT_CLOSE[name].search(value, opening.end())
        )
        if closing is None:
            unclosed.add(name)
            search = opening.start() + 1
            continue
        parts.append(value[position : opening.start()])
        parts.append(" ")
        position = search = closing.end()
    if not parts:
        return value
    parts.append(value[position:])
    return "".join(parts)


def _drop_html_tags(value: str) -> str:
    """``re.sub(r"<[^>]+>", " ", value)`` without its quadratic worst case.

    No match can end after the last ``>``, and before it every ``<`` finds a
    ``>`` without backtracking. Applying the pattern to that prefix gives the
    same result while an unterminated ``<`` run no longer rescans the tail.
    """
    end = value.rfind(">")
    if end < 0:
        return value
    if end == len(value) - 1:
        return _HTML_TAG.sub(" ", value)
    return _HTML_TAG.sub(" ", value[: end + 1]) + value[end + 1 :]


def _timestamp(value: object) -> dt.datetime:
    if not value:
        return dt.datetime.now(dt.UTC)
    text = str(value)
    try:
        parsed = dt.datetime.fromisoformat(text.replace("Z", "+00:00"))
    except ValueError:
        parsed = email.utils.parsedate_to_datetime(text)
    if parsed.tzinfo is None:
        parsed = parsed.replace(tzinfo=dt.UTC)
    return parsed.astimezone(dt.UTC)


def _drive_modified_time(item: dict[str, Any], file_id: str, strict: bool) -> str | None:
    modified_time = item.get("modifiedTime")
    if not isinstance(modified_time, str) or not modified_time.strip():
        if strict:
            raise RuntimeError(
                f"Drive file has no modifiedTime: id={file_id}; refusing partial snapshot"
            )
        _warn_skipped_record("Drive file", file_id, "missing modifiedTime")
        return None
    return modified_time


def _google_records(value: object, kind: str, strict: bool = False) -> list[dict[str, Any]]:
    """Return usable provider records.

    Capped runs skip malformed records with a diagnostic so bounded validation
    can tolerate provider noise. Strict (uncapped) runs fail closed instead:
    a record that cannot be parsed would otherwise be silently omitted from
    what downstream reconciliation treats as a complete snapshot.
    """
    if value is None:
        if strict:
            raise RuntimeError(f"{kind} list is missing; refusing partial snapshot")
        return []
    if not isinstance(value, list):
        if strict:
            raise RuntimeError(f"{kind} list is not a list; refusing partial snapshot")
        print(f"{kind} list skipped: provider returned a non-list value", file=sys.stderr)
        return []
    records: list[dict[str, Any]] = []
    for index, record in enumerate(value):
        if not isinstance(record, dict):
            if strict:
                raise RuntimeError(
                    f"{kind} record={index} is not an object; refusing partial snapshot"
                )
            print(f"{kind} skipped: record={index} is not an object", file=sys.stderr)
            continue
        record_id = record.get("id")
        if not isinstance(record_id, str):
            if strict:
                raise RuntimeError(
                    f"{kind} record={index} has a non-string id; refusing partial snapshot"
                )
            print(f"{kind} skipped: record={index} has a non-string id", file=sys.stderr)
            continue
        record_id = record_id.strip()
        if not record_id:
            if strict:
                raise RuntimeError(f"{kind} record={index} has no id; refusing partial snapshot")
            print(f"{kind} skipped: record={index} has no id", file=sys.stderr)
            continue
        record["id"] = record_id
        records.append(record)
    return records


def _first_listings(
    records: list[dict[str, Any]], listed: set[str], kind: str
) -> list[dict[str, Any]]:
    """Drop records whose id this run already listed (or repeats on this page).

    Google list page tokens are not a snapshot: an item that moves while the
    listing is paged (a new Gmail message, a Drive file whose position
    shifts) can be returned again on a later page. Emitting it twice made the
    host reject the whole run as a duplicate source identity. Keeping the
    first copy is safe: a repeat is the same immutable Gmail message, and a
    Drive file changed mid-listing is replayed by the next changes delta,
    whose start token is taken before the listing. Callers add the ids they
    actually process to ``listed``.
    """
    fresh: list[dict[str, Any]] = []
    page: set[str] = set()
    for record in records:
        record_id = str(record["id"])
        if record_id in listed or record_id in page:
            print(f"{kind} listing repeated id={record_id}; skipping duplicate", file=sys.stderr)
            continue
        page.add(record_id)
        fresh.append(record)
    return fresh


def _fresh_page_token(token: str, seen: set[str], kind: str) -> str:
    """Refuse a page token the listing already returned.

    These loops follow ``nextPageToken`` until it is absent. A provider that
    hands back an earlier token would otherwise repeat the same pages (and
    spend quota) until the connector deadline killed the run.
    """
    if token in seen:
        raise RuntimeError(f"{kind} repeated a page token; refusing partial snapshot")
    seen.add(token)
    return token


def _warn_skipped_record(kind: str, record_id: object, reason: object) -> None:
    safe_id = str(record_id or "unknown")
    print(f"{kind} skipped: id={safe_id} reason={reason}", file=sys.stderr)
