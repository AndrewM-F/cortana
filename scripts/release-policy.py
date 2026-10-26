"""Daily artifact identity, immutable qualification and metadata-only promotion."""

from __future__ import annotations

import argparse
import hashlib
import io
import json
import os
import re
import shutil
import subprocess
import tempfile
import zipfile
from datetime import datetime, timezone
from pathlib import Path

CORE = r"(?:0|[1-9][0-9]*)\.(?:0|[1-9][0-9]*)\.(?:0|[1-9][0-9]*)"
DAILY = re.compile(rf"v{CORE}-daily\.(0|[1-9][0-9]*)")
STABLE = re.compile(rf"v{CORE}(?:-daily\.(?:0|[1-9][0-9]*))?")
STAMP = re.compile(r"<!-- cortana-stable-at:([^ ]+) -->")


def timestamp(value):
    return datetime.fromisoformat(value.replace("Z", "+00:00"))


def daily_tag(version, now):
    if not re.fullmatch(CORE, version):
        raise ValueError("daily source version must be plain SemVer")
    day = (now.astimezone(timezone.utc).date() - datetime(1970, 1, 1).date()).days
    return f"v{version}-daily.{day}"


def is_daily(tag):
    return DAILY.fullmatch(tag) is not None


def required_assets(tag):
    version = tag.removeprefix("v")
    bundles = [
        f"Cortana_{version}_aarch64.app.tar.gz",
        f"Cortana_{version}_amd64.AppImage",
        f"Cortana_{version}_amd64.deb",
        f"Cortana-{version}-1.x86_64.rpm",
        f"Cortana_{version}_x64-setup.exe",
        f"Cortana_{version}_x64_en-US.msi",
    ]
    core = [
        f"cortana-{tag}-{target}.tar.gz"
        for target in ("aarch64-apple-darwin", "x86_64-unknown-linux-gnu")
    ]
    if "-dev." in tag:
        bundles = bundles[:1]
        core = core[:1]
    return {
        "latest.json",
        "release-qualified.json",
        f"Cortana_{version}_aarch64.dmg",
        *bundles,
        *(n + ".sig" for n in bundles),
        *core,
        *(n + ".sha256" for n in core),
    }


def assets_complete(release, tag):
    sizes = {a["name"]: a.get("size", 0) for a in release.get("assets", [])}
    return all(sizes.get(n, 0) > 0 for n in required_assets(tag))


def promotion_candidates(releases, now):
    stable = [
        r
        for r in releases
        if not r["draft"] and not r["prerelease"] and STABLE.fullmatch(r["tag_name"])
    ]
    previous = max(stable, key=lambda r: r["published_at"], default=None)
    if previous:
        match = STAMP.search(previous.get("body") or "")
        anchor = timestamp(match[1] if match else previous["published_at"])
    else:
        dailies = [
            timestamp(r["published_at"])
            for r in releases
            if not r["draft"] and is_daily(r["tag_name"])
        ]
        if not dailies:
            return []
        anchor = min(dailies)
    if (now - anchor).total_seconds() < 96 * 3600:
        return []
    return sorted(
        [
            r
            for r in releases
            if not r["draft"]
            and r["prerelease"]
            and is_daily(r["tag_name"])
            and (previous is None or r["published_at"] > previous["published_at"])
        ],
        key=lambda r: r["published_at"],
        reverse=True,
    )


def select_qualified(candidates, qualified):
    return next((r for r in candidates if qualified(r)), None)


def release_order(release):
    return release["published_at"], release.get("id", 0)


def older_prereleases(releases, selected):
    return [
        r
        for r in releases
        if not r["draft"]
        and r["prerelease"]
        and r["tag_name"] != selected["tag_name"]
        and release_order(r) < release_order(selected)
    ]


def asset_evidence(release, tag):
    required = required_assets(tag) - {"release-qualified.json"}
    evidence = {}
    ids = set()
    for asset in release.get("assets", []):
        name = asset.get("name")
        if name not in required:
            continue
        identity = asset.get("id")
        digest = asset.get("digest")
        size = asset.get("size", 0)
        if (
            type(identity) is not int
            or identity <= 0
            or identity in ids
            or name in evidence
            or not isinstance(digest, str)
            or re.fullmatch(r"sha256:[a-f0-9]{64}", digest) is None
            or type(size) is not int
            or size <= 0
        ):
            raise ValueError(f"missing or invalid immutable asset evidence: {name}")
        ids.add(identity)
        evidence[name] = dict(id=identity, size=size, sha256=digest.removeprefix("sha256:"))
    if set(evidence) != required:
        raise ValueError("incomplete required artifact evidence")
    return evidence


