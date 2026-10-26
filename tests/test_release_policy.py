"""Offline release policy controls; no live release mutations."""

import importlib.util
from datetime import datetime, timezone
from pathlib import Path

import pytest

ROOT = Path(__file__).resolve().parents[1]
spec = importlib.util.spec_from_file_location("release_policy", ROOT / "scripts/release-policy.py")
policy = importlib.util.module_from_spec(spec)
spec.loader.exec_module(policy)

NOW = datetime(2026, 10, 26, 12, tzinfo=timezone.utc)


@pytest.fixture(autouse=True)
def stub_trusted_planner_for_receipt_tests(monkeypatch, request):
    # Receipt/recovery tests isolate their own API stubs. The ancestry control
    # below exercises the real planner separately with adversarial API results.
    monkeypatch.setenv("SOURCE_SHA", "a" * 40)
    if request.node.name not in {
        "test_resolve_main_ancestor_commit_requires_main_ancestry_and_rejects_moved_tags",
        "test_moved_tag_after_build_prevents_payload_and_manifest_upload",
    }:
        monkeypatch.setattr(
            policy, "resolve_main_ancestor_commit", lambda repo, tag, expected=None: "a" * 40
        )


def release(tag, published="2026-10-26T10:00:00Z", prerelease=True, **extra):
    return dict(
        tag_name=tag, published_at=published, prerelease=prerelease, **{"draft": False, **extra}
    )


def test_daily_identity_is_date_keyed_and_dev_is_never_a_daily():
    assert policy.daily_tag("0.70.4", NOW) == policy.daily_tag("0.70.4", NOW.replace(hour=23))
    assert policy.is_daily(policy.daily_tag("0.70.4", NOW))
    assert not policy.is_daily("v0.70.4-dev.12")
    with pytest.raises(ValueError):
        policy.daily_tag("0.70.4-dev.1", NOW)


def test_promotion_requires_96_hours_since_actual_promotion():
    old = release(
        "v0.70.3-daily.20743",
        "2026-10-20T10:00:00Z",
        False,
        body="<!-- cortana-stable-at:2026-10-24T12:00:00Z -->",
    )
    tip = release("v0.70.4-daily.20752")
    assert policy.promotion_candidates([tip, old], NOW) == []
    old["body"] = "<!-- cortana-stable-at:2026-10-22T12:00:00Z -->"
    assert policy.promotion_candidates([tip, old], NOW) == [tip]


def test_candidate_batch_ignores_cleared_dev_and_drafts():
    stable = release("v0.70.3", "2026-10-20T10:00:00Z", False)
    tip = release("v0.70.4-daily.20752")
    dev = release("v0.70.4-dev.100", prerelease=False)
    draft = release("v0.70.5-daily.20753", draft=True)
    assert policy.promotion_candidates([dev, draft, tip, stable], NOW) == [tip]


def test_unqualified_newest_daily_does_not_hide_qualified_daily():
    releases = [
        release("v0.70.4-daily.20752"),
        release("v0.70.4-daily.20751", "2026-10-25T10:00:00Z"),
    ]
    calls = []

    def qualified(candidate):
        calls.append(candidate["tag_name"])
        return candidate is releases[1]

    assert policy.select_qualified(releases, qualified) is releases[1]
    assert calls == [r["tag_name"] for r in releases]


def test_cleanup_includes_every_older_release_even_dev_but_never_deletes():
    selected = release("v0.70.4-daily.20752")
    older_dev = release("v0.70.4-dev.99", "2026-10-25T11:00:00Z")
    older_other = release("experiment", "2026-10-25T12:00:00Z")
    newer = release("v0.70.4-dev.101", "2026-10-26T11:00:00Z")
    assert policy.older_prereleases([selected, older_dev, older_other, newer], selected) == [
        older_dev,
        older_other,
    ]
    older_dev["prerelease"] = older_other["prerelease"] = False
    assert policy.older_prereleases([selected, older_dev, older_other, newer], selected) == []


def test_full_qualification_rejects_incomplete_empty_and_dev_assets():
    tag = "v0.70.4-daily.20752"
    assets = [dict(name=n, size=1) for n in policy.required_assets(tag)]
    assert policy.assets_complete(dict(assets=assets), tag)
    for omitted in policy.required_assets(tag):
        assert not policy.assets_complete(
            dict(assets=[a for a in assets if a["name"] != omitted]), tag
        )
    assets[0]["size"] = 0
    assert not policy.assets_complete(dict(assets=assets), tag)
    assert not policy.is_daily("v0.70.4-dev.999")


