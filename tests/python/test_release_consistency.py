from __future__ import annotations

import importlib.util
from pathlib import Path

import pytest

ROOT = Path(__file__).resolve().parents[2]
SCRIPT = ROOT / "scripts" / "check-release-consistency.py"

spec = importlib.util.spec_from_file_location("check_release_consistency", SCRIPT)
assert spec is not None and spec.loader is not None
module = importlib.util.module_from_spec(spec)
spec.loader.exec_module(module)


def test_repository_versions_are_consistent() -> None:
    assert module.main() == 0


def test_current_release_matches_all_versioned_project_manifests() -> None:
    versions = module.project_release_versions()

    assert versions
    assert set(versions.values()) == {module.current_release_version()}


def test_release_bound_evidence_fixtures_match_current_release() -> None:
    versions = module.release_bound_fixture_versions()

    assert versions
    assert set(versions.values()) == {module.current_release_version()}


def test_current_release_requires_a_semantic_version(tmp_path: Path) -> None:
    (tmp_path / ".release-please-manifest.json").write_text('{".": "next"}', encoding="utf-8")

    with pytest.raises(AssertionError):
        module.current_release_version(tmp_path)


def test_repository_check_rejects_a_stale_project_manifest(monkeypatch: pytest.MonkeyPatch) -> None:
    versions = module.project_release_versions()
    versions["Web app"] = "0.56.2"
    monkeypatch.setattr(module, "project_release_versions", lambda: versions)

    assert module.main() == 1


def test_repository_check_rejects_a_stale_release_bound_fixture(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    versions = module.release_bound_fixture_versions()
    versions["Live evaluation manifest"] = "0.56.2"
    monkeypatch.setattr(module, "release_bound_fixture_versions", lambda: versions)

    assert module.main() == 1
