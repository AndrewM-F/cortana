from __future__ import annotations

import dataclasses
import os
import threading
from concurrent.futures import ThreadPoolExecutor
from typing import cast

import pytest

from cortana.connectors.certification import (
    BUILTIN_MANIFESTS,
    RunStatus,
    SupportStatus,
    _temporary_environment,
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


@pytest.mark.parametrize("original", [None, "operator-sentinel"])
def test_fixture_environment_serializes_overlapping_threads(
    monkeypatch: pytest.MonkeyPatch, original: str | None
) -> None:
    name = "CORTANA_CERT_SLACK_TOKEN"
    if original is None:
        monkeypatch.delenv(name, raising=False)
    else:
        monkeypatch.setenv(name, original)
    first_entered = threading.Event()
    second_attempted = threading.Event()
    second_entered = threading.Event()
    release_first = threading.Event()

    def first() -> None:
        with _temporary_environment(name, "first-fixture"):
            first_entered.set()
            assert release_first.wait(timeout=5)
            assert os.environ.get(name) == "first-fixture"

    def second() -> None:
        assert first_entered.wait(timeout=5)
        second_attempted.set()
        with _temporary_environment(name, "second-fixture"):
            second_entered.set()
            assert os.environ.get(name) == "second-fixture"

    with ThreadPoolExecutor(max_workers=2) as pool:
        first_future = pool.submit(first)
        second_future = pool.submit(second)
        try:
            assert second_attempted.wait(timeout=5)
            assert not second_entered.wait(timeout=0.1)
        finally:
            release_first.set()
        first_future.result(timeout=5)
        second_future.result(timeout=5)
    assert second_entered.is_set()
    assert os.environ.get(name) == original


@pytest.mark.parametrize("original", [None, "operator-sentinel"])
def test_fixture_environment_restores_nested_exception(
    monkeypatch: pytest.MonkeyPatch, original: str | None
) -> None:
    name = "CORTANA_CERT_SLACK_TOKEN"
    if original is None:
        monkeypatch.delenv(name, raising=False)
    else:
        monkeypatch.setenv(name, original)
    with _temporary_environment(name, "outer-fixture"):
        with (
            pytest.raises(RuntimeError, match="synthetic failure"),
            _temporary_environment(name, "inner-fixture"),
        ):
            assert os.environ[name] == "inner-fixture"
            raise RuntimeError("synthetic failure")
        assert os.environ[name] == "outer-fixture"
    assert os.environ.get(name) == original