def test_dispatch_dedup_requires_complete_matching_successful_run():
    tag = "v0.70.4-daily.20752"
    marker = dict(
        version=2,
        tag=tag,
        sha="a" * 40,
        workflow_sha="a" * 40,
        run_id=123,
        run_attempt=1,
        platforms=["macos", "windows", "linux"],
    )
    run = dict(
        id=123,
        run_attempt=1,
        conclusion="success",
        status="completed",
        head_sha="a" * 40,
        path=".github/workflows/release-assets.yml",
        event="workflow_dispatch",
    )
    assert policy.valid_qualification(marker, run, tag, "a" * 40)
    for key, bad in [
        ("conclusion", "failure"),
        ("head_sha", "b" * 40),
        ("path", ".github/workflows/other.yml"),
        ("event", "pull_request"),
    ]:
        assert not policy.valid_qualification(marker, {**run, key: bad}, tag, "a" * 40)
    assert not policy.valid_qualification({**marker, "platforms": ["macos"]}, run, tag, "a" * 40)
    assert not policy.valid_qualification({**marker, "tag": "v0.1.0"}, run, tag, "a" * 40)


def test_daily_retry_reuses_one_date_identity_across_source_versions(tmp_path, monkeypatch):
    import json
    import sys

    existing = release(policy.daily_tag("0.69.0", datetime.now(timezone.utc)))
    monkeypatch.chdir(tmp_path)
    config = tmp_path / "apps/desktop/src-tauri/tauri.conf.json"
    config.parent.mkdir(parents=True)
    config.write_text(json.dumps(dict(version="0.70.4")))
    monkeypatch.setenv("GITHUB_REPOSITORY", "adea-ai/cortana")
    monkeypatch.setattr(sys, "argv", ["release-policy.py", "daily"])
    calls = []

    def gh(*args):
        calls.append(args)
        return json.dumps([[existing]]) if args[0] == "api" else ""

    monkeypatch.setattr(policy, "gh", gh)
    policy.main()
    policy.main()
    assert not any(c[:2] == ("release", "create") for c in calls)
    dispatches = [c for c in calls if c[:2] == ("workflow", "run")]
    assert len(dispatches) == 2
    assert all(f"tag={existing['tag_name']}" in c for c in dispatches)


def test_successful_publication_deduplicates_and_promotion_resumes_cleanup(tmp_path, monkeypatch):
    import json
    import sys

    tag = "v0.70.4-daily.20752"
    selected, marker, run, receipt, archive, artifact = qualification_fixture(tag)
    old = release("v0.70.3-dev.12", "2026-10-20T00:00:00Z")
    rows = [selected, old]
    sha = marker["sha"]
    monkeypatch.setenv("GITHUB_REPOSITORY", "adea-ai/cortana")
    monkeypatch.setenv("RUNNER_TEMP", str(tmp_path))
    monkeypatch.setenv("RELEASE_TAG", tag)
    monkeypatch.setenv("VERSION_OVERRIDE", tag[1:])
    monkeypatch.setenv("GITHUB_OUTPUT", str(tmp_path / "output"))
    calls = []

    def gh(*args):
        calls.append(args)
        if args[-1].endswith("/artifacts?per_page=100"):
            return json.dumps([dict(artifacts=[artifact])])
        if "--paginate" in args:
            return json.dumps([rows])
        if args[:2] == ("api", f"repos/adea-ai/cortana/commits/{tag}"):
            return json.dumps(dict(sha=sha))
        if args[:2] == ("api", "repos/adea-ai/cortana/actions/runs/123/attempts/1"):
            return json.dumps(run)
        if args[:2] == ("release", "edit"):
            row = next(r for r in rows if r["tag_name"] == args[2])
            row["prerelease"] = False
            if "--notes-file" in args:
                row["body"] = Path(args[args.index("--notes-file") + 1]).read_text()
            return ""
        raise AssertionError(args)

    monkeypatch.setattr(
        policy, "gh_bytes", lambda *args: archive if args[1].endswith("/zip") else receipt
    )
    monkeypatch.setattr(policy, "gh", gh)
    monkeypatch.setattr(sys, "argv", ["release-policy.py", "inspect"])
    policy.main()
    assert (
        tmp_path / "output"
    ).read_text() == "source_sha=" + "a" * 40 + "\nbuild=false\nverify_only=false\n"
    assert not any(c[:2] == ("workflow", "run") for c in calls)
    # Simulate a selected stable whose first metadata edit succeeded and whose
    # older-release cleanup was interrupted. The next run must finish it.
    selected["prerelease"] = False
    selected["body"] = f"<!-- cortana-stable-at:{datetime.now(timezone.utc).isoformat()} -->"
    monkeypatch.setattr(sys, "argv", ["release-policy.py", "promote"])
    policy.main()
    edits = [c for c in calls if c[:2] == ("release", "edit")]
    assert edits[0][2] == old["tag_name"]
    assert "--latest=false" in edits[0]
    assert edits[-1][2] == tag and "--latest" in edits[-1]
    count = len(edits)
    policy.main()
    assert len([c for c in calls if c[:2] == ("release", "edit")]) == count + 1
    assert not any("delete" in c or "--cleanup-tag" in c for c in calls)