def verified_asset_evidence(release, tag, before_verification):
    current = asset_evidence(release, tag)
    if current != before_verification:
        raise ValueError("release assets changed during strict verification")
    return current


def valid_qualification_identity(marker, run, tag, sha):
    return (
        marker.get("version") == 2
        and marker.get("tag") == tag
        and marker.get("sha") == sha
        and marker.get("platforms")
        == (["macos"] if "-dev." in tag else ["macos", "windows", "linux"])
        and type(marker.get("run_attempt")) is int
        and marker["run_attempt"] > 0
        and run.get("id") == marker.get("run_id")
        and run.get("run_attempt") == marker["run_attempt"]
        and run.get("head_sha") == marker.get("workflow_sha")
        and run.get("path") == ".github/workflows/release-assets.yml"
        and run.get("event") == "workflow_dispatch"
    )


def valid_qualification(marker, run, tag, sha):
    return (
        valid_qualification_identity(marker, run, tag, sha)
        and run.get("conclusion") == "success"
        and run.get("status") == "completed"
    )


def immutable_evidence_file(repo, marker, purpose, filename):
    # Upload-artifact stores an immutable per-attempt copy. A mutable release
    # receipt alone could be replaced together with the assets it describes.
    run_id, attempt = int(marker["run_id"]), int(marker["run_attempt"])
    name = f"{purpose}-{run_id}-{attempt}"
    pages = json.loads(
        gh(
            "api",
            "--paginate",
            "--slurp",
            f"repos/{repo}/actions/runs/{run_id}/artifacts?per_page=100",
        )
    )
    matches = [a for page in pages for a in page["artifacts"] if a["name"] == name]
    if len(matches) != 1:
        return None
    artifact = matches[0]
    if (
        artifact.get("expired") is not False
        or not 0 < artifact.get("size_in_bytes", 0) <= 1024 * 1024
        or artifact.get("workflow_run", {}).get("id") != run_id
        or artifact.get("workflow_run", {}).get("head_sha") != marker["workflow_sha"]
    ):
        return None
    archive = gh_bytes("api", f"repos/{repo}/actions/artifacts/{int(artifact['id'])}/zip")
    if (
        len(archive) > 1024 * 1024
        or artifact.get("digest") != "sha256:" + hashlib.sha256(archive).hexdigest()
    ):
        return None
    with zipfile.ZipFile(io.BytesIO(archive)) as bundle:
        if bundle.namelist() != [filename]:
            return None
        if bundle.getinfo(filename).file_size > 256 * 1024:
            return None
        return bundle.read(filename)


def immutable_receipt_matches(repo, marker, receipt):
    return (
        immutable_evidence_file(repo, marker, "release-qualification", "release-qualified.json")
        == receipt
    )


def immutable_snapshot_matches(repo, marker):
    evidence = immutable_evidence_file(repo, marker, "release-assets", "verified-assets.json")
    return evidence is not None and json.loads(evidence) == marker.get("assets")


def matching_release_receipt(repo, release):
    tag = release["tag_name"]
    if not assets_complete(release, tag):
        return None
    try:
        sha = json.loads(gh("api", f"repos/{repo}/commits/{tag}"))["sha"]
        asset = next(a for a in release["assets"] if a["name"] == "release-qualified.json")
        if not 0 < asset.get("size", 0) <= 256 * 1024:
            return None
        receipt = gh_bytes("api", asset["url"], "-H", "Accept: application/octet-stream")
        if asset.get("digest") != "sha256:" + hashlib.sha256(receipt).hexdigest():
            return None
        marker = json.loads(receipt)
        run = json.loads(
            gh(
                "api",
                f"repos/{repo}/actions/runs/{int(marker['run_id'])}/attempts/{int(marker['run_attempt'])}",
            )
        )
        if not valid_qualification_identity(marker, run, tag, sha) or marker.get(
            "assets"
        ) != asset_evidence(release, tag):
            return None
        return marker, run, receipt, sha
    except (subprocess.CalledProcessError, ValueError, KeyError, StopIteration, TypeError):
        return None


