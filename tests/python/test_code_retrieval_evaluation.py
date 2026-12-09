from __future__ import annotations

import importlib.util
import json
from pathlib import Path
from types import ModuleType

import pytest


def load_evaluator() -> ModuleType:
    path = Path("scripts/eval/evaluate-code-retrieval.py")
    spec = importlib.util.spec_from_file_location("evaluate_code_retrieval", path)
    assert spec and spec.loader
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


def test_code_strategy_decision_is_measured_and_activation_gated() -> None:
    module = load_evaluator()
    manifest = json.loads(Path("eval/code-retrieval-v1.json").read_text(encoding="utf-8"))
    report = module.evaluate(manifest)
    selected = report["results"][report["selected_strategy"]]
    assert selected["recall_at_3"] == 1.0
    assert selected["mrr"] >= report["results"]["shared_text_embedding"]["mrr"]
    assert selected["span_correctness"] == 1.0
    assert selected["cache_reuse"] == 1.0
    assert selected["index_bytes"] > 0
    assert report["resource_budget_pass"]
    assert report["migration_cost"]["documents_scanned"] == len(manifest["documents"])
    assert report["migration_cost"]["documents_reembedded"] == 0
    assert report["activation"]["approved_roots_required"]
    assert report["activation"]["sampled_non_reconciling_trial_required"]
    assert report["activation"]["second_embedding_generation"] is False


def _manifest_for(path: Path, fragment: str, symbol: str) -> dict[str, object]:
    return {
        "documents": [
            {"id": "doc", "path": str(path), "symbol": symbol, "expected_fragment": fragment}
        ]
    }


def test_declaration_is_located_by_fragment_regardless_of_line_shifts(tmp_path: Path) -> None:
    module = load_evaluator()
    source = tmp_path / "lib.rs"
    for padding in ("", "// moved\n// again\n"):
        source.write_text(
            f"{padding}use std::fmt;\n\npub fn ünïcode_relations() {{}}\n", encoding="utf-8"
        )
        manifest = _manifest_for(source, "pub fn ünïcode_relations", "ünïcode_relations")
        [document] = module.materialize_documents(manifest)
        assert document["line"] == padding.count("\n") + 3
        span = document["span"]
        encoded = document["source"].encode()
        assert encoded[span["start_byte"] : span["end_byte"]] == "ünïcode_relations".encode()
        assert module.span_is_correct(document)


def test_missing_or_ambiguous_fragment_is_rejected(tmp_path: Path) -> None:
    module = load_evaluator()
    source = tmp_path / "lib.rs"
    source.write_text("pub fn other() {}\n")
    with pytest.raises(ValueError, match="occurs 0 times"):
        module.materialize_documents(_manifest_for(source, "pub fn target", "target"))
    source.write_text("pub fn target() {}\nfn x() {}\npub fn target() {}\npub fn target_two() {}\n")
    with pytest.raises(ValueError, match="occurs 2 times"):
        module.materialize_documents(_manifest_for(source, "pub fn target", "target"))
    with pytest.raises(ValueError, match="does not contain its symbol"):
        module.materialize_documents(_manifest_for(source, "pub fn target", "missing"))
