"""Small safety helpers for connector HTTP responses."""

from __future__ import annotations

import json
import math
import re
import sys
import time
from datetime import UTC
from email.utils import parsedate_to_datetime
from typing import Any

import httpx

MAX_JSON_RESPONSE_BYTES = 16 * 1024 * 1024


def retry_after_seconds(value: str | None, *, now: float | None = None) -> float | None:
    """Parse a Retry-After delta or HTTP date; callers apply their own bounds."""
    if not value:
        return None
    try:
        seconds = float(value)
    except ValueError:
        try:
            date = parsedate_to_datetime(value)
            if date.tzinfo is None:
                date = date.replace(tzinfo=UTC)
            seconds = date.timestamp() - (time.time() if now is None else now)
        except (TypeError, ValueError, OverflowError, OSError):
            return None
    if math.isfinite(seconds):
        return seconds
    # Preserve arbitrarily large numeric delays for callers to clamp without
    # treating literal NaN or Infinity as a valid retry hint.
    if math.isinf(seconds) and re.fullmatch(
        r"[+-]?(?:[0-9]+(?:\.[0-9]*)?|\.[0-9]+)(?:[eE][+-]?[0-9]+)?", value.strip()
    ):
        return math.copysign(sys.float_info.max, seconds)
    return None


def json_payload(
    response: httpx.Response,
    *,
    max_bytes: int = MAX_JSON_RESPONSE_BYTES,
) -> Any:
    """Decode a bounded JSON response without allowing parser amplification.

    ``httpx.Client.request`` buffers non-streaming responses before returning,
    so this guard cannot reduce transport memory for an already-buffered body.
    It does keep malformed or unexpectedly large provider payloads from being
    expanded into an unbounded Python object graph by ``Response.json``.
    """
    if max_bytes <= 0:
        raise ValueError("max_bytes must be greater than zero")
    try:
        body = response.content
    except httpx.ResponseNotRead:
        body = response.read()
    if len(body) > max_bytes:
        raise RuntimeError(f"provider JSON response exceeds {max_bytes} bytes")
    try:
        return json.loads(body)
    except (UnicodeDecodeError, json.JSONDecodeError) as error:
        raise RuntimeError("provider returned invalid JSON") from error
