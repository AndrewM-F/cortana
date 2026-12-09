from __future__ import annotations

import importlib.util
from pathlib import Path

import pytest

ROOT = Path(__file__).resolve().parents[2]
SCRIPT = ROOT / "scripts" / "release" / "check-release-consistency.py"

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


def test_shared_notice_guard_rejects_stale_version_or_wrong_lock(tmp_path: Path) -> None:
    (tmp_path / "apps/web").mkdir(parents=True)
    (tmp_path / "apps/web/package.json").write_text(
        '{"dependencies":{"@adea-ai/ui":"1.2.3","@adea-ai/themes":"4.5.6"}}',
        encoding="utf-8",
    )
    notice = tmp_path / "NOTICE"
    lock = tmp_path / "bun.lock"
    labels = "# @adea-ai/ui 1.2.3 published dist/NOTICE\n# @adea-ai/themes 4.5.6 published NOTICE\n"
    resolved = (
        '    "@adea-ai/ui": ["@adea-ai/ui@1.2.3", "", {}, "digest"],\n'
        '    "@adea-ai/themes": ["@adea-ai/themes@4.5.6", "", {}, "digest"],\n'
    )
    notice.write_text(labels, encoding="utf-8")
    lock.write_text(resolved, encoding="utf-8")
    module.verify_shared_notice_versions(tmp_path)

    notice.write_text(labels.replace("4.5.6", "4.5.5"), encoding="utf-8")
    with pytest.raises(AssertionError, match="NOTICE must name @adea-ai/themes"):
        module.verify_shared_notice_versions(tmp_path)

    notice.write_text(labels, encoding="utf-8")
    lock.write_text(resolved.replace("1.2.3", "1.2.2"), encoding="utf-8")
    with pytest.raises(AssertionError, match=r"bun\.lock must resolve"):
        module.verify_shared_notice_versions(tmp_path)


def test_only_the_web_workspace_release_marker_satisfies_the_guard() -> None:
    pattern = module.re.compile(
        module.BUN_WORKSPACE_VERSION_PATTERN.format(workspace="apps/web", name="@cortana/web")
    )
    marker = '      "version": "0.91.0", // x-release-please-version\n'
    native = '    "apps/web": {\n      "name": "@cortana/web",\n' + marker
    assert pattern.search(native)
    misplaced = native.replace(" // x-release-please-version", "") + (
        '    "apps/unrelated": {\n      "name": "@cortana/unrelated",\n' + marker
    )
    assert not pattern.search(misplaced)
