from __future__ import annotations

import dataclasses
import datetime as dt
import json
from collections.abc import Iterable
from typing import Any, TextIO

# One reusable C encoder. ``json.dumps`` with non-default options builds a new
# encoder object for every call, which is measurable at tens of thousands of
# documents per run.
_ENCODER = json.JSONEncoder(ensure_ascii=False, separators=(",", ":"))


@dataclasses.dataclass(frozen=True)
class Document:
    source: str
    source_id: str
    title: str
    content: str
    uri: str | None = None
    updated_at: dt.datetime = dataclasses.field(default_factory=lambda: dt.datetime.now(dt.UTC))
    project: str = "default"
    acl: tuple[str, ...] = ()
    metadata: dict[str, Any] = dataclasses.field(default_factory=dict)

    def as_json(self) -> str:
        # Build the payload directly instead of ``dataclasses.asdict``, which
        # deep-copies ``metadata`` and any ``str`` subclass content before it
        # is encoded. The field order and encoding are unchanged.
        return _ENCODER.encode(
            {
                "source": self.source,
                "source_id": self.source_id,
                "title": self.title,
                "content": self.content,
                "uri": self.uri,
                "updated_at": self.updated_at.astimezone(dt.UTC).isoformat(),
                "project": self.project,
                "acl": self.acl,
                "metadata": self.metadata,
            }
        )


def emit(documents: Iterable[Document], output: TextIO) -> int:
    count = 0
    write = output.write
    for document in documents:
        content = document.content
        # Same test as ``not content.strip()`` without copying the content.
        if not content or content.isspace():
            continue
        write(document.as_json())
        write("\n")
        count += 1
    return count