def test_cleanup_orders_releases_published_in_the_same_second():
    selected = release("v0.70.4-daily.20752", id=20)
    older = release("v0.70.4-dev.99", id=19)
    newer = release("v0.70.4-dev.100", id=21)
    assert policy.older_prereleases([older, selected, newer], selected) == [older]


def evidence_release(tag="v0.70.4-daily.20752"):
    return release(
        tag,
        assets=[
            dict(
                name=name,
                id=index + 1,
                size=10,
                digest="sha256:" + f"{index:064x}",
                url=f"https://api.example/{name}",
            )
            for index, name in enumerate(sorted(policy.required_assets(tag)))
        ],
    )


def test_qualification_binds_ids_digests_manifest_and_signatures():
    import copy

    tag = "v0.70.4-daily.20752"
    current = evidence_release(tag)
    evidence = policy.asset_evidence(current, tag)
    assert set(evidence) == policy.required_assets(tag) - {"release-qualified.json"}
    for name in evidence:
        replacement = copy.deepcopy(current)
        item = next(a for a in replacement["assets"] if a["name"] == name)
        item["id"] += 1000
        assert policy.asset_evidence(replacement, tag) != evidence
        item["id"] -= 1000
        item["digest"] = "sha256:" + "f" * 64
        assert policy.asset_evidence(replacement, tag) != evidence
        del item["digest"]
        with pytest.raises(ValueError):
            policy.asset_evidence(replacement, tag)


def test_attempt_identity_cannot_follow_the_mutable_current_run():
    tag = "v0.70.4-daily.20752"
    marker = dict(
        version=2,
        tag=tag,
        sha="a" * 40,
        workflow_sha="b" * 40,
        run_id=123,
        run_attempt=1,
        platforms=["macos", "windows", "linux"],
    )
    attempt_one = dict(
        id=123,
        run_attempt=1,
        conclusion="success",
        status="completed",
        head_sha="b" * 40,
        path=".github/workflows/release-assets.yml",
        event="workflow_dispatch",
    )
    assert policy.valid_qualification(marker, attempt_one, tag, "a" * 40)
    assert not policy.valid_qualification(marker, {**attempt_one, "run_attempt": 2}, tag, "a" * 40)
    assert not policy.valid_qualification(marker, {**attempt_one, "id": 456}, tag, "a" * 40)
    assert not policy.valid_qualification(
        marker, {**attempt_one, "status": "in_progress", "conclusion": None}, tag, "a" * 40
    )
    assert not policy.valid_qualification(
        {**marker, "run_attempt": None}, attempt_one, tag, "a" * 40
    )


def qualification_fixture(tag="v0.70.4-daily.20752"):
    import hashlib
    import io
    import json
    import zipfile

    current = evidence_release(tag)
    marker = dict(
        version=2,
        tag=tag,
        sha="a" * 40,
        workflow_sha="b" * 40,
        run_id=123,
        run_attempt=1,
        platforms=["macos", "windows", "linux"],
        assets=policy.asset_evidence(current, tag),
    )
    run = dict(
        id=123,
        run_attempt=1,
        conclusion="success",
        status="completed",
        head_sha="b" * 40,
        path=".github/workflows/release-assets.yml",
        event="workflow_dispatch",
    )
    receipt = (json.dumps(marker) + "\n").encode()
    asset = next(a for a in current["assets"] if a["name"] == "release-qualified.json")
    asset.update(size=len(receipt), digest="sha256:" + hashlib.sha256(receipt).hexdigest())
    buffer = io.BytesIO()
    with zipfile.ZipFile(buffer, "w") as archive:
        archive.writestr("release-qualified.json", receipt)
    archive = buffer.getvalue()
    artifact = dict(
        id=77,
        name="release-qualification-123-1",
        expired=False,
        size_in_bytes=len(archive),
        digest="sha256:" + hashlib.sha256(archive).hexdigest(),
        workflow_run=dict(id=123, head_sha="b" * 40),
    )
    return current, marker, run, receipt, archive, artifact


