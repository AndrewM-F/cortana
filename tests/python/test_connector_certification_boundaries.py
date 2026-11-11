from __future__ import annotations

import dataclasses
import datetime as dt
import os

import pytest

from cortana.connectors import certification
from cortana.connectors.certification import (
    BUILTIN_MANIFESTS,
    ConnectorRun,
    certify,
    certify_builtin,
    fixture_run,
    fixture_scenarios,
    reference_documents,
    validate_run,
)
from cortana.connectors.model import Document


def run_with_documents(documents: tuple[Document, ...], **changes: object) -> ConnectorRun:
    baseline = fixture_run("external-reference", "succeeded")
    output_bytes = sum(len(document.as_json().encode()) + 1 for document in documents)
    return dataclasses.replace(
        baseline,
        documents=documents,
        progress_documents=len(documents),
        progress_bytes=output_bytes,
        stdout_bytes=output_bytes,
        **changes,
    )


def unique_documents(count: int) -> tuple[Document, ...]:
    original = fixture_run("external-reference", "succeeded").documents[0]
    return tuple(
        dataclasses.replace(original, source_id=f"fixture:item-{index}") for index in range(count)
    )


@pytest.mark.parametrize(
    ("changes", "message"),
    [
        ({"enabled_by_default": True}, "disabled by default"),
        ({"connector_id": "x"}, "connector_id is invalid"),
        ({"version": ""}, "manifest is incomplete"),
        ({"capabilities": ()}, "manifest is incomplete"),
        ({"package": ""}, "manifest is incomplete"),
    ],
)
def test_validation_rejects_incomplete_or_unsafe_manifests(
    changes: dict[str, object], message: str
) -> None:
    manifest = dataclasses.replace(BUILTIN_MANIFESTS["external-reference"], **changes)

    with pytest.raises(RuntimeError, match=message):
        validate_run(manifest, fixture_run("external-reference", "succeeded"))


def test_validation_requires_timezone_aware_ordered_timestamps() -> None:
    manifest = BUILTIN_MANIFESTS["external-reference"]
    run = fixture_run("external-reference", "succeeded")

    with pytest.raises(RuntimeError, match="timezone aware"):
        validate_run(
            manifest, dataclasses.replace(run, started_at=run.started_at.replace(tzinfo=None))
        )
    with pytest.raises(RuntimeError, match="precede its start"):
        validate_run(
            manifest,
            dataclasses.replace(run, completed_at=run.started_at - dt.timedelta(seconds=1)),
        )


@pytest.mark.parametrize("field", ["deletion_count", "stdout_bytes", "stderr_bytes"])
def test_validation_rejects_negative_telemetry_counters(field: str) -> None:
    run = fixture_run("external-reference", "succeeded")

    with pytest.raises(RuntimeError, match="telemetry counters cannot be negative"):
        validate_run(
            BUILTIN_MANIFESTS["external-reference"], dataclasses.replace(run, **{field: -1})
        )


