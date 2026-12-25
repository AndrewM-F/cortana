from __future__ import annotations

import contextlib
import io
import json
import sqlite3
import sys
import types
import zipfile
from pathlib import Path

import httpx
import pytest

from cortana.connectors import google
from cortana.connectors.google import GoogleSession


def make_docx() -> bytes:
    output = io.BytesIO()
    with zipfile.ZipFile(output, "w") as archive:
        archive.writestr(
            "word/document.xml",
            "<document xmlns='urn:word'><body><p><t>Drive fixture</t></p></body></document>",
        )
    return output.getvalue()


def make_session(
    tmp_path: Path,
    body: bytes,
    *,
    file_id: str = "fixture-doc",
) -> tuple[GoogleSession, httpx.Client]:
    token_path = tmp_path / "google-token.json"
    token_path.write_text(json.dumps({"token": "fixture-access"}), encoding="utf-8")
    token_path.chmod(0o600)

    def handler(request: httpx.Request) -> httpx.Response:
        assert request.url.path == f"/drive/v3/files/{file_id}"
        assert request.headers["authorization"] == "Bearer fixture-access"
        return httpx.Response(200, content=body, request=request)

    client = httpx.Client(transport=httpx.MockTransport(handler))
    return GoogleSession(token_path, client=client), client


def test_drive_docx_download_stream_extracts_text_with_oauth(tmp_path: Path) -> None:
    session, client = make_session(tmp_path, make_docx())
    try:
        result = google._drive_content(
            session,
            {"id": "fixture-doc", "mimeType": google.DOCX_MIME_TYPE},
        )
    finally:
        client.close()

    assert "Drive fixture" in str(result)
    assert result.original_chars is not None
    assert result.truncated is False