def test_same_run_rerun_and_new_dispatch_keep_prior_attempt_qualified(tmp_path, monkeypatch):
    import json
    import sys

    current, marker, attempt, receipt, archive, artifact = qualification_fixture()
    calls = []

    def gh(*args):
        calls.append(args)
        if args[-1].endswith("/artifacts?per_page=100"):
            return json.dumps([dict(artifacts=[artifact])])
        if "--paginate" in args:
            return json.dumps([[current]])
        if args[1].endswith("/attempts/1"):
            return json.dumps(attempt)
        if "/commits/" in args[1]:
            return json.dumps(dict(sha=marker["sha"]))
        raise AssertionError(f"mutable current-run lookup or mutation: {args}")

    monkeypatch.setattr(policy, "gh", gh)
    monkeypatch.setattr(
        policy, "gh_bytes", lambda *args: archive if args[1].endswith("/zip") else receipt
    )
    monkeypatch.setenv("GITHUB_REPOSITORY", "adea-ai/cortana")
    monkeypatch.setenv("RELEASE_TAG", current["tag_name"])
    monkeypatch.setenv("VERSION_OVERRIDE", current["tag_name"][1:])
    monkeypatch.setattr(sys, "argv", ["release-policy.py", "inspect"])
    for run_id, run_attempt in [(123, 2), (456, 1)]:
        monkeypatch.setenv("GITHUB_RUN_ID", str(run_id))
        monkeypatch.setenv("GITHUB_RUN_ATTEMPT", str(run_attempt))
        output = tmp_path / f"{run_id}-{run_attempt}"
        monkeypatch.setenv("GITHUB_OUTPUT", str(output))
        policy.main()
        assert output.read_text() == "source_sha=" + "a" * 40 + "\nbuild=false\nverify_only=false\n"
    assert any(c[1].endswith("/attempts/1") for c in calls if len(c) > 1)
    assert not any(c[:2] == ("workflow", "run") or c[:2] == ("release", "upload") for c in calls)


def test_replacements_missing_digest_and_forged_mutable_receipt_fail_closed(monkeypatch):
    import copy
    import hashlib
    import json

    current, marker, attempt, receipt, archive, artifact = qualification_fixture()
    state = dict(receipt=receipt, artifact=artifact, archive=archive)

    def gh(*args):
        if args[-1].endswith("/artifacts?per_page=100"):
            return json.dumps([dict(artifacts=[state["artifact"]])])
        if args[1].endswith("/attempts/1"):
            return json.dumps(attempt)
        if "/commits/" in args[1]:
            return json.dumps(dict(sha=marker["sha"]))
        raise AssertionError(args)

    monkeypatch.setattr(policy, "gh", gh)
    monkeypatch.setattr(
        policy,
        "gh_bytes",
        lambda *args: state["archive"] if args[1].endswith("/zip") else state["receipt"],
    )
    assert policy.qualification_is_valid("adea-ai/cortana", current)
    for name in marker["assets"]:
        for field, changed in [("id", 999999), ("digest", "sha256:" + "f" * 64), ("digest", None)]:
            altered = copy.deepcopy(current)
            asset = next(a for a in altered["assets"] if a["name"] == name)
            asset[field] = changed
            assert not policy.qualification_is_valid("adea-ai/cortana", altered)
    altered = copy.deepcopy(current)
    next(a for a in altered["assets"] if a["name"] == "latest.json")["id"] += 1000
    forged = {**marker, "assets": policy.asset_evidence(altered, marker["tag"])}
    state["receipt"] = (json.dumps(forged) + "\n").encode()
    receipt_asset = next(a for a in altered["assets"] if a["name"] == "release-qualified.json")
    receipt_asset.update(
        size=len(state["receipt"]), digest="sha256:" + hashlib.sha256(state["receipt"]).hexdigest()
    )
    assert not policy.qualification_is_valid("adea-ai/cortana", altered)
    state["receipt"] = receipt
    state["archive"] = archive + b"tampering"
    assert not policy.qualification_is_valid("adea-ai/cortana", current)
    state["archive"] = archive
    state["artifact"] = {**artifact, "expired": True}
    assert not policy.qualification_is_valid("adea-ai/cortana", current)


def test_assets_cannot_change_between_strict_verification_and_receipt():
    import copy

    current = evidence_release()
    tag = current["tag_name"]
    snapshot = policy.asset_evidence(current, tag)
    assert policy.verified_asset_evidence(current, tag, snapshot) == snapshot
    replacement = copy.deepcopy(current)
    next(a for a in replacement["assets"] if a["name"] == "latest.json")["id"] += 1_000
    with pytest.raises(ValueError, match="changed during strict verification"):
        policy.verified_asset_evidence(replacement, tag, snapshot)


