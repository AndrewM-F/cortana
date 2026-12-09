"""Assertions for the real CLI JSON boundary used by offline acceptance."""

from __future__ import annotations

import math
import re
from typing import Any

DOCUMENT = {
    "source": "m1-offline",
    "source_id": "runbook-1",
    "title": "Offline deployment runbook",
    "content": "Blue green deployments use two service environments so a release can be rolled back quickly.",
    "project": "demo",
}
MEMORY_TITLE = "Offline response preference"
MEMORY_CONTENT = "For deployment help, prefer concise commands with a rollback example."
QUERY = "Safely reverse software rollout"
MEMORY_QUERY = "deployment help concise commands rollback example"
PROJECT = "demo"
TOKEN_BUDGET = 1024


def _is_nonempty_string(value: Any) -> bool:
    return isinstance(value, str) and bool(value.strip())


def assert_offline_results(
    search: Any,
    context: Any,
    remembered: Any,
    recalled: Any,
    memory_context: Any,
) -> dict[str, Any]:
    """Validate search, context, and explicit-memory output from Cortana CLI."""
    assert isinstance(search, list) and search, "search output must be a non-empty evidence array"
    for item in search:
        assert isinstance(item, dict), "search entries must be evidence objects"
        score = item.get("score")
        assert isinstance(score, (int, float)) and not isinstance(score, bool)
        assert math.isfinite(score), "search score must be finite"
    matching = [
        item
        for item in search
        if isinstance(item, dict)
        and item.get("source") == DOCUMENT["source"]
        and item.get("source_id") == DOCUMENT["source_id"]
        and item.get("title") == DOCUMENT["title"]
        and item.get("content") == DOCUMENT["content"]
    ]
    assert matching, "search must return the synthetic document identity and title"
    for item in matching:
        rank = item.get("semantic_rank")
        assert isinstance(rank, int) and not isinstance(rank, bool) and rank > 0, (
            "source evidence must have a positive semantic rank"
        )
        assert item.get("lexical_rank") is None, (
            "the semantic acceptance query must have no lexical match"
        )

    assert isinstance(context, dict), "context output must be a JSON object"
    assert _is_nonempty_string(context.get("contract_version")), "context contract version missing"
    assert _is_nonempty_string(context.get("context_bundle_id")), "context bundle id missing"
    digest = context.get("canonical_digest")
    assert isinstance(digest, str) and re.fullmatch(r"[0-9a-f]{64}", digest), (
        "context digest invalid"
    )
    evidence = context.get("evidence")
    assert isinstance(evidence, list) and evidence, "context must include source evidence"
    document_indices = [
        index
        for index, item in enumerate(evidence, start=1)
        if isinstance(item, dict)
        and item.get("source") == DOCUMENT["source"]
        and item.get("source_id") == DOCUMENT["source_id"]
        and item.get("title") == DOCUMENT["title"]
        and item.get("content") == DOCUMENT["content"]
    ]
    assert document_indices, "context evidence must cite the synthetic document"
    context_text = context.get("context")
    assert isinstance(context_text, str) and any(
        f"### [{index}] Evidence" in context_text for index in document_indices
    ), "context text must number the synthetic document as source evidence"
    assert DOCUMENT["content"] in context_text, (
        "context text must contain the full synthetic source body"
    )
    metrics = context.get("metrics")
    assert isinstance(metrics, dict), "context metrics missing"
    retrieved = metrics.get("retrieved")
    included = metrics.get("included")
    estimated = metrics.get("estimated_tokens")
    maximum = metrics.get("max_tokens")
    assert isinstance(retrieved, int) and retrieved > 0, "context retrieved count must be positive"
    assert isinstance(included, int) and 0 < included <= retrieved, "context included count invalid"
    assert isinstance(estimated, int) and estimated >= 0, "context token estimate invalid"
    assert isinstance(maximum, int) and 0 < maximum <= TOKEN_BUDGET, "context token budget exceeded"
    assert estimated <= maximum, "estimated context tokens exceed the declared budget"
    assert context.get("token_budget") == maximum, "context token budget metadata disagrees"

    assert isinstance(remembered, dict), "remember output must be a memory record"
    memory_id = remembered.get("id")
    assert _is_nonempty_string(memory_id), "remembered memory id missing"
    assert remembered.get("title") == MEMORY_TITLE, "remembered memory title mismatch"
    assert remembered.get("content") == MEMORY_CONTENT, "remembered memory content mismatch"
    assert remembered.get("project") == PROJECT, "remembered memory project mismatch"

    assert isinstance(recalled, list) and any(
        isinstance(item, dict)
        and item.get("id") == memory_id
        and item.get("title") == MEMORY_TITLE
        and item.get("content") == MEMORY_CONTENT
        and item.get("project") == PROJECT
        for item in recalled
    ), "recall output must contain the remembered record with flattened memory fields"

    assert isinstance(memory_context, dict), "memory context output must be a JSON object"
    memories = memory_context.get("memories")
    assert isinstance(memories, list) and any(
        isinstance(item, dict)
        and item.get("id") == memory_id
        and item.get("title") == MEMORY_TITLE
        and item.get("content") == MEMORY_CONTENT
        for item in memories
    ), "context memory must use flattened MemorySearchResult fields and match the remembered id"
    memory_context_text = memory_context.get("context")
    assert isinstance(memory_context_text, str) and re.search(
        r"### \[memory \d+\] Agent memory", memory_context_text
    ), "context must mark agent memory separately from cited source evidence"
    assert MEMORY_CONTENT in memory_context_text, (
        "context must contain the full remembered memory body"
    )

    return {
        "passed": True,
        "document": {"source": DOCUMENT["source"], "source_id": DOCUMENT["source_id"]},
        "memory_id": memory_id,
        "evidence_count": len(evidence),
        "memory_count": len(memories),
        "token_budget": maximum,
    }
