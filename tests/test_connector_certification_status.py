from __future__ import annotations

import dataclasses
from typing import cast

import pytest

from cortana.connectors.certification import (
    BUILTIN_MANIFESTS,
    RunStatus,
    SupportStatus,
    fixture_run,
    validate_run,
)


def test_validation_rejects_unknown_run_status() -> None:
    manifest = BUILTIN_MANIFESTS["external-reference"]
    run = fixture_run("external-reference", "partial")
    run = dataclasses.replace(run, status=cast(RunStatus, "unknown"))

    with pytest.raises(RuntimeError, match="run status is invalid"):
        validate_run(manifest, run)


def test_validation_rejects_unknown_support_status() -> None:
    manifest = dataclasses.replace(
        BUILTIN_MANIFESTS["external-reference"], status=cast(SupportStatus, "unknown")
    )
    run = fixture_run("external-reference", "succeeded")

    with pytest.raises(RuntimeError, match="support status is invalid"):
        validate_run(manifest, run)


def test_certification_requires_each_named_scenario_to_return_its_status() -> None:
    from cortana.connectors.certification import certify, fixture_scenarios

    scenarios = dict(fixture_scenarios("external-reference"))
    for name in ("cancelled", "revoked", "rate_limited"):
        scenarios[name] = scenarios["partial"]

    report = certify(BUILTIN_MANIFESTS["external-reference"], scenarios)

    assert not report.approved
    for name in ("cancelled", "revoked", "rate_limited"):
        assert not report.checks[f"scenario_{name}"]