def test_invalid_existing_receipt_holds_instead_of_clobbering_assets(tmp_path, monkeypatch):
    import json
    import sys

    current = evidence_release()
    calls = []

    def gh(*args):
        calls.append(args)
        assert args[0] == "api"
        return json.dumps([[current]])

    monkeypatch.setattr(policy, "gh", gh)
    monkeypatch.setattr(policy, "qualification_is_valid", lambda *args: False)
    monkeypatch.setattr(policy, "verification_only_recovery_available", lambda *args: False)
    monkeypatch.setenv("GITHUB_REPOSITORY", "adea-ai/cortana")
    monkeypatch.setenv("RELEASE_TAG", current["tag_name"])
    monkeypatch.setenv("VERSION_OVERRIDE", current["tag_name"][1:])
    monkeypatch.setenv("GITHUB_OUTPUT", str(tmp_path / "output"))
    monkeypatch.setattr(sys, "argv", ["release-policy.py", "inspect"])
    with pytest.raises(SystemExit, match="refusing to clobber"):
        policy.main()
    assert len(calls) == 1
    assert not (tmp_path / "output").exists()


def test_qualification_rejects_an_unrecorded_tooling_checkout(tmp_path, monkeypatch):
    import json
    import sys

    current = evidence_release()
    monkeypatch.setenv("GITHUB_REPOSITORY", "adea-ai/cortana")
    monkeypatch.setenv("GITHUB_SHA", "b" * 40)
    monkeypatch.setenv("RELEASE_TAG", current["tag_name"])
    monkeypatch.setenv("RUNNER_TEMP", str(tmp_path))
    monkeypatch.setattr(sys, "argv", ["release-policy.py", "qualify"])
    monkeypatch.setattr(policy, "gh", lambda *args: json.dumps([[current]]))
    monkeypatch.setattr(policy.subprocess, "run", lambda *args, **kwargs: None)
    monkeypatch.setattr(policy.subprocess, "check_output", lambda *args, **kwargs: "a" * 40)
    with pytest.raises(SystemExit, match="tooling checkout does not match"):
        policy.main()
    assert not (tmp_path / "release-qualified.json").exists()


def test_qualify_records_the_verified_snapshot_and_exact_attempt(tmp_path, monkeypatch):
    import json
    import sys

    current = evidence_release()
    snapshot = policy.asset_evidence(current, current["tag_name"])
    (tmp_path / "verified-assets.json").write_text(json.dumps(snapshot))
    for name, value in dict(
        GITHUB_REPOSITORY="adea-ai/cortana",
        GITHUB_SHA="b" * 40,
        GITHUB_RUN_ID="123",
        GITHUB_RUN_ATTEMPT="3",
        RELEASE_TAG=current["tag_name"],
        RUNNER_TEMP=str(tmp_path),
    ).items():
        monkeypatch.setenv(name, value)
    monkeypatch.setattr(sys, "argv", ["release-policy.py", "qualify"])
    calls = []

    def gh(*args):
        calls.append(args)
        return json.dumps([[current]]) if args[0] == "api" else ""

    monkeypatch.setattr(policy, "gh", gh)
    monkeypatch.setattr(policy.subprocess, "run", lambda *args, **kwargs: None)
    monkeypatch.setattr(
        policy.subprocess,
        "check_output",
        lambda args, **kwargs: "b" * 40 if args[-1] == "HEAD" else "a" * 40,
    )
    policy.main()
    marker = json.loads((tmp_path / "release-qualified.json").read_text())
    assert marker["assets"] == snapshot
    assert marker["workflow_sha"] == "b" * 40
    assert marker["sha"] == "a" * 40
    assert marker["run_attempt"] == 3
    assert marker["version"] == 2
    assert calls[-1][:3] == ("release", "upload", current["tag_name"])


