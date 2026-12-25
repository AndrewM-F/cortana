from __future__ import annotations

import json
import os
import sqlite3
import subprocess
import sys
import threading
import time
import types
import zipfile
from pathlib import Path
from typing import Any

import httpx
import pytest
from conftest import assert_private_path, response, write_token

from cortana.connectors import google
from cortana.connectors.google import (
    GoogleSession,
    fetch_drive,
)
from cortana.connectors.model import Document


def test_google_drive_content_concurrency_is_bounded_parallel() -> None:
    assert google.DRIVE_CONTENT_CONCURRENCY == 4


def test_google_drive_fetches_bodies_in_bounded_parallel_batches(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    token = tmp_path / "token.json"
    write_token(token, '{"token":"access"}')
    active = 0
    maximum = 0
    lock = threading.Lock()

    def fake_content(_session: GoogleSession, _item: dict[str, Any]) -> tuple[str, None]:
        nonlocal active, maximum
        with lock:
            active += 1
            maximum = max(maximum, active)
        time.sleep(0.03)
        with lock:
            active -= 1
        return "body", None

    monkeypatch.setattr(google, "_safe_drive_content", fake_content)

    def handler(request: httpx.Request) -> httpx.Response:
        if request.url.path == "/drive/v3/files":
            return response(
                {
                    "files": [
                        {
                            "id": f"doc-{index}",
                            "name": f"Document {index}",
                            "mimeType": "text/plain",
                            "modifiedTime": "2026-07-29T12:00:00Z",
                        }
                        for index in range(8)
                    ]
                },
                request=request,
            )
        raise AssertionError(f"unexpected Drive request: {request.url}")

    with httpx.Client(transport=httpx.MockTransport(handler)) as client:
        documents = list(fetch_drive(token, "work", client=client, max_documents=8))

    assert len(documents) == 8
    assert 1 < maximum <= google.DRIVE_CONTENT_CONCURRENCY


def test_large_pdf_uses_bounded_head_tail_page_sample() -> None:
    class FakePage:
        def __init__(self, text: str) -> None:
            self.text = text
            self.calls = 0

        def extract_text(self) -> str:
            self.calls += 1
            return self.text

    pages = [FakePage(f"page-{index}\n" + ("x" * 10_000)) for index in range(129)]
    result = google._extract_pdf_text(type("Reader", (), {"pages": pages})())

    assert result.truncated is True
    assert result.original_chars is None
    assert len(result) <= google.MAX_DRIVE_STREAM_CHARS
    assert "page-0" in result
    assert "page-128" in result
    assert google.PDF_SAMPLE_MARKER.strip() in result
    assert sum(page.calls for page in pages) < len(pages)


def test_large_low_text_pdf_does_not_walk_every_page() -> None:
    class FakePage:
        def __init__(self, index: int) -> None:
            self.index = index
            self.calls = 0

        def extract_text(self) -> str:
            self.calls += 1
            return f"page-{self.index}\n"

    pages = [FakePage(index) for index in range(10_000)]
    result = google._extract_pdf_text(type("Reader", (), {"pages": pages})())

    assert result.truncated is True
    assert google.PDF_SAMPLE_MARKER.strip() in result
    assert sum(page.calls for page in pages) <= google.MAX_DRIVE_SAMPLE_PAGES
    assert "page-0" in result
    assert "page-9999" in result


def test_empty_text_pdf_emits_explicit_unavailable_marker() -> None:
    class EmptyPage:
        def extract_text(self) -> str:
            return ""

    result = google._extract_pdf_text(type("Reader", (), {"pages": [EmptyPage()]})())

    assert str(result) == google.PDF_NO_TEXT_MARKER
    assert result.truncated is True
    assert result.original_chars is None


def test_docx_text_is_extracted_with_a_bounded_zip_reader(tmp_path: Path) -> None:
    path = tmp_path / "document.docx"
    with zipfile.ZipFile(path, "w") as archive:
        archive.writestr(
            "word/document.xml",
            """<document xmlns='urn:word'><body><p><t>Hello</t><t> world</t></p></body></document>""",
        )

    result = google._extract_docx_text(str(path))

    assert "Hello world" in result
    assert result.truncated is False
    assert result.original_chars is not None


def test_text_heavy_pdf_stops_after_bounded_payload() -> None:
    class FakePage:
        def __init__(self, text: str) -> None:
            self.text = text
            self.calls = 0

        def extract_text(self) -> str:
            self.calls += 1
            return self.text

    pages = [FakePage("x" * 10_000) for _ in range(30)]
    result = google._extract_pdf_text(type("Reader", (), {"pages": pages})())

    assert result.truncated is True
    assert result.original_chars is None
    assert len(result) <= google.MAX_DRIVE_STREAM_CHARS
    assert google.PDF_EARLY_STOP_MARKER.strip() in result
    assert sum(page.calls for page in pages) < len(pages)


def test_pdf_extraction_enforces_a_cooperative_wall_clock_budget() -> None:
    class SlowPage:
        def extract_text(self) -> str:
            time.sleep(0.02)
            return "slow page"

    with pytest.raises(google._DrivePdfExtractionTimeout):
        google._extract_pdf_text(
            type("Reader", (), {"pages": [SlowPage(), SlowPage()]})(),
            deadline=time.monotonic() + 0.005,
        )


def test_pdf_parser_timeout_is_a_transient_failure(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    class Response:
        def __enter__(self) -> Response:
            return self

        def __exit__(self, *_args: object) -> None:
            return None

        def iter_bytes(self):
            yield b"complete-pdf-body"

    class Session:
        def stream(self, *_args: object, **_kwargs: object) -> Response:
            return Response()

    monkeypatch.setitem(
        sys.modules,
        "pypdf",
        types.SimpleNamespace(PdfReader=lambda *_args, **_kwargs: object()),
    )

    def timeout(*_args: object, **_kwargs: object) -> str:
        raise google._DrivePdfExtractionTimeout("test timeout")

    monkeypatch.setattr(google, "_extract_pdf_text", timeout)
    with pytest.raises(google._DrivePdfExtractionTimeout):
        google._drive_content(Session(), {"id": "pdf", "mimeType": "application/pdf"})


def test_google_drive_exports_supported_content(tmp_path: Path) -> None:
    token = tmp_path / "token.json"
    write_token(token, '{"token":"access"}')

    def handler(request: httpx.Request) -> httpx.Response:
        if request.url.path == "/drive/v3/files":
            return response(
                {
                    "files": [
                        {
                            "id": "doc1",
                            "name": "Roadmap",
                            "mimeType": "application/vnd.google-apps.document",
                            "modifiedTime": "2026-07-29T12:00:00Z",
                            "webViewLink": "https://docs.google.com/document/d/doc1",
                            "owners": [{"displayName": "Ada"}],
                        },
                        {
                            "id": "bin1",
                            "name": "Image",
                            "mimeType": "image/png",
                            "modifiedTime": "2026-07-29T12:00:00Z",
                        },
                    ]
                },
                request=request,
            )
        return httpx.Response(200, text="Quarterly roadmap", request=request)

    client = httpx.Client(transport=httpx.MockTransport(handler))
    # Bounded trials tolerate the unsupported image/png file (no content);
    # complete runs fail closed on unsupported content.
    documents = list(fetch_drive(token, "work", client=client, max_documents=10))

    assert len(documents) == 1
    assert documents[0].content == "Quarterly roadmap"
    assert documents[0].metadata["owners"] == ["Ada"]


def test_google_drive_ignores_folder_containers_in_strict_mode(tmp_path: Path) -> None:
    token = tmp_path / "token.json"
    write_token(token, '{"token":"access"}')

    def handler(request: httpx.Request) -> httpx.Response:
        if request.url.path == "/drive/v3/files":
            return response(
                {
                    "files": [
                        {
                            "id": "folder1",
                            "name": "Holtz",
                            "mimeType": google.GOOGLE_DRIVE_FOLDER_MIME_TYPE,
                            "modifiedTime": "2026-07-29T12:00:00Z",
                        },
                        {
                            "id": "shortcut-folder1",
                            "name": "Pink Binder",
                            "mimeType": google.GOOGLE_DRIVE_SHORTCUT_MIME_TYPE,
                            "shortcutDetails": {
                                "targetId": "folder2",
                                "targetMimeType": google.GOOGLE_DRIVE_FOLDER_MIME_TYPE,
                            },
                            "modifiedTime": "2026-07-29T12:00:00Z",
                        },
                        {
                            "id": "doc1",
                            "name": "Roadmap",
                            "mimeType": "text/plain",
                            "modifiedTime": "2026-07-29T12:00:00Z",
                        },
                    ]
                },
                request=request,
            )
        return httpx.Response(200, text="Quarterly roadmap", request=request)

    documents = list(
        fetch_drive(
            token,
            "work",
            client=httpx.Client(transport=httpx.MockTransport(handler)),
        )
    )

    assert [document.source_id for document in documents] == ["doc1"]


def test_google_drive_bounded_validation_caps_listing_page_and_documents(
    tmp_path: Path,
) -> None:
    token = tmp_path / "token.json"
    write_token(
        token,
        '{"token":"access","refresh_token":"refresh","client_id":"client",'
        '"token_uri":"https://oauth2.googleapis.com/token"}',
    )
    files = [
        {
            "id": f"doc{index}",
            "name": f"Document {index}",
            "mimeType": "text/plain",
            "modifiedTime": "2026-07-29T12:00:00Z",
        }
        for index in range(3)
    ]
    listing_page_sizes: list[str] = []
    content_requests: list[str] = []

    def handler(request: httpx.Request) -> httpx.Response:
        if request.url.path == "/drive/v3/files":
            page_size = request.url.params.get("pageSize", "")
            listing_page_sizes.append(page_size)
            size = int(page_size)
            payload: dict[str, Any] = {"files": files[:size]}
            if size < len(files):
                payload["nextPageToken"] = "next"
            return response(payload, request=request)
        content_requests.append(request.url.path)
        return httpx.Response(200, text="bounded content", request=request)

    documents = list(
        fetch_drive(
            token,
            "work",
            client=httpx.Client(transport=httpx.MockTransport(handler)),
            max_documents=2,
        )
    )

    assert [document.source_id for document in documents] == ["doc0", "doc1"]
    assert listing_page_sizes == ["2"]
    assert len(content_requests) == 2


def test_google_drive_downloads_are_batched_before_first_document(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    token = tmp_path / "token.json"
    write_token(token, '{"token":"access"}')
    files = [
        {
            "id": f"doc{index}",
            "name": f"Document {index}",
            "mimeType": "text/plain",
            "modifiedTime": "2026-07-29T12:00:00Z",
        }
        for index in range(65)
    ]
    started: list[str] = []

    def handler(request: httpx.Request) -> httpx.Response:
        assert request.url.path == "/drive/v3/files"
        return response({"files": files}, request=request)

    def safe_content(_session: GoogleSession, item: dict[str, Any]) -> tuple[str, str | None]:
        started.append(str(item["id"]))
        return "bounded body", None

    monkeypatch.setattr(google, "_safe_drive_content", safe_content)
    documents = fetch_drive(
        token,
        "work",
        client=httpx.Client(transport=httpx.MockTransport(handler)),
    )

    first = next(documents)
    assert first.source_id == "doc0"
    assert len(started) == google.DRIVE_BATCH_SIZE
    remaining = list(documents)
    assert len(remaining) == len(files) - 1
    assert len(started) == len(files)


def test_google_drive_streams_large_text_with_bounded_memory_and_metadata(tmp_path: Path) -> None:
    token = tmp_path / "token.json"
    write_token(token, '{"token":"access"}')
    body = "header\n" + ("middle-row\n" * (google.MAX_DRIVE_STREAM_CHARS // 8 + 1000)) + "final-row"

    def handler(request: httpx.Request) -> httpx.Response:
        if request.url.path == "/drive/v3/files":
            return response(
                {
                    "files": [
                        {
                            "id": "large",
                            "name": "Large text",
                            "mimeType": "text/plain",
                            "modifiedTime": "2026-07-29T12:00:00Z",
                        }
                    ]
                },
                request=request,
            )
        return httpx.Response(200, text=body, request=request)

    cache = tmp_path / "cache"
    first = next(
        iter(
            fetch_drive(
                token,
                "work",
                client=httpx.Client(transport=httpx.MockTransport(handler)),
                cache_dir=cache,
                max_content_chars=1000,
            )
        )
    )
    second = next(
        iter(
            fetch_drive(
                token,
                "work",
                client=httpx.Client(transport=httpx.MockTransport(handler)),
                cache_dir=cache,
                max_content_chars=1000,
            )
        )
    )

    for document in (first, second):
        assert len(document.content) <= 1000
        assert document.content.startswith("header")
        assert document.content.endswith("final-row")
        assert "Cortana omitted" in document.content
        assert document.metadata["content_truncated"] is True
        assert document.metadata["content_original_chars"] == len(body)
        serialized = json.loads(document.as_json())
        assert serialized["metadata"]["content_original_chars"] == len(body)


def test_google_drive_skips_malformed_listing_records(
    tmp_path: Path, capsys: pytest.CaptureFixture[str]
) -> None:
    token = tmp_path / "token.json"
    write_token(token, '{"token":"access"}')

    def handler(request: httpx.Request) -> httpx.Response:
        if request.url.path == "/drive/v3/files":
            return response(
                {
                    "files": [
                        None,
                        {"name": "missing id"},
                        {
                            "id": "bad-time",
                            "name": "Bad timestamp",
                            "mimeType": "text/plain",
                            "modifiedTime": "not-a-timestamp",
                        },
                        {
                            "id": "valid",
                            "name": "Keep this file",
                            "mimeType": "text/plain",
                            "modifiedTime": "2026-07-29T12:00:00Z",
                        },
                    ]
                },
                request=request,
            )
        return httpx.Response(200, text="Useful content", request=request)

    documents = list(
        fetch_drive(
            token,
            "work",
            client=httpx.Client(transport=httpx.MockTransport(handler)),
            max_documents=10,
        )
    )

    assert [document.source_id for document in documents] == ["valid"]
    diagnostic = capsys.readouterr().err
    assert "Drive file skipped: record=0 is not an object" in diagnostic
    assert "Drive file skipped: id=bad-time" in diagnostic


def test_google_drive_full_mode_rejects_malformed_listing_records(
    tmp_path: Path,
) -> None:
    token = tmp_path / "token.json"
    write_token(token, '{"token":"access"}')

    def handler(request: httpx.Request) -> httpx.Response:
        return response(
            {"files": [None, {"name": "missing id"}]},
            request=request,
        )

    client = httpx.Client(transport=httpx.MockTransport(handler))
    with pytest.raises(RuntimeError, match="Drive file record=0 is not an object"):
        list(fetch_drive(token, "work", client=client))


def test_google_drive_full_mode_rejects_non_object_listing(
    tmp_path: Path, capsys: pytest.CaptureFixture[str]
) -> None:
    token = tmp_path / "token.json"
    write_token(token, '{"token":"access"}')

    def handler(request: httpx.Request) -> httpx.Response:
        return response(["not", "an", "object"], request=request)

    client = httpx.Client(transport=httpx.MockTransport(handler))
    with pytest.raises(RuntimeError, match="Drive listing is not an object"):
        list(fetch_drive(token, "work", client=client))

    # A capped run still tolerates the malformed listing with a diagnostic.
    assert list(fetch_drive(token, "work", client=client, max_documents=5)) == []
    assert "Drive listing skipped" in capsys.readouterr().err


def test_google_drive_full_mode_rejects_incomplete_search(tmp_path: Path) -> None:
    token = tmp_path / "token.json"
    write_token(token, '{"token":"access"}')

    def handler(request: httpx.Request) -> httpx.Response:
        if request.url.path == "/drive/v3/files":
            return response(
                {
                    "files": [
                        {
                            "id": "doc1",
                            "name": "Doc",
                            "mimeType": "text/plain",
                            "modifiedTime": "2026-07-29T12:00:00Z",
                        }
                    ],
                    "incompleteSearch": True,
                },
                request=request,
            )
        return httpx.Response(200, text="body", request=request)

    client = httpx.Client(transport=httpx.MockTransport(handler))
    with pytest.raises(RuntimeError, match="Drive listing is incomplete"):
        list(fetch_drive(token, "work", client=client))

    # Bounded validation runs keep tolerating incomplete searches.
    capped = list(fetch_drive(token, "work", client=client, max_documents=5))
    assert [document.source_id for document in capped] == ["doc1"]


def test_google_drive_full_mode_rejects_invalid_modified_time(tmp_path: Path) -> None:
    token = tmp_path / "token.json"
    write_token(token, '{"token":"access"}')

    def handler(request: httpx.Request) -> httpx.Response:
        if request.url.path == "/drive/v3/files":
            return response(
                {
                    "files": [
                        {
                            "id": "bad-time",
                            "name": "Bad timestamp",
                            "mimeType": "text/plain",
                            "modifiedTime": "not-a-timestamp",
                        }
                    ]
                },
                request=request,
            )
        return httpx.Response(200, text="body", request=request)

    client = httpx.Client(transport=httpx.MockTransport(handler))
    with pytest.raises(RuntimeError, match="Drive file has invalid modifiedTime: id=bad-time"):
        list(fetch_drive(token, "work", client=client))


def test_google_drive_full_mode_rejects_missing_modified_time(tmp_path: Path) -> None:
    token = tmp_path / "token.json"
    write_token(token, '{"token":"access"}')

    def handler(request: httpx.Request) -> httpx.Response:
        if request.url.path == "/drive/v3/files":
            return response(
                {
                    "files": [
                        {"id": "missing-time", "name": "Missing time", "mimeType": "text/plain"}
                    ]
                },
                request=request,
            )
        return httpx.Response(200, text="body", request=request)

    client = httpx.Client(transport=httpx.MockTransport(handler))
    with pytest.raises(RuntimeError, match="Drive file has no modifiedTime: id=missing-time"):
        list(fetch_drive(token, "work", client=client))


def test_google_drive_bounded_mode_skips_records_missing_modified_time(
    tmp_path: Path, capsys: pytest.CaptureFixture[str]
) -> None:
    token = tmp_path / "token.json"
    write_token(token, '{"token":"access"}')
    cache = tmp_path / "cache"
    detail_requests = 0

    def handler(request: httpx.Request) -> httpx.Response:
        if request.url.path == "/drive/v3/files":
            return response(
                {
                    "files": [
                        {
                            "id": "good",
                            "name": "Good",
                            "mimeType": "text/plain",
                            "modifiedTime": "2026-07-29T12:00:00Z",
                        },
                        {"id": "missing", "name": "Missing Time", "mimeType": "text/plain"},
                    ]
                },
                request=request,
            )
        nonlocal detail_requests
        detail_requests += 1
        return httpx.Response(200, text="bounded body", request=request)

    documents = list(
        fetch_drive(
            token,
            "work",
            client=httpx.Client(transport=httpx.MockTransport(handler)),
            cache_dir=cache,
            max_documents=10,
        )
    )

    assert [document.source_id for document in documents] == ["good"]
    assert detail_requests == 1
    assert "Drive file skipped: id=missing reason=missing modifiedTime" in capsys.readouterr().err
    connection = sqlite3.connect(cache / "drive.sqlite3")
    try:
        rows = connection.execute("SELECT id FROM files").fetchall()
    finally:
        connection.close()
    assert rows == [("good",)]


def test_google_drive_bounds_oversized_exports_with_explicit_metadata(tmp_path: Path) -> None:
    token = tmp_path / "token.json"
    write_token(token, '{"token":"access"}')
    body = "header\n" + ("middle-row\n" * 100) + "final-row"

    def handler(request: httpx.Request) -> httpx.Response:
        if request.url.path == "/drive/v3/files":
            return response(
                {
                    "files": [
                        {
                            "id": "csv1",
                            "name": "Large export",
                            "mimeType": "text/csv",
                            "modifiedTime": "2026-07-29T12:00:00Z",
                        }
                    ]
                },
                request=request,
            )
        return httpx.Response(200, text=body, request=request)

    client = httpx.Client(transport=httpx.MockTransport(handler))
    document = list(fetch_drive(token, "work", client=client, max_content_chars=200))[0]

    assert len(document.content) <= 200
    assert document.content.startswith("header")
    assert document.content.endswith("final-row")
    assert "Cortana omitted" in document.content
    assert document.metadata["content_truncated"] is True
    assert document.metadata["content_original_chars"] == len(body)


def test_google_drive_reuses_content_until_modified(tmp_path: Path) -> None:
    token = tmp_path / "token.json"
    write_token(token, '{"token":"access"}')
    cache = tmp_path / "cache"
    content_requests = 0

    def handler(request: httpx.Request) -> httpx.Response:
        nonlocal content_requests
        if request.url.path == "/drive/v3/changes/startPageToken":
            return response({"startPageToken": "100"}, request=request)
        if request.url.path == "/drive/v3/changes":
            return response({"changes": [], "newStartPageToken": "100"}, request=request)
        if request.url.path == "/drive/v3/files":
            return response(
                {
                    "files": [
                        {
                            "id": "doc1",
                            "name": "Roadmap",
                            "mimeType": "application/vnd.google-apps.document",
                            "modifiedTime": "2026-07-29T12:00:00Z",
                        }
                    ]
                },
                request=request,
            )
        content_requests += 1
        return httpx.Response(200, text="Download once", request=request)

    client = httpx.Client(transport=httpx.MockTransport(handler))
    first = list(fetch_drive(token, "work", client=client, cache_dir=cache))
    second = list(fetch_drive(token, "work", client=client, cache_dir=cache))

    assert first == second
    assert content_requests == 1
    assert_private_path((cache / "drive.sqlite3"), 0o600)


def test_google_drive_full_listing_refreshes_only_changed_cached_metadata(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    token = tmp_path / "token.json"
    write_token(token, '{"token":"access"}')
    cache = tmp_path / "cache"
    name = "Roadmap"
    content_requests = 0

    def handler(request: httpx.Request) -> httpx.Response:
        nonlocal content_requests
        if request.url.path == "/drive/v3/files":
            return response(
                {
                    "files": [
                        {
                            "id": "doc1",
                            "name": name,
                            "mimeType": "text/plain",
                            "modifiedTime": "2026-07-29T12:00:00Z",
                        }
                    ]
                },
                request=request,
            )
        content_requests += 1
        return httpx.Response(200, text="Download once", request=request)

    def stored_item() -> dict[str, Any]:
        with sqlite3.connect(cache / "drive.sqlite3") as connection:
            row = connection.execute("SELECT item FROM files WHERE id='doc1'").fetchone()
        return dict(json.loads(row[0]))

    statements: list[str] = []
    original_connect = sqlite3.connect

    def tracing_connect(*args: Any, **kwargs: Any) -> sqlite3.Connection:
        connection = original_connect(*args, **kwargs)
        connection.set_trace_callback(statements.append)
        return connection

    query = "name contains 'Road'"
    with httpx.Client(transport=httpx.MockTransport(handler)) as client:
        list(fetch_drive(token, "work", query, client=client, cache_dir=cache))
        monkeypatch.setattr(sqlite3, "connect", tracing_connect)
        unchanged = list(fetch_drive(token, "work", query, client=client, cache_dir=cache))
        assert not [statement for statement in statements if statement.startswith("UPDATE")]
        name = "Roadmap v2"
        renamed = list(fetch_drive(token, "work", query, client=client, cache_dir=cache))
        assert [statement for statement in statements if statement.startswith("UPDATE")]
        monkeypatch.undo()

    assert content_requests == 1
    assert [document.title for document in unchanged] == ["Roadmap"]
    assert [document.title for document in renamed] == ["Roadmap v2"]
    assert stored_item()["name"] == "Roadmap v2"


def test_google_drive_applies_changes_delta_to_persisted_snapshot(tmp_path: Path) -> None:
    token = tmp_path / "token.json"
    write_token(token, '{"token":"access","refresh_token":"refresh","client_id":"client"}')
    cache = tmp_path / "cache"
    listing_calls = 0
    changes_calls = 0

    def handler(request: httpx.Request) -> httpx.Response:
        nonlocal listing_calls, changes_calls
        if request.url.path == "/drive/v3/changes/startPageToken":
            return response({"startPageToken": "100"}, request=request)
        if request.url.path == "/drive/v3/files":
            listing_calls += 1
            return response(
                {
                    "files": [
                        {
                            "id": "doc1",
                            "name": "Roadmap",
                            "mimeType": "text/plain",
                            "modifiedTime": "2026-07-29T12:00:00Z",
                        },
                        {
                            "id": "doc2",
                            "name": "Notes",
                            "mimeType": "text/plain",
                            "modifiedTime": "2026-07-29T12:00:00Z",
                        },
                    ]
                },
                request=request,
            )
        if request.url.path == "/drive/v3/changes":
            changes_calls += 1
            assert request.url.params["pageToken"] == "100"
            return response(
                {
                    "changes": [
                        {
                            "fileId": "doc1",
                            "file": {
                                "id": "doc1",
                                "name": "Roadmap updated",
                                "mimeType": "text/plain",
                                "modifiedTime": "2026-07-29T13:00:00Z",
                            },
                        },
                        {"fileId": "doc2", "removed": True},
                    ],
                    "newStartPageToken": "120",
                },
                request=request,
            )
        file_id = request.url.path.rsplit("/", 1)[-1]
        return httpx.Response(200, text=f"body-{file_id}", request=request)

    client = httpx.Client(transport=httpx.MockTransport(handler))
    first = list(fetch_drive(token, "work", client=client, cache_dir=cache))
    second = list(fetch_drive(token, "work", client=client, cache_dir=cache))

    assert [document.source_id for document in first] == ["doc1", "doc2"]
    assert [document.source_id for document in second] == ["doc1"]
    assert second[0].title == "Roadmap updated"
    assert second[0].content == "body-doc1"
    assert listing_calls == 1
    assert changes_calls == 1
    connection = sqlite3.connect(cache / "drive.sqlite3")
    try:
        assert connection.execute("SELECT page_token FROM sync_state").fetchone() == ("120",)
    finally:
        connection.close()


def test_google_drive_rebuilds_when_changes_cursor_expires(tmp_path: Path) -> None:
    token = tmp_path / "token.json"
    write_token(token, '{"token":"access","refresh_token":"refresh","client_id":"client"}')
    cache = tmp_path / "cache"
    listing_calls = 0
    change_attempts = 0

    def handler(request: httpx.Request) -> httpx.Response:
        nonlocal listing_calls, change_attempts
        if request.url.path == "/drive/v3/changes/startPageToken":
            return response(
                {"startPageToken": "100" if listing_calls == 0 else "200"}, request=request
            )
        if request.url.path == "/drive/v3/files":
            listing_calls += 1
            return response(
                {
                    "files": [
                        {
                            "id": "doc1",
                            "name": "Rebuilt",
                            "mimeType": "text/plain",
                            "modifiedTime": f"2026-07-29T{11 + listing_calls:02d}:00:00Z",
                        }
                    ]
                },
                request=request,
            )
        if request.url.path == "/drive/v3/changes":
            change_attempts += 1
            return httpx.Response(410, json={"error": "expired"}, request=request)
        return httpx.Response(200, text="rebuilt body", request=request)

    client = httpx.Client(transport=httpx.MockTransport(handler))
    list(fetch_drive(token, "work", client=client, cache_dir=cache))
    rebuilt = list(fetch_drive(token, "work", client=client, cache_dir=cache))

    assert [document.source_id for document in rebuilt] == ["doc1"]
    assert rebuilt[0].content == "rebuilt body"
    assert listing_calls == 2
    assert change_attempts == 1
    connection = sqlite3.connect(cache / "drive.sqlite3")
    try:
        assert connection.execute("SELECT page_token FROM sync_state").fetchone() == ("200",)
    finally:
        connection.close()


def test_google_drive_expired_cursor_failed_rebuild_preserves_cache_and_retries(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    token = tmp_path / "token.json"
    write_token(token, '{"token":"access"}')
    cache = tmp_path / "cache"
    phase = "initial"
    changes: list[str] = []

    def handler(request: httpx.Request) -> httpx.Response:
        if request.url.path.endswith("/changes/startPageToken"):
            return response(
                {"startPageToken": "100" if phase == "initial" else "200"}, request=request
            )
        if request.url.path.endswith("/changes"):
            changes.append(request.url.params["pageToken"])
            return response({}, status=410, request=request)
        if request.url.path.endswith("/files"):
            return response(
                {
                    "files": [
                        {
                            "id": "doc1",
                            "name": "note",
                            "mimeType": "text/plain",
                            "modifiedTime": "2026-01-01T00:00:00Z",
                        }
                    ]
                },
                request=request,
            )
        raise AssertionError(request.url.path)

    def content(_session: GoogleSession, _item: dict[str, Any]) -> str:
        if phase == "failure":
            raise ValueError("temporary")
        return "old" if phase == "initial" else "new"

    monkeypatch.setattr(google, "_drive_content", content)
    client = httpx.Client(transport=httpx.MockTransport(handler))
    assert list(fetch_drive(token, "work", client=client, cache_dir=cache))[0].content == "old"
    with sqlite3.connect(cache / "drive.sqlite3") as db:
        old_files = db.execute("SELECT * FROM files").fetchall()
        old_scope = db.execute("SELECT * FROM sync_state").fetchall()
    phase = "failure"
    for _ in range(2):
        with pytest.raises(RuntimeError, match="Drive file content unavailable"):
            list(fetch_drive(token, "work", client=client, cache_dir=cache))
        with sqlite3.connect(cache / "drive.sqlite3") as db:
            assert db.execute("SELECT * FROM files").fetchall() == old_files
            assert db.execute("SELECT * FROM sync_state").fetchall() == old_scope
    phase = "recovered"
    assert list(fetch_drive(token, "work", client=client, cache_dir=cache))[0].content == "new"
    assert changes == ["100", "100", "100"]
    with sqlite3.connect(cache / "drive.sqlite3") as db:
        assert db.execute("SELECT page_token FROM sync_state").fetchone() == ("200",)


def test_google_drive_invalidates_cursor_when_account_scope_changes(tmp_path: Path) -> None:
    token = tmp_path / "token.json"
    write_token(token, '{"token":"access","refresh_token":"account-one","client_id":"client"}')
    cache = tmp_path / "cache"
    listing_calls = 0
    changes_calls = 0

    def handler(request: httpx.Request) -> httpx.Response:
        nonlocal listing_calls, changes_calls
        if request.url.path == "/drive/v3/changes/startPageToken":
            return response(
                {"startPageToken": "100" if listing_calls == 0 else "200"}, request=request
            )
        if request.url.path == "/drive/v3/changes":
            changes_calls += 1
            return response({"changes": [], "newStartPageToken": "101"}, request=request)
        if request.url.path == "/drive/v3/files":
            listing_calls += 1
            return response(
                {
                    "files": [
                        {
                            "id": "same-id",
                            "name": "Account one" if listing_calls == 1 else "Account two",
                            "mimeType": "text/plain",
                            "modifiedTime": "2026-07-29T12:00:00Z",
                        }
                    ]
                },
                request=request,
            )
        return httpx.Response(200, text="account body", request=request)

    client = httpx.Client(transport=httpx.MockTransport(handler))
    first = list(fetch_drive(token, "work", client=client, cache_dir=cache))
    write_token(token, '{"token":"access","refresh_token":"account-two","client_id":"client"}')
    second = list(fetch_drive(token, "work", client=client, cache_dir=cache))

    assert first[0].title == "Account one"
    assert second[0].title == "Account two"
    assert listing_calls == 2
    assert changes_calls == 0


def test_google_drive_failed_delta_preserves_cache_and_holds_cursor(
    tmp_path: Path, capsys: pytest.CaptureFixture[str], monkeypatch: pytest.MonkeyPatch
) -> None:
    # Content requests retry the 503 with backoff; the backoff itself is not under test.
    monkeypatch.setattr(google.time, "sleep", lambda _seconds: None)
    token = tmp_path / "token.json"
    write_token(token, '{"token":"access","refresh_token":"refresh","client_id":"client"}')
    cache = tmp_path / "cache"
    fail_delta = False
    version = "v1"

    def handler(request: httpx.Request) -> httpx.Response:
        nonlocal fail_delta
        if request.url.path == "/drive/v3/changes/startPageToken":
            return response({"startPageToken": "100"}, request=request)
        if request.url.path == "/drive/v3/files":
            return response(
                {
                    "files": [
                        {
                            "id": "doc1",
                            "name": "Roadmap",
                            "mimeType": "text/plain",
                            "modifiedTime": "2026-07-29T12:00:00Z",
                        }
                    ]
                },
                request=request,
            )
        if request.url.path == "/drive/v3/changes":
            return response(
                {
                    "changes": [
                        {
                            "fileId": file_id,
                            "file": {
                                "id": file_id,
                                "name": "Changed",
                                "mimeType": "text/plain",
                                "modifiedTime": "2026-07-29T13:00:00Z",
                            },
                        }
                        for file_id in ("doc1", "doc2")
                    ],
                    "newStartPageToken": "120",
                },
                request=request,
            )
        if fail_delta:
            return httpx.Response(503, request=request)
        return httpx.Response(
            200,
            text=f"body-{version}" if "doc1" in str(request.url) else "body",
            request=request,
        )

    client = httpx.Client(transport=httpx.MockTransport(handler))
    list(fetch_drive(token, "work", client=client, cache_dir=cache))
    fail_delta = True
    # The missing same-scope body for doc2 must fail the complete delta.
    with pytest.raises(RuntimeError, match="Drive file content unavailable: id=doc2"):
        list(fetch_drive(token, "work", client=client, cache_dir=cache))
    diagnostics = capsys.readouterr().err
    assert "id=doc1 error=HTTPStatusError using_stale_cache=True" in diagnostics

    connection = sqlite3.connect(cache / "drive.sqlite3")
    try:
        assert connection.execute("SELECT page_token FROM sync_state").fetchone() == ("100",)
        assert connection.execute("SELECT id,body FROM files").fetchall() == [("doc1", "body-v1")]
    finally:
        connection.close()

    fail_delta = False
    version = "v2"
    recovered = list(fetch_drive(token, "work", client=client, cache_dir=cache))
    assert [document.content for document in recovered] == ["body-v2", "body"]
    assert [document.metadata["content_unavailable"] for document in recovered] == [False, False]
    connection = sqlite3.connect(cache / "drive.sqlite3")
    try:
        assert connection.execute("SELECT page_token FROM sync_state").fetchone() == ("120",)
    finally:
        connection.close()


def test_google_drive_capped_run_does_not_prune_cached_bodies(tmp_path: Path) -> None:
    token = tmp_path / "token.json"
    write_token(token, '{"token":"access"}')
    cache = tmp_path / "cache"
    content_requests = 0

    def handler(request: httpx.Request) -> httpx.Response:
        nonlocal content_requests
        if request.url.path == "/drive/v3/changes/startPageToken":
            return response({"startPageToken": "100"}, request=request)
        if request.url.path == "/drive/v3/files":
            page_size = int(request.url.params.get("pageSize") or 1000)
            return response(
                {
                    "files": [
                        {
                            "id": f"doc{index}",
                            "name": f"Doc {index}",
                            "mimeType": "text/plain",
                            "modifiedTime": "2026-07-29T12:00:00Z",
                        }
                        for index in (1, 2)
                    ][:page_size]
                },
                request=request,
            )
        content_requests += 1
        return httpx.Response(200, text="body", request=request)

    client = httpx.Client(transport=httpx.MockTransport(handler))
    full = list(fetch_drive(token, "work", client=client, cache_dir=cache))
    capped = list(fetch_drive(token, "work", client=client, cache_dir=cache, max_documents=1))

    assert [document.source_id for document in full] == ["doc1", "doc2"]
    assert [document.source_id for document in capped] == ["doc1"]
    assert content_requests == 2, "the capped run must reuse cached bodies"
    connection = sqlite3.connect(cache / "drive.sqlite3")
    try:
        bodies = connection.execute("SELECT id FROM files ORDER BY id").fetchall()
        cursor = connection.execute("SELECT page_token FROM sync_state").fetchone()
    finally:
        connection.close()
    assert bodies == [("doc1",), ("doc2",)], "a capped run must not prune cached bodies"
    assert cursor == ("100",), "a capped run must not advance the Drive cursor"


def test_google_drive_bounded_run_commits_new_cache_content(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    token = tmp_path / "token.json"
    write_token(token, '{"token":"access"}')
    cache = tmp_path / "cache"
    fail = False

    def handler(request: httpx.Request) -> httpx.Response:
        if request.url.path == "/drive/v3/files":
            return response(
                {
                    "files": [
                        {
                            "id": "doc1",
                            "name": "Roadmap",
                            "mimeType": "text/plain",
                            "modifiedTime": "2026-07-29T12:00:00Z",
                        }
                    ]
                },
                request=request,
            )
        return httpx.Response(200, text="body", request=request)

    def content(_session: GoogleSession, _item: dict[str, Any]) -> str:
        if fail:
            raise ValueError("detail unavailable")
        return "bounded cache body"

    monkeypatch.setattr(google, "_drive_content", content)
    client = httpx.Client(transport=httpx.MockTransport(handler))
    first = list(fetch_drive(token, "work", client=client, cache_dir=cache, max_documents=1))
    fail = True
    second = list(fetch_drive(token, "work", client=client, cache_dir=cache, max_documents=1))

    assert first[0].content == "bounded cache body"
    assert second[0].content == first[0].content


def test_google_drive_cache_preserves_unknown_pdf_character_count(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    token = tmp_path / "token.json"
    write_token(token, '{"token":"access"}')
    cache = tmp_path / "cache"

    def handler(request: httpx.Request) -> httpx.Response:
        if request.url.path == "/drive/v3/files":
            return response(
                {
                    "files": [
                        {
                            "id": "large-pdf",
                            "name": "Large PDF",
                            "mimeType": "application/pdf",
                            "modifiedTime": "2026-07-29T12:00:00Z",
                        }
                    ]
                },
                request=request,
            )
        return httpx.Response(200, text="unused", request=request)

    monkeypatch.setattr(
        google,
        "_drive_content",
        lambda _session, _item: google._DriveContent("head\n[marker]\ntail", None, True),
    )
    client = httpx.Client(transport=httpx.MockTransport(handler))
    first = list(fetch_drive(token, "work", client=client, cache_dir=cache, max_documents=1))
    second = list(fetch_drive(token, "work", client=client, cache_dir=cache, max_documents=1))

    assert first[0].metadata["content_original_chars"] is None
    assert second[0].metadata["content_original_chars"] is None
    connection = sqlite3.connect(cache / "drive.sqlite3")
    try:
        assert connection.execute(
            "SELECT original_chars,truncated FROM files WHERE id='large-pdf'"
        ).fetchone() == (google.UNKNOWN_CONTENT_CHARS, 1)
    finally:
        connection.close()


def test_google_drive_full_mode_fails_unresolved_content(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str]
) -> None:
    token = tmp_path / "token.json"
    write_token(token, '{"token":"access"}')

    def handler(request: httpx.Request) -> httpx.Response:
        if request.url.path == "/drive/v3/files":
            return response(
                {
                    "files": [
                        {
                            "id": "doc1",
                            "name": "Roadmap",
                            "mimeType": "application/vnd.google-apps.document",
                            "modifiedTime": "2026-07-29T12:00:00Z",
                        }
                    ]
                },
                request=request,
            )
        return httpx.Response(200, text="never reached", request=request)

    def content(_session: GoogleSession, _item: dict[str, Any]) -> str:
        raise ValueError("sensitive provider detail")

    monkeypatch.setattr(google, "_drive_content", content)
    client = httpx.Client(transport=httpx.MockTransport(handler))
    with pytest.raises(RuntimeError, match="Drive file content unavailable: id=doc1") as error:
        list(fetch_drive(token, "work", client=client))
    assert "sensitive provider detail" not in str(error.value)

    # Bounded trials keep the diagnostic skip for unresolved content.
    capped = list(fetch_drive(token, "work", client=client, max_documents=5))
    assert capped == []
    assert "drive file content unavailable: id=doc1 error=ValueError" in capsys.readouterr().err


def test_google_drive_full_mode_uses_stale_cached_content(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str]
) -> None:
    token = tmp_path / "token.json"
    write_token(token, '{"token":"access"}')
    cache = tmp_path / "cache"
    modified_time = "2026-07-29T12:00:00Z"
    fail = False

    def handler(request: httpx.Request) -> httpx.Response:
        return response(
            {
                "files": [
                    {
                        "id": "doc1",
                        "name": "Roadmap",
                        "mimeType": "application/vnd.google-apps.document",
                        "modifiedTime": modified_time,
                    }
                ]
            },
            request=request,
        )

    def content(_session: GoogleSession, _item: dict[str, Any]) -> str:
        if fail:
            raise ValueError("sensitive provider detail")
        return "Last known good content"

    monkeypatch.setattr(google, "_drive_content", content)
    client = httpx.Client(transport=httpx.MockTransport(handler))
    first = list(fetch_drive(token, "work", client=client, cache_dir=cache))
    modified_time = "2026-07-29T13:00:00Z"
    fail = True
    second = list(fetch_drive(token, "work", client=client, cache_dir=cache))

    assert second[0].content == first[0].content
    assert first[0].metadata["content_stale"] is False
    assert second[0].metadata["content_stale"] is True
    diagnostic = capsys.readouterr().err
    assert "error=ValueError using_stale_cache=True" in diagnostic
    assert "sensitive provider detail" not in diagnostic


def test_google_drive_full_mode_preserves_metadata_for_binary_content(tmp_path: Path) -> None:
    token = tmp_path / "token.json"
    write_token(token, '{"token":"access"}')

    def handler(request: httpx.Request) -> httpx.Response:
        if request.url.path == "/drive/v3/files":
            return response(
                {
                    "files": [
                        {
                            "id": "bin1",
                            "name": "Image",
                            "mimeType": "image/png",
                            "modifiedTime": "2026-07-29T12:00:00Z",
                        }
                    ]
                },
                request=request,
            )
        return httpx.Response(200, text="unused", request=request)

    documents = list(
        fetch_drive(
            token,
            "work",
            client=httpx.Client(transport=httpx.MockTransport(handler)),
        )
    )

    assert len(documents) == 1
    assert documents[0].content == google.DRIVE_NO_TEXT_MARKER
    assert documents[0].metadata["content_unavailable"] is True
    assert documents[0].metadata["content_truncated"] is True


def test_google_drive_rejects_oversized_pdf_from_listing_metadata() -> None:
    item = {
        "id": "huge-pdf",
        "mimeType": "application/pdf",
        "size": str(google.MAX_DRIVE_PDF_BYTES + 1),
    }

    with pytest.raises(
        RuntimeError,
        match=f"Drive PDF exceeds the {google.MAX_DRIVE_PDF_BYTES} byte safety limit",
    ):
        google._drive_content(None, item)  # type: ignore[arg-type]


def test_google_drive_full_mode_rejects_falsey_next_page_token(tmp_path: Path) -> None:
    token = tmp_path / "token.json"
    write_token(token, '{"token":"access"}')

    def handler(request: httpx.Request) -> httpx.Response:
        if request.url.path == "/drive/v3/files":
            return response(
                {
                    "files": [
                        {
                            "id": "doc1",
                            "name": "Doc",
                            "mimeType": "text/plain",
                            "modifiedTime": "2026-07-29T12:00:00Z",
                        }
                    ],
                    "nextPageToken": "",
                },
                request=request,
            )
        return httpx.Response(200, text="body", request=request)

    client = httpx.Client(transport=httpx.MockTransport(handler))
    with pytest.raises(RuntimeError, match="Drive listing has invalid nextPageToken"):
        list(fetch_drive(token, "work", client=client, cache_dir=tmp_path / "cache"))


def test_google_drive_full_mode_rejects_invalid_next_page_token(tmp_path: Path) -> None:
    token = tmp_path / "token.json"
    write_token(token, '{"token":"access"}')

    def handler(request: httpx.Request) -> httpx.Response:
        if request.url.path == "/drive/v3/files":
            return response(
                {
                    "files": [
                        {
                            "id": "doc1",
                            "name": "Doc",
                            "mimeType": "text/plain",
                            "modifiedTime": "2026-07-29T12:00:00Z",
                        }
                    ],
                    "nextPageToken": 123,
                },
                request=request,
            )
        return httpx.Response(200, text="body", request=request)

    client = httpx.Client(transport=httpx.MockTransport(handler))
    with pytest.raises(RuntimeError, match="Drive listing has invalid nextPageToken"):
        list(fetch_drive(token, "work", client=client, cache_dir=tmp_path / "cache"))


def test_google_drive_bounded_mode_stops_on_invalid_next_page_token(
    tmp_path: Path, capsys: pytest.CaptureFixture[str]
) -> None:
    token = tmp_path / "token.json"
    write_token(token, '{"token":"access"}')

    def handler(request: httpx.Request) -> httpx.Response:
        if request.url.path == "/drive/v3/files":
            return response(
                {
                    "files": [
                        {
                            "id": f"doc{index}",
                            "name": f"Doc {index}",
                            "mimeType": "text/plain",
                            "modifiedTime": "2026-07-29T12:00:00Z",
                        }
                        for index in range(2)
                    ],
                    "nextPageToken": 123,
                },
                request=request,
            )
        return httpx.Response(200, text="content", request=request)

    documents = list(
        fetch_drive(
            token,
            "work",
            client=httpx.Client(transport=httpx.MockTransport(handler)),
            cache_dir=tmp_path / "cache",
            max_documents=10,
        )
    )

    assert [document.source_id for document in documents] == ["doc0", "doc1"]
    assert (
        "Drive listing skipped: nextPageToken is not a non-empty string" in capsys.readouterr().err
    )


def test_google_drive_bounded_mode_stops_on_falsey_next_page_token(
    tmp_path: Path, capsys: pytest.CaptureFixture[str]
) -> None:
    token = tmp_path / "token.json"
    write_token(token, '{"token":"access"}')

    def handler(request: httpx.Request) -> httpx.Response:
        return response(
            {
                "files": [
                    {
                        "id": "doc",
                        "name": "Doc",
                        "mimeType": "text/plain",
                        "modifiedTime": "2026-07-29T12:00:00Z",
                    }
                ],
                "nextPageToken": "",
            },
            request=request,
        )

    documents = list(
        fetch_drive(
            token,
            "work",
            client=httpx.Client(transport=httpx.MockTransport(handler)),
            cache_dir=tmp_path / "cache",
            max_documents=10,
        )
    )

    assert [document.source_id for document in documents] == ["doc"]
    assert (
        "Drive listing skipped: nextPageToken is not a non-empty string" in capsys.readouterr().err
    )


def test_google_drive_full_mode_rejects_non_string_id_listings(
    tmp_path: Path,
) -> None:
    token = tmp_path / "token.json"
    write_token(token, '{"token":"access"}')

    def handler(request: httpx.Request) -> httpx.Response:
        return response({"files": [{"id": 123, "name": "bad-id"}]}, request=request)

    client = httpx.Client(transport=httpx.MockTransport(handler))
    with pytest.raises(RuntimeError, match="Drive file record=0 has a non-string id"):
        list(fetch_drive(token, "work", client=client))


@pytest.mark.parametrize("legacy", [False, True])
def test_drive_rebind_unavailable_content_fails_until_recovered(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, legacy: bool
) -> None:
    token = tmp_path / "token.json"
    write_token(token, '{"token":"account-a"}')
    cache = tmp_path / "cache"
    failing = False

    def handler(request: httpx.Request) -> httpx.Response:
        if request.url.path.endswith("/changes/startPageToken"):
            return response({"startPageToken": "100"}, request=request)
        if request.url.path.endswith("/files"):
            return response(
                {
                    "files": [
                        {
                            "id": "shared",
                            "name": "note",
                            "mimeType": "text/plain",
                            "modifiedTime": "2026-01-01T00:00:00Z",
                        }
                    ]
                },
                request=request,
            )
        raise AssertionError(f"unexpected request: {request.url.path}")

    def content(session: GoogleSession, _item: dict[str, Any]) -> str:
        if failing:
            raise ValueError("unavailable")
        return str(session.credentials["token"])

    monkeypatch.setattr(google, "_drive_content", content)
    client = httpx.Client(transport=httpx.MockTransport(handler))
    assert (
        list(fetch_drive(token, "work", client=client, cache_dir=cache))[0].content == "account-a"
    )
    if legacy:
        with sqlite3.connect(cache / "drive.sqlite3") as db:
            db.execute("DELETE FROM sync_state")
    with sqlite3.connect(cache / "drive.sqlite3") as db:
        original_files = db.execute("SELECT * FROM files").fetchall()
        original_scope = db.execute("SELECT * FROM sync_state").fetchall()
    write_token(token, '{"token":"account-b"}')
    failing = True
    for _ in range(2):
        with pytest.raises(RuntimeError, match="Drive file content unavailable"):
            list(fetch_drive(token, "work", client=client, cache_dir=cache))
        with sqlite3.connect(cache / "drive.sqlite3") as db:
            assert db.execute("SELECT * FROM files").fetchall() == original_files
            assert db.execute("SELECT * FROM sync_state").fetchall() == original_scope
    assert list(fetch_drive(token, "work", client=client, cache_dir=cache, max_documents=1)) == []
    with sqlite3.connect(cache / "drive.sqlite3") as db:
        assert db.execute("SELECT * FROM files").fetchall() == original_files
        assert db.execute("SELECT * FROM sync_state").fetchall() == original_scope
    failing = False
    assert (
        list(fetch_drive(token, "work", client=client, cache_dir=cache))[0].content == "account-b"
    )


@pytest.mark.parametrize(
    "listing",
    [
        [],
        {"files": [None]},
        {"files": [{"id": ""}]},
        {"files": [], "nextPageToken": 42},
        {"files": [], "incompleteSearch": True},
    ],
)
def test_drive_bounded_incomplete_rebind_preserves_old_cache(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, listing: object
) -> None:
    token = tmp_path / "token.json"
    cache = tmp_path / "cache"
    write_token(token, '{"token":"account-a"}')
    changed = False

    def handler(request: httpx.Request) -> httpx.Response:
        if request.url.path.endswith("/changes/startPageToken"):
            return response({"startPageToken": "100"}, request=request)
        if request.url.path.endswith("/files"):
            if changed:
                return response(listing, request=request)
            return response(
                {
                    "files": [
                        {
                            "id": "old",
                            "name": "old",
                            "mimeType": "text/plain",
                            "modifiedTime": "2026-01-01T00:00:00Z",
                        }
                    ]
                },
                request=request,
            )
        raise AssertionError(request.url.path)

    monkeypatch.setattr(google, "_drive_content", lambda *_args: "old-body")
    client = httpx.Client(transport=httpx.MockTransport(handler))
    list(fetch_drive(token, "work", client=client, cache_dir=cache))
    with sqlite3.connect(cache / "drive.sqlite3") as db:
        old_files = db.execute("SELECT * FROM files").fetchall()
        old_scope = db.execute("SELECT * FROM sync_state").fetchall()
    write_token(token, '{"token":"account-b"}')
    changed = True
    list(fetch_drive(token, "work", client=client, cache_dir=cache, max_documents=1))
    with sqlite3.connect(cache / "drive.sqlite3") as db:
        assert db.execute("SELECT * FROM files").fetchall() == old_files
        assert db.execute("SELECT * FROM sync_state").fetchall() == old_scope


def test_drive_rebind_large_listing_failure_and_close_restore_old_cache(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    token = tmp_path / "token.json"
    cache = tmp_path / "cache"
    write_token(token, '{"token":"account-a"}')
    phase = "initial"

    def handler(request: httpx.Request) -> httpx.Response:
        if request.url.path.endswith("/changes/startPageToken"):
            return response({"startPageToken": "100"}, request=request)
        if request.url.path.endswith("/files"):
            count = 1 if phase == "initial" else 130
            return response(
                {
                    "files": [
                        {
                            "id": f"doc-{index:03}",
                            "name": "note",
                            "mimeType": "text/plain",
                            "modifiedTime": "2026-01-01T00:00:00Z",
                        }
                        for index in range(count)
                    ]
                },
                request=request,
            )
        raise AssertionError(request.url.path)

    def content(session: GoogleSession, item: dict[str, Any]) -> str:
        if phase == "failure" and item["id"] == "doc-129":
            raise ValueError("unavailable")
        return str(session.credentials["token"])

    monkeypatch.setattr(google, "_drive_content", content)
    client = httpx.Client(transport=httpx.MockTransport(handler))
    list(fetch_drive(token, "work", client=client, cache_dir=cache))
    with sqlite3.connect(cache / "drive.sqlite3") as db:
        old_files = db.execute("SELECT * FROM files").fetchall()
        old_scope = db.execute("SELECT * FROM sync_state").fetchall()
    write_token(token, '{"token":"account-b"}')
    phase = "failure"
    with pytest.raises(RuntimeError, match="Drive file content unavailable"):
        list(fetch_drive(token, "work", client=client, cache_dir=cache))
    with sqlite3.connect(cache / "drive.sqlite3") as db:
        assert db.execute("SELECT * FROM files").fetchall() == old_files
        assert db.execute("SELECT * FROM sync_state").fetchall() == old_scope
    phase = "closing"
    iterator = iter(fetch_drive(token, "work", client=client, cache_dir=cache))
    assert next(iterator).content == "account-b"
    iterator.close()
    with sqlite3.connect(cache / "drive.sqlite3") as db:
        assert db.execute("SELECT * FROM files").fetchall() == old_files
        assert db.execute("SELECT * FROM sync_state").fetchall() == old_scope
    assert len(list(fetch_drive(token, "work", client=client, cache_dir=cache))) == 130


@pytest.mark.skipif(os.name != "posix", reason="process-kill recovery tested on POSIX")
def test_drive_rebind_recovers_old_cache_after_process_kill(tmp_path: Path) -> None:
    cache_dir = tmp_path / "cache"
    db = google._drive_cache(cache_dir)
    assert db is not None
    db.execute("INSERT INTO sync_state VALUES('old-scope', 'old-cursor')")
    db.executemany(
        "INSERT INTO files(id,modified_time,body) VALUES(?,?,?)",
        [(f"old-{i:04}", "old-time", "old-body" * 512) for i in range(200)],
    )
    db.commit()
    db.close()
    script = """
import sys, threading
from pathlib import Path
from cortana.connectors import google
db = google._drive_cache(Path(sys.argv[1]))
db.execute('PRAGMA cache_size=10')
db.execute('SAVEPOINT drive_rebind')
google._drive_reset_cache(db, 'new-scope', commit=False)
db.executemany('INSERT INTO files(id,modified_time,body) VALUES(?,?,?)',
    [(f'new-{i:04}', 'new-time', 'new-body' * 512) for i in range(200)])
print('ready', flush=True)
threading.Event().wait()
"""
    child = subprocess.Popen(
        [sys.executable, "-u", "-c", script, str(cache_dir)],
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        text=True,
        env={**os.environ, "PYTHONPATH": str(Path(google.__file__).resolve().parents[2])},
    )
    try:
        assert child.stdout is not None
        assert child.stdout.readline().strip() == "ready"
        assert (cache_dir / "drive.sqlite3-journal").exists()
    finally:
        child.kill()
        child.communicate(timeout=5)
    with sqlite3.connect(cache_dir / "drive.sqlite3") as recovered:
        assert recovered.execute("SELECT * FROM sync_state").fetchall() == [
            ("old-scope", "old-cursor")
        ]
        assert recovered.execute("SELECT count(*) FROM files").fetchone() == (200,)
        assert recovered.execute(
            "SELECT count(*) FROM files WHERE body != ?", ("old-body" * 512,)
        ).fetchone() == (0,)


def test_drive_scope_uses_session_loaded_credentials(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    token = tmp_path / "token.json"
    token_a = '{"token":"account-a"}'
    token_b = '{"token":"account-b"}'
    write_token(token, token_b)
    cache = tmp_path / "cache"

    def handler(request: httpx.Request) -> httpx.Response:
        account = request.headers["authorization"].removeprefix("Bearer ")
        if request.url.path.endswith("/changes/startPageToken"):
            return response({"startPageToken": "100"}, request=request)
        if request.url.path.endswith("/changes"):
            return response({"changes": [], "newStartPageToken": "100"}, request=request)
        if request.url.path.endswith("/files"):
            return response(
                {
                    "files": [
                        {
                            "id": "shared",
                            "name": "note",
                            "mimeType": "text/plain",
                            "modifiedTime": "2026-01-01T00:00:00Z",
                        }
                    ]
                },
                request=request,
            )
        return httpx.Response(200, text=account, request=request)

    client = httpx.Client(transport=httpx.MockTransport(handler))
    assert (
        list(fetch_drive(token, "work", client=client, cache_dir=cache))[0].content == "account-b"
    )
    write_token(token, token_a)
    original_enter = GoogleSession.__enter__

    def swap_after_session(session: GoogleSession) -> GoogleSession:
        write_token(token, token_b)
        return original_enter(session)

    monkeypatch.setattr(GoogleSession, "__enter__", swap_after_session)
    assert (
        list(fetch_drive(token, "work", client=client, cache_dir=cache))[0].content == "account-a"
    )


def test_drive_bounded_cache_rechecks_account_scope(tmp_path: Path) -> None:
    token = tmp_path / "token.json"
    write_token(token, '{"token":"account-a"}')
    cache = tmp_path / "cache"

    def handler(request: httpx.Request) -> httpx.Response:
        if request.url.path.endswith("/files"):
            return response(
                {
                    "files": [
                        {
                            "id": "shared",
                            "name": "note",
                            "mimeType": "text/plain",
                            "modifiedTime": "2026-01-01T00:00:00Z",
                        }
                    ]
                },
                request=request,
            )
        return httpx.Response(
            200, text=request.headers["authorization"].removeprefix("Bearer "), request=request
        )

    client = httpx.Client(transport=httpx.MockTransport(handler))
    assert (
        list(fetch_drive(token, "work", client=client, cache_dir=cache, max_documents=1))[0].content
        == "account-a"
    )
    write_token(token, '{"token":"account-b"}')
    assert (
        list(fetch_drive(token, "work", client=client, cache_dir=cache, max_documents=1))[0].content
        == "account-b"
    )


def test_concurrent_drive_fetches_cannot_cross_cache_scopes(tmp_path: Path) -> None:
    from concurrent.futures import ThreadPoolExecutor

    token_a, token_b = tmp_path / "a.json", tmp_path / "b.json"
    write_token(token_a, '{"token":"account-a"}')
    write_token(token_b, '{"token":"account-b"}')
    cache = tmp_path / "cache"
    waiting = threading.Event()
    release = threading.Event()
    finished = threading.Event()

    def handler(request: httpx.Request) -> httpx.Response:
        account = request.headers["authorization"].removeprefix("Bearer ")
        if request.url.path.endswith("/files"):
            if account == "account-a":
                waiting.set()
                assert release.wait(10)
            return response(
                {
                    "files": [
                        {
                            "id": "shared",
                            "name": "note",
                            "mimeType": "text/plain",
                            "modifiedTime": "2026-01-01T00:00:00Z",
                        }
                    ]
                },
                request=request,
            )
        return httpx.Response(200, text=account, request=request)

    def run(token: Path) -> list[Document]:
        try:
            return list(
                fetch_drive(
                    token,
                    "work",
                    client=httpx.Client(transport=httpx.MockTransport(handler)),
                    cache_dir=cache,
                    max_documents=1,
                )
            )
        finally:
            if token == token_b:
                finished.set()

    with ThreadPoolExecutor(max_workers=2) as pool:
        a = pool.submit(run, token_a)
        try:
            assert waiting.wait(10)
            b = pool.submit(run, token_b)
            finished.wait(0.5)
        finally:
            release.set()
        a_docs = a.result(timeout=10)
        b_docs = b.result(timeout=10)
    assert a_docs[0].content == "account-a"
    assert b_docs[0].content == "account-b"


def test_drive_unbound_legacy_cache_is_not_reused(tmp_path: Path) -> None:
    token = tmp_path / "token.json"
    write_token(token, '{"token":"new-account"}')
    cache = tmp_path / "cache"
    db = google._drive_cache(cache)
    assert db is not None
    db.execute(
        "INSERT INTO files(id,modified_time,body) VALUES(?,?,?)",
        ("shared", "2026-01-01T00:00:00Z", "old account"),
    )
    db.commit()
    db.close()

    def handler(request: httpx.Request) -> httpx.Response:
        if request.url.path.endswith("/files"):
            return response(
                {
                    "files": [
                        {
                            "id": "shared",
                            "name": "note",
                            "mimeType": "text/plain",
                            "modifiedTime": "2026-01-01T00:00:00Z",
                        }
                    ]
                },
                request=request,
            )
        return httpx.Response(200, text="new account", request=request)

    client = httpx.Client(transport=httpx.MockTransport(handler))
    assert (
        list(fetch_drive(token, "work", client=client, cache_dir=cache, max_documents=1))[0].content
        == "new account"
    )


@pytest.mark.parametrize(
    "malformed",
    [
        {"fileId": "two"},
        {"fileId": "two", "removed": False, "file": None},
        {"fileId": "two", "removed": "false"},
        {"fileId": "two", "removed": None},
        {
            "fileId": "two",
            "file": {
                "id": "two",
                "trashed": "false",
                "mimeType": "text/plain",
                "modifiedTime": "2026-01-01T00:00:00Z",
            },
        },
        {
            "fileId": "two",
            "file": {
                "id": "two",
                "trashed": None,
                "mimeType": "text/plain",
                "modifiedTime": "2026-01-01T00:00:00Z",
            },
        },
    ],
)
def test_drive_malformed_change_cannot_delete_cached_snapshot(
    tmp_path: Path, malformed: dict[str, Any]
) -> None:
    token = tmp_path / "token.json"
    write_token(token, '{"token":"access"}')
    cache = tmp_path / "cache"
    phase = "initial"

    def handler(request: httpx.Request) -> httpx.Response:
        if request.url.path.endswith("/changes/startPageToken"):
            return response({"startPageToken": "100"}, request=request)
        if request.url.path.endswith("/changes"):
            assert request.url.params["pageToken"] == "100"
            changes = [{"fileId": "one", "removed": True}, malformed] if phase == "delta" else []
            return response({"changes": changes, "newStartPageToken": "200"}, request=request)
        if request.url.path.endswith("/files"):
            return response(
                {
                    "files": [
                        {
                            "id": item,
                            "name": item,
                            "mimeType": "text/plain",
                            "modifiedTime": "2026-01-01T00:00:00Z",
                        }
                        for item in ("one", "two")
                    ]
                },
                request=request,
            )
        return httpx.Response(200, text="body", request=request)

    client = httpx.Client(transport=httpx.MockTransport(handler))
    assert [
        doc.source_id for doc in fetch_drive(token, "work", client=client, cache_dir=cache)
    ] == ["one", "two"]
    phase = "delta"
    with pytest.raises(RuntimeError, match="Drive change"):
        list(fetch_drive(token, "work", client=client, cache_dir=cache))
    with sqlite3.connect(cache / "drive.sqlite3") as db:
        assert db.execute("SELECT id FROM files ORDER BY id").fetchall() == [("one",), ("two",)]
        assert db.execute("SELECT page_token FROM sync_state").fetchone() == ("100",)
    phase = "recovered"
    assert [
        doc.source_id for doc in fetch_drive(token, "work", client=client, cache_dir=cache)
    ] == ["one", "two"]


def test_drive_valid_removed_and_trashed_changes_still_reconcile(tmp_path: Path) -> None:
    token = tmp_path / "token.json"
    write_token(token, '{"token":"access"}')
    cache = tmp_path / "cache"
    phase = "initial"

    def handler(request: httpx.Request) -> httpx.Response:
        if request.url.path.endswith("/changes/startPageToken"):
            return response({"startPageToken": "100"}, request=request)
        if request.url.path.endswith("/changes"):
            assert phase == "delta"
            return response(
                {
                    "changes": [
                        {"fileId": "one", "removed": True},
                        {"fileId": "two", "file": {"id": "two", "trashed": True}},
                        {
                            "fileId": "three",
                            "removed": False,
                            "file": {
                                "id": "three",
                                "name": "updated",
                                "trashed": False,
                                "mimeType": "text/plain",
                                "modifiedTime": "2026-01-02T00:00:00Z",
                            },
                        },
                    ],
                    "newStartPageToken": "200",
                },
                request=request,
            )
        if request.url.path.endswith("/files"):
            return response(
                {
                    "files": [
                        {
                            "id": item,
                            "name": item,
                            "mimeType": "text/plain",
                            "modifiedTime": "2026-01-01T00:00:00Z",
                        }
                        for item in ("one", "two", "three")
                    ]
                },
                request=request,
            )
        return httpx.Response(200, text="body", request=request)

    client = httpx.Client(transport=httpx.MockTransport(handler))
    assert len(list(fetch_drive(token, "work", client=client, cache_dir=cache))) == 3
    phase = "delta"
    documents = list(fetch_drive(token, "work", client=client, cache_dir=cache))
    assert [(doc.source_id, doc.title) for doc in documents] == [("three", "updated")]
    with sqlite3.connect(cache / "drive.sqlite3") as db:
        assert db.execute("SELECT id FROM files").fetchall() == [("three",)]
        assert db.execute("SELECT page_token FROM sync_state").fetchone() == ("200",)


@pytest.mark.parametrize("owners", [None, "ada", {"displayName": "Ada"}])
def test_google_drive_tolerates_malformed_owner_metadata(tmp_path: Path, owners: object) -> None:
    token = tmp_path / "token.json"
    write_token(token, '{"token":"access"}')

    def handler(request: httpx.Request) -> httpx.Response:
        if request.url.path == "/drive/v3/files":
            return response(
                {
                    "files": [
                        {
                            "id": "doc1",
                            "name": "Notes",
                            "mimeType": "text/plain",
                            "modifiedTime": "2026-07-29T12:00:00Z",
                            "owners": owners,
                        }
                    ]
                },
                request=request,
            )
        return httpx.Response(200, text="Body", request=request)

    with httpx.Client(transport=httpx.MockTransport(handler)) as client:
        documents = list(fetch_drive(token, "work", client=client))

    assert [document.metadata["owners"] for document in documents] == [[]]


def test_google_drive_skips_a_file_repeated_by_a_shifted_page(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    token = tmp_path / "token.json"
    write_token(token, '{"token":"access"}')
    monkeypatch.setattr(google, "_safe_drive_content", lambda _session, item: (item["name"], None))

    def item(file_id: str) -> dict[str, str]:
        return {
            "id": file_id,
            "name": f"Document {file_id}",
            "mimeType": "text/plain",
            "modifiedTime": "2026-07-29T12:00:00Z",
        }

    def handler(request: httpx.Request) -> httpx.Response:
        if request.url.path == "/drive/v3/changes/startPageToken":
            return response({"startPageToken": "100"}, request=request)
        if request.url.path == "/drive/v3/files":
            if request.url.params.get("pageToken") == "page-2":
                # A file modified mid-listing moved and is listed again.
                return response({"files": [item("b"), item("c")]}, request=request)
            return response(
                {"files": [item("a"), item("b"), item("a")], "nextPageToken": "page-2"},
                request=request,
            )
        raise AssertionError(f"unexpected Drive request: {request.url}")

    cache = tmp_path / "cache"
    with httpx.Client(transport=httpx.MockTransport(handler)) as client:
        documents = list(fetch_drive(token, "work", client=client, cache_dir=cache))

    assert [document.source_id for document in documents] == ["a", "b", "c"]
    with sqlite3.connect(cache / "drive.sqlite3") as connection:
        assert connection.execute("SELECT id FROM files ORDER BY id").fetchall() == [
            ("a",),
            ("b",),
            ("c",),
        ]


@pytest.mark.parametrize(
    "failure", ["corrupt-word", "oversized-pdf", "download-denied", "locked-pdf"]
)
def test_drive_file_that_can_never_be_read_does_not_block_the_others(
    tmp_path: Path,
    failure: str,
    capsys: pytest.CaptureFixture[str],
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    def locked(*_args: object, **_kwargs: object) -> object:
        raise ValueError("File has not been decrypted")

    monkeypatch.setitem(sys.modules, "pypdf", types.SimpleNamespace(PdfReader=locked))
    token = tmp_path / "token.json"
    write_token(token, '{"token":"access"}')
    modified = "2026-07-29T12:00:00Z"
    unreadable = {
        "corrupt-word": {"mimeType": google.DOCX_MIME_TYPE},
        "oversized-pdf": {
            "mimeType": "application/pdf",
            "size": str(google.MAX_DRIVE_PDF_BYTES + 1),
        },
        "download-denied": {"mimeType": "text/plain"},
        "locked-pdf": {"mimeType": "application/pdf"},
    }[failure]

    def handler(request: httpx.Request) -> httpx.Response:
        if request.url.path == "/drive/v3/files":
            return response(
                {
                    "files": [
                        {"id": "bad", "name": "Unreadable", "modifiedTime": modified, **unreadable},
                        {
                            "id": "good",
                            "name": "Notes",
                            "mimeType": "text/plain",
                            "modifiedTime": modified,
                        },
                    ]
                },
                request=request,
            )
        if request.url.path.endswith("/good"):
            return httpx.Response(200, text="readable", request=request)
        if failure == "download-denied":
            return response(
                {"error": {"code": 403, "errors": [{"reason": "cannotDownloadFile"}]}},
                status=403,
                request=request,
            )
        return httpx.Response(200, content=b"not a zip", request=request)

    with httpx.Client(transport=httpx.MockTransport(handler)) as client:
        documents = list(fetch_drive(token, "work", client=client))
    assert [document.source_id for document in documents] == ["bad", "good"]
    assert documents[0].title == "Unreadable"
    assert documents[0].content == google.DRIVE_NO_TEXT_MARKER
    assert documents[0].metadata["content_unavailable"] is True
    assert documents[1].content == "readable"
    assert "drive file content unreadable: id=bad" in capsys.readouterr().err


def test_drive_permission_denial_without_a_permanent_reason_still_fails(tmp_path: Path) -> None:
    token = tmp_path / "token.json"
    write_token(token, '{"token":"access"}')

    def handler(request: httpx.Request) -> httpx.Response:
        if request.url.path == "/drive/v3/files":
            file = {"id": "f", "mimeType": "text/plain", "modifiedTime": "2026-07-29T12:00:00Z"}
            return response({"files": [file]}, request=request)
        return response(
            {"error": {"code": 403, "errors": [{"reason": "insufficientPermissions"}]}},
            status=403,
            request=request,
        )

    with (
        httpx.Client(transport=httpx.MockTransport(handler)) as client,
        pytest.raises(RuntimeError, match="refusing incomplete snapshot"),
    ):
        list(fetch_drive(token, "work", client=client))


def test_drive_download_cut_off_midway_is_fetched_again(tmp_path: Path) -> None:
    token = tmp_path / "token.json"
    write_token(token, '{"token":"access"}')
    downloads = 0

    class CutOff(httpx.SyncByteStream):
        def __iter__(self):  # type: ignore[no-untyped-def]
            yield b"first half"
            raise httpx.ReadError("connection reset")

    def handler(request: httpx.Request) -> httpx.Response:
        nonlocal downloads
        if request.url.path == "/drive/v3/files":
            file = {"id": "f", "mimeType": "text/plain", "modifiedTime": "2026-07-29T12:00:00Z"}
            return response({"files": [file]}, request=request)
        downloads += 1
        if downloads == 1:
            return httpx.Response(200, stream=CutOff(), request=request)
        return httpx.Response(200, text="first half and second", request=request)

    with httpx.Client(transport=httpx.MockTransport(handler)) as client:
        (document,) = fetch_drive(token, "work", client=client)
    assert document.content == "first half and second"


def test_drive_first_sync_that_fails_keeps_what_it_downloaded(tmp_path: Path) -> None:
    token = tmp_path / "token.json"
    write_token(token, '{"token":"access"}')
    downloads: list[str] = []
    fail = True

    def handler(request: httpx.Request) -> httpx.Response:
        path = request.url.path
        if path.endswith("/startPageToken"):
            return response({"startPageToken": "1"}, request=request)
        if path == "/drive/v3/files":
            if request.url.params.get("pageToken") == "two":
                return response({"files": []}, status=400 if fail else 200, request=request)
            files = [
                {
                    "id": f"f{index}",
                    "mimeType": "text/plain",
                    "modifiedTime": "2026-07-29T12:00:00Z",
                }
                for index in range(3)
            ]
            return response({"files": files, "nextPageToken": "two"}, request=request)
        downloads.append(path)
        return httpx.Response(200, text="body", request=request)

    with httpx.Client(transport=httpx.MockTransport(handler)) as client:
        with pytest.raises(httpx.HTTPStatusError):
            list(fetch_drive(token, "work", client=client, cache_dir=tmp_path / "cache"))
        fail = False
        documents = list(fetch_drive(token, "work", client=client, cache_dir=tmp_path / "cache"))
    assert len(documents) == 3
    assert len(downloads) == 3, "the second run must not download the same files again"


@pytest.mark.parametrize(
    ("body", "expected"),
    [
        ("Größe\n".encode("utf-8-sig"), "Größe"),
        ("Größe\n".encode("utf-16"), "Größe"),
        (b"\xfe\xff" + "Größe\n".encode("utf-16-be"), "Größe"),
        ("Größe\n".encode(), "Größe"),
        # Google exports an empty document as a byte order mark alone.
        (b"\xef\xbb\xbf", google.DRIVE_NO_TEXT_MARKER),
    ],
)
def test_drive_text_honours_a_byte_order_mark(tmp_path: Path, body: bytes, expected: str) -> None:
    token = tmp_path / "token.json"
    write_token(token, '{"token":"access"}')

    class Bytewise(httpx.SyncByteStream):
        def __iter__(self):  # type: ignore[no-untyped-def]
            for index in range(len(body)):
                yield body[index : index + 1]

    def handler(request: httpx.Request) -> httpx.Response:
        if request.url.path == "/drive/v3/files":
            file = {"id": "f", "mimeType": "text/plain", "modifiedTime": "2026-07-29T12:00:00Z"}
            return response({"files": [file]}, request=request)
        return httpx.Response(
            200, stream=Bytewise(), headers={"content-type": "text/plain"}, request=request
        )

    with httpx.Client(transport=httpx.MockTransport(handler)) as client:
        (document,) = fetch_drive(token, "work", client=client)
    assert document.content == expected


def test_large_pdf_sample_keeps_pages_apart() -> None:
    class Page:
        def __init__(self, index: int) -> None:
            self.index = index

        def extract_text(self) -> str:
            return f"start{self.index} end{self.index}"

    pages = [Page(index) for index in range(google.MAX_DRIVE_FULL_PDF_PAGES + 1)]
    words = google._extract_pdf_text(type("Reader", (), {"pages": pages})()).split()

    assert {"end0", "start1", "end31", "start32"} <= set(words)
