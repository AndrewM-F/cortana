from __future__ import annotations

import sys

import httpx
import pytest

from cortana.connectors.http import MAX_JSON_RESPONSE_BYTES, json_payload, retry_after_seconds


def test_connector_json_payload_is_bounded_and_reports_invalid_bodies() -> None:
    request = httpx.Request("GET", "https://example.test")
    assert json_payload(httpx.Response(200, json={"ok": True}, request=request)) == {"ok": True}

    oversized = httpx.Response(
        200,
        content=b"{}" + b" " * MAX_JSON_RESPONSE_BYTES,
        request=request,
    )
    with pytest.raises(RuntimeError, match="exceeds"):
        json_payload(oversized)

    invalid = httpx.Response(200, content=b"not-json", request=request)
    with pytest.raises(RuntimeError, match="invalid JSON"):
        json_payload(invalid)


@pytest.mark.parametrize(
    ("value", "expected"),
    [
        ("2.5", 2.5),
        ("Wed, 21 Oct 2015 07:28:20 GMT", 20.0),
        ("Wednesday, 21-Oct-15 07:28:20 GMT", 20.0),
        ("Wed Oct 21 07:28:20 2015", 20.0),
        ("Wed, 21 Oct 2015 07:27:59 GMT", -1.0),
        ("invalid", None),
        ("nan", None),
        ("inf", None),
        ("9" * 400, sys.float_info.max),
        ("1e999", sys.float_info.max),
    ],
)
def test_retry_after_seconds_parses_numeric_and_http_date(
    value: str, expected: float | None
) -> None:
    assert retry_after_seconds(value, now=1445412480.0) == expected