@pytest.mark.parametrize(
    "failure", ["after_receipt_upload", "artifact_upload", "same_run_rerun", "new_dispatch"]
)
def test_unchanged_payloads_recover_with_verification_only(tmp_path, monkeypatch, failure):
    import json
    import sys

    current, marker, attempt, receipt, archive, artifact = qualification_fixture()
    attempt.update(conclusion="failure")
    snapshot_archive, snapshot_artifact = snapshot_fixture(marker)
    calls = []

    def gh(*args):
        calls.append(args)
        if args[-1].endswith("/artifacts?per_page=100"):
            return json.dumps([dict(artifacts=[snapshot_artifact])])
        if "--paginate" in args:
            return json.dumps([[current]])
        if args[1].endswith("/attempts/1"):
            return json.dumps(attempt)
        if "/commits/" in args[1]:
            return json.dumps(dict(sha=marker["sha"]))
        raise AssertionError(f"payload rebuild/publication is forbidden: {args}")

    monkeypatch.setattr(policy, "gh", gh)
    monkeypatch.setattr(
        policy, "gh_bytes", lambda *args: snapshot_archive if args[1].endswith("/zip") else receipt
    )
    monkeypatch.setenv("GITHUB_REPOSITORY", "adea-ai/cortana")
    monkeypatch.setenv("RELEASE_TAG", current["tag_name"])
    monkeypatch.setenv("VERSION_OVERRIDE", current["tag_name"][1:])
    monkeypatch.setenv("GITHUB_OUTPUT", str(tmp_path / "output"))
    monkeypatch.setenv("GITHUB_RUN_ID", "456" if failure == "new_dispatch" else "123")
    monkeypatch.setenv("GITHUB_RUN_ATTEMPT", "1" if failure == "new_dispatch" else "2")
    monkeypatch.setattr(sys, "argv", ["release-policy.py", "inspect"])
    policy.main()
    assert (
        tmp_path / "output"
    ).read_text() == "source_sha=" + "a" * 40 + "\nbuild=false\nverify_only=true\n"
    assert not any(c[:2] == ("release", "upload") or c[:2] == ("workflow", "run") for c in calls)


def snapshot_fixture(marker):
    import hashlib
    import io
    import json
    import zipfile

    buffer = io.BytesIO()
    with zipfile.ZipFile(buffer, "w") as archive:
        archive.writestr("verified-assets.json", json.dumps(marker["assets"]) + "\n")
    archive = buffer.getvalue()
    artifact = dict(
        id=78,
        name="release-assets-123-1",
        expired=False,
        size_in_bytes=len(archive),
        digest="sha256:" + hashlib.sha256(archive).hexdigest(),
        workflow_run=dict(id=123, head_sha=marker["workflow_sha"]),
    )
    return archive, artifact


@pytest.mark.parametrize(("new_run", "new_attempt"), [(123, 2), (456, 1)])
def test_verification_only_recovery_creates_valid_new_attempt_without_payload_uploads(
    tmp_path, monkeypatch, new_run, new_attempt
):
    import hashlib
    import io
    import json
    import sys
    import zipfile

    current, original, failed, receipt, unused, unused_artifact = qualification_fixture()
    failed["conclusion"] = "failure"
    snapshot, snapshot_artifact = snapshot_fixture(original)
    payloads = policy.asset_evidence(current, current["tag_name"])
    state = dict(
        receipt=receipt,
        artifacts=[snapshot_artifact],
        archives={78: snapshot},
        runs={(123, 1): failed},
    )
    uploads = []

    def gh(*args):
        endpoint = args[-1]
        if endpoint.endswith("/artifacts?per_page=100"):
            run_id = int(endpoint.split("/runs/")[1].split("/")[0])
            return json.dumps(
                [
                    dict(
                        artifacts=[
                            a for a in state["artifacts"] if a["workflow_run"]["id"] == run_id
                        ]
                    )
                ]
            )
        if "--paginate" in args:
            return json.dumps([[current]])
        if args[:2] == ("release", "upload"):
            uploads.append(args)
            state["receipt"] = Path(args[3]).read_bytes()
            asset = next(a for a in current["assets"] if a["name"] == "release-qualified.json")
            asset.update(
                size=len(state["receipt"]),
                digest="sha256:" + hashlib.sha256(state["receipt"]).hexdigest(),
            )
            return ""
        if "/attempts/" in args[1]:
            run_id, attempt = args[1].split("/runs/")[1].split("/attempts/")
            return json.dumps(state["runs"][(int(run_id), int(attempt))])
        if "/commits/" in args[1]:
            return json.dumps(dict(sha=original["sha"]))
        raise AssertionError(args)

    def binary(*args):
        if args[1].endswith("/zip"):
            return state["archives"][int(args[1].split("/artifacts/")[1].split("/")[0])]
        return state["receipt"]

    monkeypatch.setattr(policy, "gh", gh)
    monkeypatch.setattr(policy, "gh_bytes", binary)
    for name, value in dict(
        GITHUB_REPOSITORY="adea-ai/cortana",
        GITHUB_SHA="c" * 40,
        RELEASE_TAG=current["tag_name"],
        VERSION_OVERRIDE=current["tag_name"][1:],
        GITHUB_RUN_ID=str(new_run),
        GITHUB_RUN_ATTEMPT=str(new_attempt),
        GITHUB_OUTPUT=str(tmp_path / "output"),
        RUNNER_TEMP=str(tmp_path),
        VERIFY_ONLY="true",
    ).items():
        monkeypatch.setenv(name, value)
    monkeypatch.setattr(sys, "argv", ["release-policy.py", "inspect"])
    policy.main()
    assert (
        tmp_path / "output"
    ).read_text() == "source_sha=" + "a" * 40 + "\nbuild=false\nverify_only=true\n"
    monkeypatch.setattr(sys, "argv", ["release-policy.py", "snapshot"])
    policy.main()
    assert json.loads((tmp_path / "verified-assets.json").read_text()) == payloads
    monkeypatch.setattr(policy.subprocess, "run", lambda *args, **kwargs: None)
    monkeypatch.setattr(
        policy.subprocess,
        "check_output",
        lambda args, **kwargs: "c" * 40 if args[-1] == "HEAD" else original["sha"],
    )
    # Strict verification is exercised by the published-asset fixture suite;
    # this tests its post-success receipt publication and new attempt binding.
    monkeypatch.setattr(sys, "argv", ["release-policy.py", "qualify"])
    policy.main()
    marker = json.loads(state["receipt"])
    assert (marker["run_id"], marker["run_attempt"]) == (new_run, new_attempt)
    assert marker["assets"] == payloads == policy.asset_evidence(current, current["tag_name"])
    assert len(uploads) == 1 and Path(uploads[0][3]).name == "release-qualified.json"
    buffer = io.BytesIO()
    with zipfile.ZipFile(buffer, "w") as archive:
        archive.writestr("release-qualified.json", state["receipt"])
    archive = buffer.getvalue()
    state["archives"][80] = archive
    state["artifacts"].append(
        dict(
            id=80,
            name=f"release-qualification-{new_run}-{new_attempt}",
            expired=False,
            size_in_bytes=len(archive),
            digest="sha256:" + hashlib.sha256(archive).hexdigest(),
            workflow_run=dict(id=new_run, head_sha="c" * 40),
        )
    )
    state["runs"][(new_run, new_attempt)] = dict(
        id=new_run,
        run_attempt=new_attempt,
        status="completed",
        conclusion="success",
        head_sha="c" * 40,
        path=".github/workflows/release-assets.yml",
        event="workflow_dispatch",
    )
    assert policy.qualification_is_valid("adea-ai/cortana", current)


