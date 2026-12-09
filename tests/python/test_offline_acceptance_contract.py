from __future__ import annotations

import copy
import sys
from pathlib import Path

import pytest

sys.path.insert(0, str(Path(__file__).parents[2]))

from scripts.eval.offline_acceptance_contract import (
    DOCUMENT,
    MEMORY_CONTENT,
    MEMORY_TITLE,
    PROJECT,
    QUERY,
    TOKEN_BUDGET,
    assert_offline_results,
)


def result_fixtures() -> tuple[dict, dict, dict, list, dict]:
    search = [
        {
            "source": DOCUMENT["source"],
            "source_id": DOCUMENT["source_id"],
            "title": DOCUMENT["title"],
            "content": DOCUMENT["content"],
            "score": 0.875,
            "semantic_rank": 1,
            "lexical_rank": None,
        }
    ]
    context = {
        "contract_version": "cortana.context.v1",
        "context_bundle_id": "ctx_fixture",
        "canonical_digest": "a" * 64,
        "token_budget": TOKEN_BUDGET,
        "query": QUERY,
        "context": "# Cortana evidence context\n\n### [1] Evidence\n" + DOCUMENT["content"],
        "evidence": copy.deepcopy(search),
        "metrics": {
            "retrieved": 1,
            "included": 1,
            "estimated_tokens": 120,
            "max_tokens": TOKEN_BUDGET,
        },
    }
    remembered = {
        "id": "mem_fixture_1",
        "title": MEMORY_TITLE,
        "content": MEMORY_CONTENT,
        "project": PROJECT,
    }
    recalled = [
        {
            **remembered,
            "lexical_score": -1.25,
            "relevance_score": 0.91,
        }
    ]
    memory_context = {
        **context,
        "memories": copy.deepcopy(recalled),
        "context": context["context"] + "\n\n### [memory 1] Agent memory\n" + MEMORY_CONTENT,
    }
    return search, context, remembered, recalled, memory_context


def test_accepts_real_cli_json_and_returns_bounded_acceptance_summary() -> None:
    search, context, remembered, recalled, memory_context = result_fixtures()

    report = assert_offline_results(search, context, remembered, recalled, memory_context)

    assert report["passed"] is True
    assert report["document"] == {
        "source": DOCUMENT["source"],
        "source_id": DOCUMENT["source_id"],
    }
    assert report["memory_id"] == remembered["id"]


@pytest.mark.parametrize(
    "field,value", [("source", "wrong-source"), ("source_id", "wrong-id"), ("title", "wrong-title")]
)
def test_rejects_search_results_for_another_document(field: str, value: str) -> None:
    search, context, remembered, recalled, memory_context = result_fixtures()
    search[0][field] = value

    with pytest.raises(AssertionError):
        assert_offline_results(search, context, remembered, recalled, memory_context)


def test_rejects_search_result_with_wrong_source_content() -> None:
    search, context, remembered, recalled, memory_context = result_fixtures()
    search[0]["content"] = ""

    with pytest.raises(AssertionError):
        assert_offline_results(search, context, remembered, recalled, memory_context)


@pytest.mark.parametrize("score", [float("nan"), float("inf"), float("-inf"), "high"])
def test_rejects_invalid_search_scores(score: object) -> None:
    search, context, remembered, recalled, memory_context = result_fixtures()
    search[0]["score"] = score

    with pytest.raises(AssertionError):
        assert_offline_results(search, context, remembered, recalled, memory_context)


def test_rejects_context_without_a_cited_source_heading() -> None:
    search, context, remembered, recalled, memory_context = result_fixtures()
    context["context"] = context["context"].replace("### [1] Evidence", "Evidence")

    with pytest.raises(AssertionError):
        assert_offline_results(search, context, remembered, recalled, memory_context)


def test_rejects_context_citing_a_different_document() -> None:
    search, context, remembered, recalled, memory_context = result_fixtures()
    context["evidence"][0]["source_id"] = "another-runbook"

    with pytest.raises(AssertionError):
        assert_offline_results(search, context, remembered, recalled, memory_context)


def test_rejects_context_evidence_with_wrong_source_content() -> None:
    search, context, remembered, recalled, memory_context = result_fixtures()
    context["evidence"][0]["content"] = "wrong document body"

    with pytest.raises(AssertionError):
        assert_offline_results(search, context, remembered, recalled, memory_context)


def test_rejects_context_heading_without_full_source_body() -> None:
    search, context, remembered, recalled, memory_context = result_fixtures()
    context["context"] = "### [1] Evidence\nBlue green deployments use two environments."

    with pytest.raises(AssertionError):
        assert_offline_results(search, context, remembered, recalled, memory_context)


def test_rejects_context_exceeding_its_declared_token_budget() -> None:
    search, context, remembered, recalled, memory_context = result_fixtures()
    context["metrics"]["estimated_tokens"] = TOKEN_BUDGET + 1

    with pytest.raises(AssertionError):
        assert_offline_results(search, context, remembered, recalled, memory_context)


def test_rejects_memory_context_using_nested_instead_of_flattened_memory_json() -> None:
    search, context, remembered, recalled, memory_context = result_fixtures()
    memory = memory_context["memories"][0]
    memory_context["memories"] = [{"memory": memory}]

    with pytest.raises(AssertionError):
        assert_offline_results(search, context, remembered, recalled, memory_context)


def test_rejects_recalled_memory_that_does_not_match_remembered_record() -> None:
    search, context, remembered, recalled, memory_context = result_fixtures()
    recalled[0]["id"] = "another-memory"

    with pytest.raises(AssertionError):
        assert_offline_results(search, context, remembered, recalled, memory_context)


def test_rejects_memory_context_for_a_different_memory_identity() -> None:
    search, context, remembered, recalled, memory_context = result_fixtures()
    memory_context["memories"][0]["id"] = "another-memory"

    with pytest.raises(AssertionError):
        assert_offline_results(search, context, remembered, recalled, memory_context)


def test_rejects_memory_heading_without_full_memory_body() -> None:
    search, context, remembered, recalled, memory_context = result_fixtures()
    memory_context["context"] = "### [memory 1] Agent memory\n(no body)"

    with pytest.raises(AssertionError):
        assert_offline_results(search, context, remembered, recalled, memory_context)


@pytest.mark.parametrize("rank", [None, 0, -1, True, "1"])
def test_rejects_source_evidence_without_a_valid_semantic_rank(rank: object) -> None:
    search, context, remembered, recalled, memory_context = result_fixtures()
    search[0]["semantic_rank"] = rank
    with pytest.raises(AssertionError, match="semantic"):
        assert_offline_results(search, context, remembered, recalled, memory_context)


def test_rejects_an_acceptance_query_answered_by_lexical_matching() -> None:
    search, context, remembered, recalled, memory_context = result_fixtures()
    search[0]["lexical_rank"] = 1
    with pytest.raises(AssertionError, match="lexical"):
        assert_offline_results(search, context, remembered, recalled, memory_context)