def test_validation_checks_exact_document_and_jsonl_budgets(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    manifest = BUILTIN_MANIFESTS["external-reference"]
    documents = unique_documents(2)
    run = run_with_documents(documents)

    monkeypatch.setattr(certification, "MAX_DOCUMENTS", len(documents))
    assert validate_run(manifest, run).reconcile_allowed
    monkeypatch.setattr(certification, "MAX_DOCUMENTS", len(documents) - 1)
    with pytest.raises(RuntimeError, match="document budget"):
        validate_run(manifest, run)

    monkeypatch.setattr(certification, "MAX_DOCUMENTS", len(documents))
    line_size = max(len(document.as_json().encode()) for document in documents)
    monkeypatch.setattr(certification, "MAX_LINE_BYTES", line_size)
    assert validate_run(manifest, run).reconcile_allowed
    monkeypatch.setattr(certification, "MAX_LINE_BYTES", line_size - 1)
    with pytest.raises(RuntimeError, match="line budget"):
        validate_run(manifest, run)

    monkeypatch.setattr(certification, "MAX_LINE_BYTES", line_size)
    monkeypatch.setattr(certification, "MAX_BYTES", run.progress_bytes)
    assert validate_run(manifest, run).reconcile_allowed
    monkeypatch.setattr(certification, "MAX_BYTES", run.progress_bytes - 1)
    with pytest.raises(RuntimeError, match="byte budget"):
        validate_run(manifest, run)


@pytest.mark.parametrize(
    "document",
    [
        dataclasses.replace(fixture_run("external-reference", "succeeded").documents[0], source=""),
        dataclasses.replace(
            fixture_run("external-reference", "succeeded").documents[0], source_id=""
        ),
        dataclasses.replace(
            fixture_run("external-reference", "succeeded").documents[0], content="  \n"
        ),
    ],
)
def test_validation_rejects_incomplete_documents(document: Document) -> None:
    with pytest.raises(RuntimeError, match="incomplete Document"):
        validate_run(
            BUILTIN_MANIFESTS["external-reference"],
            run_with_documents((document,)),
        )


@pytest.mark.parametrize("acl", [("",), (None,)])
def test_validation_rejects_empty_or_non_string_acl_scopes(acl: tuple[object, ...]) -> None:
    original = fixture_run("external-reference", "succeeded").documents[0]
    document = dataclasses.replace(original, acl=acl)  # type: ignore[arg-type]

    with pytest.raises(RuntimeError, match="invalid ACL"):
        validate_run(BUILTIN_MANIFESTS["external-reference"], run_with_documents((document,)))


@pytest.mark.parametrize(
    "content",
    [
        "Authorization: Bearer fixture-token",
        '"refresh_token":"fixture-token"',
        '"client_secret":"fixture-secret"',
    ],
)
def test_validation_rejects_credential_shaped_output(content: str) -> None:
    original = fixture_run("external-reference", "succeeded").documents[0]
    document = dataclasses.replace(original, content=content)

    with pytest.raises(RuntimeError, match="credential-shaped"):
        validate_run(BUILTIN_MANIFESTS["external-reference"], run_with_documents((document,)))


@pytest.mark.parametrize(
    "path",
    ["file:///Users/person/private.txt", "/Users/person/private.txt", "/home/person/private.txt"],
)
def test_validation_rejects_private_absolute_paths(path: str) -> None:
    original = fixture_run("external-reference", "succeeded").documents[0]
    document = dataclasses.replace(original, uri=path)

    with pytest.raises(RuntimeError, match="private absolute path"):
        validate_run(BUILTIN_MANIFESTS["external-reference"], run_with_documents((document,)))


@pytest.mark.parametrize(
    ("changes", "message"),
    [
        ({"progress_documents": 2}, "progress counters"),
        ({"progress_bytes": 0}, "progress counters"),
        ({"stdout_bytes": 0}, "stdout measurement"),
        ({"stderr_bytes": 1}, "stderr measurement"),
    ],
)
def test_validation_requires_exact_progress_and_diagnostic_measurements(
    changes: dict[str, int], message: str
) -> None:
    run = fixture_run("external-reference", "succeeded")

    with pytest.raises(RuntimeError, match=message):
        validate_run(BUILTIN_MANIFESTS["external-reference"], dataclasses.replace(run, **changes))


def test_validation_keeps_snapshot_completeness_and_cancellation_status_consistent() -> None:
    manifest = BUILTIN_MANIFESTS["external-reference"]
    succeeded = fixture_run("external-reference", "succeeded")
    partial = fixture_run("external-reference", "partial")

    with pytest.raises(RuntimeError, match="succeeded run"):
        validate_run(manifest, dataclasses.replace(partial, complete=True))
    with pytest.raises(RuntimeError, match="cancellation status"):
        validate_run(manifest, dataclasses.replace(succeeded, cancelled=True))


@pytest.mark.parametrize("source", ["slack", "discord"])
def test_reference_connector_documents_use_real_normalizers(source: str) -> None:
    documents = reference_documents(source)

    assert len(documents) == 1
    assert documents[0].source == source
    assert documents[0].content


def test_certification_rejects_missing_or_failing_scenarios() -> None:
    manifest = BUILTIN_MANIFESTS["external-reference"]
    scenarios = dict(fixture_scenarios("external-reference"))
    scenarios.pop("partial")
    missing_report = certify(manifest, scenarios)

    assert not missing_report.approved
    assert not missing_report.checks["required_scenarios"]
    assert not missing_report.checks["failures_do_not_reconcile"]
    assert all(missing_report.checks[f"scenario_{name}"] for name in scenarios)

    scenarios = dict(fixture_scenarios("external-reference"))
    scenarios["revoked"] = lambda: (_ for _ in ()).throw(ValueError("fixture failure"))
    failed_report = certify(manifest, scenarios)
    assert not failed_report.approved
    assert not failed_report.checks["scenario_revoked"]
    assert not failed_report.checks["failures_do_not_reconcile"]


@pytest.mark.parametrize("field", ["source_id", "content"])
def test_certification_rejects_nondeterministic_complete_output(field: str) -> None:
    manifest = BUILTIN_MANIFESTS["external-reference"]
    scenarios = dict(fixture_scenarios("external-reference"))
    base = fixture_run("external-reference", "succeeded").documents[0]
    call_count = 0

    def nondeterministic_complete() -> ConnectorRun:
        nonlocal call_count
        call_count += 1
        value = f"different-{call_count}"
        document = dataclasses.replace(base, **{field: value})
        return run_with_documents((document,))

    scenarios["complete"] = nondeterministic_complete
    report = certify(manifest, scenarios)

    assert not report.approved
    assert not report.checks["identity_deterministic"]
    assert report.checks["complete_reconciles"]


def test_rejected_and_unknown_builtin_connectors_cannot_be_approved() -> None:
    rejected = dataclasses.replace(BUILTIN_MANIFESTS["external-reference"], status="rejected")
    report = certify(rejected, fixture_scenarios("external-reference"))

    assert all(report.checks.values())
    assert report.support_status == "rejected"
    assert not report.approved
    with pytest.raises(RuntimeError, match="unknown certification manifest"):
        certify_builtin("unknown")


def test_certification_fixture_restores_preexisting_environment_value(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    monkeypatch.setenv("CORTANA_CERT_FIXTURE_TOKEN", "caller-token")

    with certification._temporary_environment("CORTANA_CERT_FIXTURE_TOKEN", "fixture-token"):
        assert os.environ["CORTANA_CERT_FIXTURE_TOKEN"] == "fixture-token"

    assert os.environ["CORTANA_CERT_FIXTURE_TOKEN"] == "caller-token"


def test_certification_jsonl_is_line_delimited_and_empty_for_no_documents() -> None:
    documents = unique_documents(2)

    assert certification.jsonl(documents) == "".join(
        f"{document.as_json()}\n" for document in documents
    )
    assert certification.jsonl(()) == ""