def test_recovery_rejects_changed_payloads_even_if_mutable_receipt_is_forged(monkeypatch):
    import copy
    import hashlib
    import json

    current, marker, failed, receipt, unused, unused_artifact = qualification_fixture()
    failed["conclusion"] = "failure"
    snapshot, artifact = snapshot_fixture(marker)
    state = dict(receipt=receipt)

    def gh(*args):
        if args[-1].endswith("/artifacts?per_page=100"):
            return json.dumps([dict(artifacts=[artifact])])
        if "/attempts/" in args[1]:
            return json.dumps(failed)
        if "/commits/" in args[1]:
            return json.dumps(dict(sha=marker["sha"]))
        raise AssertionError(args)

    monkeypatch.setattr(policy, "gh", gh)
    monkeypatch.setattr(
        policy, "gh_bytes", lambda *args: snapshot if args[1].endswith("/zip") else state["receipt"]
    )
    assert policy.verification_only_recovery_available("adea-ai/cortana", current)
    for name in marker["assets"]:
        changed = copy.deepcopy(current)
        next(a for a in changed["assets"] if a["name"] == name)["id"] += 1000
        assert not policy.verification_only_recovery_available("adea-ai/cortana", changed)
        forged = {**marker, "assets": policy.asset_evidence(changed, marker["tag"])}
        state["receipt"] = (json.dumps(forged) + "\n").encode()
        next(a for a in changed["assets"] if a["name"] == "release-qualified.json").update(
            size=len(state["receipt"]),
            digest="sha256:" + hashlib.sha256(state["receipt"]).hexdigest(),
        )
        assert not policy.verification_only_recovery_available("adea-ai/cortana", changed)
        state["receipt"] = receipt