def verification_only_recovery_available(repo, release):
    evidence = matching_release_receipt(repo, release)
    if evidence is None:
        return False
    marker = evidence[0]
    try:
        # The pre-verification snapshot was uploaded immutably before any
        # strict checks or release receipt. It survives a failed final upload
        # and prevents a forged mutable receipt from authorizing replacements.
        return immutable_snapshot_matches(repo, marker)
    except (subprocess.CalledProcessError, ValueError, KeyError, TypeError, zipfile.BadZipFile):
        return False


def qualification_is_valid(repo, release):
    evidence = matching_release_receipt(repo, release)
    if evidence is None:
        return False
    marker, run, receipt, sha = evidence
    try:
        return valid_qualification(
            marker, run, release["tag_name"], sha
        ) and immutable_receipt_matches(repo, marker, receipt)
    except (subprocess.CalledProcessError, ValueError, KeyError, TypeError, zipfile.BadZipFile):
        return False


def gh_bytes(*args):
    return subprocess.check_output(["gh", *args])


def gh(*args):
    return subprocess.check_output(["gh", *args], text=True).strip()


def resolve_main_ancestor_commit(repo, tag, expected=None):
    """Resolve a tag against the trusted dispatched main revision; reject movement."""
    if (
        os.environ.get("GITHUB_EVENT_NAME") != "workflow_dispatch"
        or os.environ.get("GITHUB_REF") != "refs/heads/main"
    ):
        raise ValueError("release assets require a main-branch workflow dispatch")
    workflow_sha = os.environ.get("GITHUB_SHA", "")
    if not re.fullmatch(r"[0-9a-f]{40}", workflow_sha):
        raise ValueError("invalid workflow revision")
    source = json.loads(gh("api", f"repos/{repo}/commits/{tag}"))["sha"]
    if not re.fullmatch(r"[0-9a-f]{40}", source):
        raise ValueError("invalid source revision")
    if expected is not None and source != expected:
        raise ValueError("release tag moved after planning")
    relation = json.loads(gh("api", f"repos/{repo}/compare/{source}...{workflow_sha}"))
    if (
        relation.get("status") not in ("ahead", "identical")
        or relation.get("base_commit", {}).get("sha") != source
    ):
        raise ValueError("release source is not an ancestor of dispatched main")
    return source