def test_drive_docx_parser_receives_the_open_download_handle(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    body = make_docx()
    session, client = make_session(tmp_path, body)
    zipfile_factory = zipfile.ZipFile
    received: list[object] = []

    def inspect_handle(source: object, *args: object, **kwargs: object) -> zipfile.ZipFile:
        assert not isinstance(source, (str, bytes, Path))
        assert hasattr(source, "seek") and hasattr(source, "read")
        assert not source.closed  # type: ignore[attr-defined]
        source.seek(0)  # type: ignore[attr-defined]
        assert source.read(2) == b"PK"  # type: ignore[attr-defined]
        source.seek(0)  # type: ignore[attr-defined]
        received.append(source)
        return zipfile_factory(source, *args, **kwargs)

    monkeypatch.setattr(zipfile, "ZipFile", inspect_handle)
    try:
        result = google._drive_content(
            session,
            {"id": "fixture-doc", "mimeType": google.DOCX_MIME_TYPE},
        )
    finally:
        client.close()

    assert "Drive fixture" in str(result)
    assert len(received) == 1


def test_drive_docx_download_rejects_oversized_streamed_body(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    monkeypatch.setattr(google, "MAX_DRIVE_PDF_BYTES", 8)
    session, client = make_session(tmp_path, make_docx())
    try:
        with pytest.raises(RuntimeError, match="Drive Word document exceeds 8 bytes"):
            google._drive_content(
                session,
                {"id": "fixture-doc", "mimeType": google.DOCX_MIME_TYPE},
            )
    finally:
        client.close()


def test_drive_docx_download_wraps_invalid_zip_errors(tmp_path: Path) -> None:
    session, client = make_session(tmp_path, b"not-a-zip")
    try:
        with pytest.raises(RuntimeError, match="not a valid DOCX: id=fixture-doc"):
            google._drive_content(
                session,
                {"id": "fixture-doc", "mimeType": google.DOCX_MIME_TYPE},
            )
    finally:
        client.close()


def test_docx_without_visible_text_returns_an_unavailable_marker(tmp_path: Path) -> None:
    path = tmp_path / "empty.docx"
    with zipfile.ZipFile(path, "w") as archive:
        archive.writestr(
            "word/document.xml",
            "<document xmlns='urn:word'><body><p><t>   </t></p></body></document>",
        )

    result = google._extract_docx_text(str(path))

    assert str(result) == google.DOCX_NO_TEXT_MARKER
    assert result.truncated is True
    assert result.original_chars is None


def test_docx_missing_document_xml_is_rejected(tmp_path: Path) -> None:
    path = tmp_path / "missing-document.xml.docx"
    with zipfile.ZipFile(path, "w") as archive:
        archive.writestr("word/styles.xml", "<styles />")

    with pytest.raises(RuntimeError, match=r"missing word/document\.xml"):
        google._extract_docx_text(str(path))


def test_drive_pdf_parser_receives_the_open_download_handle(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    body = b"%PDF-1.4\nfixture"
    session, client = make_session(tmp_path, body, file_id="fixture-pdf")
    parser_streams: list[object] = []
    extraction_streams: list[object] = []

    class FakePdfReader:
        def __init__(self, stream: object, *, strict: bool) -> None:
            assert strict is False
            assert not isinstance(stream, (str, bytes, Path))
            assert not stream.closed  # type: ignore[attr-defined]
            stream.seek(0)  # type: ignore[attr-defined]
            assert stream.read() == body  # type: ignore[attr-defined]
            stream.seek(0)  # type: ignore[attr-defined]
            self.stream = stream
            parser_streams.append(stream)

    def extract(reader: FakePdfReader, *, deadline: float) -> google._DriveContent:
        assert deadline > 0
        assert reader.stream is parser_streams[0]
        assert not reader.stream.closed  # type: ignore[attr-defined]
        extraction_streams.append(reader.stream)
        return google._DriveContent("PDF fixture", len(body))

    monkeypatch.setitem(sys.modules, "pypdf", types.SimpleNamespace(PdfReader=FakePdfReader))
    monkeypatch.setattr(google, "_extract_pdf_text", extract)
    try:
        result = google._drive_content(
            session,
            {"id": "fixture-pdf", "mimeType": "application/pdf"},
        )
    finally:
        client.close()

    assert str(result) == "PDF fixture"
    assert len(parser_streams) == 1
    assert extraction_streams == parser_streams


def test_docx_words_split_across_runs_stay_whole(tmp_path: Path) -> None:
    # Word starts a new run at any formatting, spelling or revision boundary,
    # which is often in the middle of a word.
    path = tmp_path / "runs.docx"
    with zipfile.ZipFile(path, "w") as archive:
        archive.writestr(
            "word/document.xml",
            "<document xmlns='urn:word'><body>"
            "<p><pPr><tabs><tab val='left' pos='720'/></tabs></pPr>"
            "<r><t>Kuber</t></r><r><t>netes roll</t></r><r><t>out </t></r><r><t>plan</t></r></p>"
            "<p><r><t>Owner</t><tab/><t>Ada</t><br/><t>Due</t></r></p>"
            "</body></document>",
        )

    result = google._extract_docx_text(str(path))

    assert result.splitlines() == ["Kubernetes rollout plan", "", "Owner\tAda", "Due"]


def test_docx_text_cached_with_split_words_is_downloaded_again(tmp_path: Path) -> None:
    token = tmp_path / "token.json"
    token.write_text('{"token":"fixture-access"}', encoding="utf-8")
    token.chmod(0o600)
    cache = tmp_path / "cache"
    downloads: list[str] = []
    files = [
        {"id": "word", "mimeType": google.DOCX_MIME_TYPE, "modifiedTime": "2026-07-29T12:00:00Z"},
        {"id": "note", "mimeType": "text/plain", "modifiedTime": "2026-07-29T12:00:00Z"},
    ]

    def handler(request: httpx.Request) -> httpx.Response:
        path = request.url.path
        if path.endswith("/startPageToken"):
            return httpx.Response(200, json={"startPageToken": "1"}, request=request)
        if path.endswith("/changes"):
            return httpx.Response(
                200, json={"changes": [], "newStartPageToken": "2"}, request=request
            )
        if path == "/drive/v3/files":
            return httpx.Response(200, json={"files": files}, request=request)
        downloads.append(path.rsplit("/", 1)[-1])
        body = make_docx() if path.endswith("/word") else b"plain"
        return httpx.Response(200, content=body, request=request)

    with httpx.Client(transport=httpx.MockTransport(handler)) as client:
        list(google.fetch_drive(token, "work", client=client, cache_dir=cache))
        with contextlib.closing(sqlite3.connect(cache / "drive.sqlite3")) as database, database:
            # What an earlier version stored.
            database.execute("UPDATE files SET body='Dri ve fixture' WHERE id='word'")
            database.execute("PRAGMA user_version=0")
        downloads.clear()
        repaired = list(google.fetch_drive(token, "work", client=client, cache_dir=cache))
        assert downloads == ["word"]
        assert {document.source_id: document.content for document in repaired} == {
            "word": "Drive fixture",
            "note": "plain",
        }
        list(google.fetch_drive(token, "work", client=client, cache_dir=cache))
        assert downloads == ["word"]