def test_resolve_main_ancestor_commit_requires_main_ancestry_and_rejects_moved_tags(monkeypatch):
    import json

    source, workflow = "a" * 40, "b" * 40
    monkeypatch.setenv("GITHUB_EVENT_NAME", "workflow_dispatch")
    monkeypatch.setenv("GITHUB_REF", "refs/heads/main")
    monkeypatch.setenv("GITHUB_SHA", workflow)
    state = {"source": source, "status": "ahead"}

    def api(*args):
        endpoint = args[-1]
        if "/commits/" in endpoint:
            return json.dumps({"sha": state["source"]})
        assert endpoint.endswith(f"{state['source']}...{workflow}")
        return json.dumps({"status": state["status"], "base_commit": {"sha": state["source"]}})

    monkeypatch.setattr(policy, "gh", api)
    assert policy.resolve_main_ancestor_commit("adea-ai/cortana", "v0.70.5-dev.1") == source
    assert policy.resolve_main_ancestor_commit("adea-ai/cortana", "v0.70.5-dev.1", source) == source
    state.update(source=workflow, status="identical")
    assert policy.resolve_main_ancestor_commit("adea-ai/cortana", "v0.70.5-dev.1") == workflow
    state.update(source=source, status="diverged")
    with pytest.raises(ValueError, match="not an ancestor"):
        policy.resolve_main_ancestor_commit("adea-ai/cortana", "v0.70.5-dev.1")
    state["status"] = "behind"
    with pytest.raises(ValueError, match="not an ancestor"):
        policy.resolve_main_ancestor_commit("adea-ai/cortana", "v0.70.5-dev.1")
    state.update(source="c" * 40, status="ahead")
    with pytest.raises(ValueError, match="moved"):
        policy.resolve_main_ancestor_commit("adea-ai/cortana", "v0.70.5-dev.1", source)
    monkeypatch.setenv("GITHUB_REF", "refs/heads/feature")
    with pytest.raises(ValueError, match="main-branch"):
        policy.resolve_main_ancestor_commit("adea-ai/cortana", "v0.70.5-dev.1")
    monkeypatch.setenv("GITHUB_REF", "refs/heads/main")
    monkeypatch.setenv("GITHUB_EVENT_NAME", "push")
    with pytest.raises(ValueError, match="main-branch"):
        policy.resolve_main_ancestor_commit("adea-ai/cortana", "v0.70.5-dev.1")


def test_moved_tag_after_build_prevents_payload_and_manifest_upload(monkeypatch, tmp_path):
    import json

    original, moved, workflow = "a" * 40, "c" * 40, "b" * 40
    monkeypatch.setenv("GITHUB_EVENT_NAME", "workflow_dispatch")
    monkeypatch.setenv("GITHUB_REF", "refs/heads/main")
    monkeypatch.setenv("GITHUB_SHA", workflow)
    state = {"sha": original, "uploads": []}

    def gh(*args):
        if args[:2] == ("release", "upload"):
            state["uploads"].append(args)
            return ""
        if "/commits/" in args[-1]:
            return json.dumps({"sha": state["sha"]})
        return json.dumps({"status": "ahead", "base_commit": {"sha": state["sha"]}})

    monkeypatch.setattr(policy, "gh", gh)
    assert policy.resolve_main_ancestor_commit("adea-ai/cortana", "v0.70.5-dev.1") == original
    payload = tmp_path / "payload.tar.gz"
    manifest = tmp_path / "latest.json"
    payload.write_text("built payload")
    manifest.write_text("candidate manifest")
    state["sha"] = moved
    for path in (payload, manifest):
        with pytest.raises(ValueError, match="moved"):
            policy.publish_assets("adea-ai/cortana", "v0.70.5-dev.1", original, [str(path)])
    assert state["uploads"] == []
    state["sha"] = original
    policy.publish_assets("adea-ai/cortana", "v0.70.5-dev.1", original, [str(payload)])
    assert len(state["uploads"]) == 1


def test_desktop_publication_preserves_tauri_mac_asset_names(monkeypatch, tmp_path):
    import json
    import sys

    version = "0.70.5-dev.1"
    files = [
        tmp_path / f"Cortana_{version}_aarch64.dmg",
        tmp_path / "Cortana.app.tar.gz",
        tmp_path / "Cortana.app.tar.gz.sig",
    ]
    for path in files:
        path.write_bytes(b"built")
    captured = []

    def gh(*args):
        assert args[:2] == ("release", "upload")
        captured.extend(Path(path).name for path in args[3 : args.index("--repo")])
        return ""

    monkeypatch.setattr(policy, "gh", gh)
    for name, value in {
        "GITHUB_REPOSITORY": "adea-ai/cortana",
        "RELEASE_TAG": f"v{version}",
        "RUNNER_TEMP": str(tmp_path),
        "CORTANA_DESKTOP_TARGET": "aarch64-apple-darwin",
        "ARTIFACTS_JSON": json.dumps([str(path) for path in files]),
    }.items():
        monkeypatch.setenv(name, value)
    monkeypatch.setattr(sys, "argv", ["release-policy.py", "publish-desktop"])
    policy.main()
    assert set(captured) == {
        f"Cortana_{version}_aarch64.dmg",
        f"Cortana_{version}_aarch64.app.tar.gz",
        f"Cortana_{version}_aarch64.app.tar.gz.sig",
    }