def publish_assets(repo, tag, expected_sha, paths):
    """Fail closed before any publication if the planned tag binding changed."""
    if not paths or any(not Path(path).is_file() for path in paths):
        raise ValueError("release publication requires existing files")
    names = [Path(path).name for path in paths]
    if len(names) != len(set(names)):
        raise ValueError("release publication contains duplicate filenames")
    resolve_main_ancestor_commit(repo, tag, expected_sha)
    gh("release", "upload", tag, *paths, "--repo", repo, "--clobber")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "operation",
        choices=[
            "daily",
            "promote",
            "qualify",
            "inspect",
            "snapshot",
            "verify-source",
            "publish",
            "publish-desktop",
        ],
    )
    parser.add_argument("paths", nargs="*")
    args = parser.parse_args()
    repo = os.environ["GITHUB_REPOSITORY"]
    if args.operation in ("publish", "publish-desktop"):
        paths = args.paths
        if args.operation == "publish-desktop":
            artifacts = [
                Path(path)
                for path in json.loads(os.environ["ARTIFACTS_JSON"])
                if Path(path).is_file()
            ]
            version = os.environ["RELEASE_TAG"].removeprefix("v")
            target = os.environ["CORTANA_DESKTOP_TARGET"]
            required = {
                "aarch64-apple-darwin": [
                    f"Cortana_{version}_aarch64.dmg",
                    f"Cortana_{version}_aarch64.app.tar.gz",
                    f"Cortana_{version}_aarch64.app.tar.gz.sig",
                ],
                "x86_64-unknown-linux-gnu": [
                    f"Cortana_{version}_amd64.AppImage",
                    f"Cortana_{version}_amd64.AppImage.sig",
                    f"Cortana_{version}_amd64.deb",
                    f"Cortana-{version}-1.x86_64.rpm",
                ],
                "x86_64-pc-windows-msvc": [
                    f"Cortana_{version}_x64-setup.exe",
                    f"Cortana_{version}_x64-setup.exe.sig",
                    f"Cortana_{version}_x64_en-US.msi",
                    f"Cortana_{version}_x64_en-US.msi.sig",
                ],
            }[target]
            with tempfile.TemporaryDirectory(dir=os.environ["RUNNER_TEMP"]) as staging:
                paths = []
                for artifact in artifacts:
                    name = artifact.name
                    if target == "aarch64-apple-darwin" and name in (
                        "Cortana.app.tar.gz",
                        "Cortana.app.tar.gz.sig",
                    ):
                        name = f"Cortana_{version}_aarch64" + name.removeprefix("Cortana")
                        destination = Path(staging) / name
                        try:
                            os.link(artifact, destination)
                        except OSError:
                            shutil.copy2(artifact, destination)
                        paths.append(str(destination))
                    else:
                        paths.append(str(artifact))
                if not set(required).issubset({Path(path).name for path in paths}):
                    raise ValueError("desktop build did not produce the required signed artifacts")
                publish_assets(repo, os.environ["RELEASE_TAG"], os.environ["SOURCE_SHA"], paths)
        else:
            publish_assets(repo, os.environ["RELEASE_TAG"], os.environ["SOURCE_SHA"], paths)
        return
    if args.operation == "verify-source":
        resolve_main_ancestor_commit(repo, os.environ["RELEASE_TAG"], os.environ["SOURCE_SHA"])
        return
    now = datetime.now(timezone.utc)
    releases = json.loads(gh("api", "--paginate", "--slurp", f"repos/{repo}/releases?per_page=100"))
    releases = [r for page in releases for r in page]

    def qualified(release):
        return qualification_is_valid(repo, release)

    if args.operation == "inspect":
        tag = os.environ["RELEASE_TAG"]
        version = os.environ.get("VERSION_OVERRIDE", "")
        if not (is_daily(tag) or re.fullmatch(rf"v{CORE}-dev\.(0|[1-9][0-9]*)", tag)):
            raise SystemExit("only daily/dev artifact tags may be dispatched")
        if version != tag.removeprefix("v"):
            raise SystemExit("version override must match the artifact tag")
        release = next((r for r in releases if r["tag_name"] == tag and not r["draft"]), None)
        if release is None:
            raise SystemExit("published target release missing")
        source_sha = resolve_main_ancestor_commit(repo, tag)
        complete = qualified(release)
        has_receipt = any(
            a.get("name") == "release-qualified.json" for a in release.get("assets", [])
        )
        verify_only = (
            not complete and has_receipt and verification_only_recovery_available(repo, release)
        )
        if not complete and has_receipt and not verify_only:
            raise SystemExit(
                "qualification receipt does not match unchanged assets; refusing to clobber historical assets"
            )
        with open(os.environ["GITHUB_OUTPUT"], "a") as output:
            output.write(f"source_sha={source_sha}\n")
            output.write(f"build={'true' if not complete and not verify_only else 'false'}\n")
            output.write(f"verify_only={'true' if verify_only else 'false'}\n")
        return

    if args.operation == "daily":
        version = json.loads(Path("apps/desktop/src-tauri/tauri.conf.json").read_text())["version"]
        tag = daily_tag(version, now)
        # A source version change during the day must not cut a second daily.
        day = tag.rsplit(".", 1)[1]
        existing = next(
            (
                r
                for r in releases
                if is_daily(r["tag_name"])
                and r["tag_name"].rsplit(".", 1)[1] == day
                and not r["draft"]
            ),
            None,
        )
        if existing:
            tag = existing["tag_name"]
            if qualified(existing):
                print(f"{tag} already qualified; no duplicate dispatch")
                return
        else:
            gh(
                "release",
                "create",
                tag,
                "--repo",
                repo,
                "--target",
                os.environ["GITHUB_SHA"],
                "--prerelease",
                "--latest=false",
                "--title",
                f"Cortana {tag}",
                "--notes",
                "Daily all-platform prerelease. Stable promotion requires full qualification.",
            )
        gh(
            "workflow",
            "run",
            "release-assets.yml",
            "--repo",
            repo,
            "--ref",
            "main",
            "-f",
            f"tag={tag}",
            "-f",
            f"version_override={tag.removeprefix('v')}",
        )
        return

    if args.operation == "snapshot":
        tag = os.environ["RELEASE_TAG"]
        release = next(r for r in releases if r["tag_name"] == tag and not r["draft"])
        if os.environ.get("VERIFY_ONLY") == "true" and not verification_only_recovery_available(
            repo, release
        ):
            raise SystemExit("recovery assets no longer match the prior verified snapshot")
        path = Path(os.environ["RUNNER_TEMP"]) / "verified-assets.json"
        path.write_text(json.dumps(asset_evidence(release, tag)) + "\n")
        return

    if args.operation == "qualify":
        tag = os.environ["RELEASE_TAG"]
        subprocess.run(["git", "fetch", "--depth=1", "origin", f"refs/tags/{tag}"], check=True)
        sha = subprocess.check_output(
            ["git", "rev-parse", "FETCH_HEAD^{commit}"], text=True
        ).strip()
        expected_sha = os.environ["SOURCE_SHA"]
        if sha != expected_sha or resolve_main_ancestor_commit(repo, tag, expected_sha) != sha:
            raise SystemExit("release tag moved after source planning")
        workflow_sha = subprocess.check_output(["git", "rev-parse", "HEAD"], text=True).strip()
        if workflow_sha != os.environ["GITHUB_SHA"]:
            raise SystemExit("release tooling checkout does not match recorded workflow SHA")
        release = next(r for r in releases if r["tag_name"] == tag and not r["draft"])
        marker = dict(
            version=2,
            assets=verified_asset_evidence(
                release,
                tag,
                json.loads((Path(os.environ["RUNNER_TEMP"]) / "verified-assets.json").read_text()),
            ),
            run_attempt=int(os.environ["GITHUB_RUN_ATTEMPT"]),
            tag=tag,
            sha=sha,
            workflow_sha=workflow_sha,
            run_id=int(os.environ["GITHUB_RUN_ID"]),
            platforms=["macos"] if "-dev." in tag else ["macos", "windows", "linux"],
        )
        path = Path(os.environ["RUNNER_TEMP"]) / "release-qualified.json"
        path.write_text(json.dumps(marker) + "\n")
        gh("release", "upload", tag, str(path), "--repo", repo, "--clobber")
        return

    if os.environ.get("STABLE_PROMOTION_HELD") == "true":
        print("Stable promotion is held")
        return
    # Resume interrupted cleanup from the latest stamped stable, even if its
    # own metadata mutation succeeded before the previous run was interrupted.
    stamped = [
        r
        for r in releases
        if not r["draft"]
        and not r["prerelease"]
        and is_daily(r["tag_name"])
        and STAMP.search(r.get("body") or "")
    ]
    candidates = promotion_candidates(releases, now)
    selected = select_qualified(candidates, qualified)
    if selected is None:
        selected = max(stamped, key=lambda r: r["published_at"], default=None)
        if selected is None or not qualified(selected):
            print("No qualified daily is ready")
            return
    tag = selected["tag_name"]
    if selected["prerelease"]:
        notes = (selected.get("body") or "") + f"\n\n<!-- cortana-stable-at:{now.isoformat()} -->"
        notes_path = Path(os.environ["RUNNER_TEMP"]) / "stable-notes.md"
        notes_path.write_text(notes)
        gh(
            "release",
            "edit",
            tag,
            "--repo",
            repo,
            "--prerelease=false",
            "--latest",
            "--notes-file",
            str(notes_path),
        )
    for older in older_prereleases(releases, selected):
        gh(
            "release",
            "edit",
            older["tag_name"],
            "--repo",
            repo,
            "--prerelease=false",
            "--latest=false",
        )
    # Clearing old flags must never leave an older dev release as Latest.
    gh("release", "edit", tag, "--repo", repo, "--prerelease=false", "--latest")
    print(f"Stable {tag}; historical assets and tags preserved")


if __name__ == "__main__":
    main()
