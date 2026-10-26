# Desktop release policy

This policy supersedes the historical release-window and promotion section in
[releases.md](releases.md). Source-version documentation updates remain owned by
Release Please.

The daily workflow respects the existing CI billing pause and runs at 12:33 UTC and creates at most one daily prerelease per
UTC date. Its tag is `v<source version>-daily.<days since 1970-01-01>`.
The date identity survives source version changes, dispatch retries and a day
without new commits. A failed daily resumes its existing tag. Release Please
continues maintaining source versions and changelogs with deferred draft
publication; these drafts are not an additional published channel and do not
produce a second desktop build from a release-published event.

Every push to main, including version commits, creates a macOS ARM64 dev
prerelease. Dev tags retain the workflow run number, so reruns repair the same
release. Main runs queue without cancellation. Dev artifacts include the macOS
desktop and the existing macOS CLI archive. Daily artifacts include desktop
macOS ARM64, Windows x64 and Linux x64, plus the existing macOS ARM64/Linux x64
CLI archives. This policy adds no CLI platform.

The asset workflow validates tag/version identity, serializes by tag, and skips
a previously qualified publication. It records a tag/source-commit/workflow-run
receipt only after strict asset, checksum, archive, updater signature, manifest
and applicable macOS trust checks. It snapshots required asset IDs and GitHub
SHA-256 digests before verification and requires identical evidence afterward.
The receipt covers manifests and signatures as well as binaries. An immutable
Actions artifact preserves the receipt for its exact successful run attempt;
same-run reruns and new dispatches reuse that evidence. The pre-verification snapshot is also stored immutably before strict checks.
If final receipt publication or workflow completion fails, matching unchanged
asset IDs/digests and that earlier immutable snapshot authorize verification-only
recovery. It skips all binary/desktop/manifest writers, reruns trust and strict
verification, and records a new attempt. Replaced payloads, forged receipts or
missing/expired snapshot anchors hold without clobbering historical assets. All release helpers and verifiers use the recorded workflow SHA. Daily qualification requires every desktop
platform and both existing CLI archives. Dev verification requires all macOS
assets and signatures; it cannot qualify for stable promotion.

At 12:53 UTC the promoter checks whether 96 hours have elapsed since the last
actual stable promotion. The first promotion waits 96 hours from the latest
legacy stable publication (or the first daily if no stable exists). It selects
the newest qualified daily, falling back to an earlier qualified daily if a
newer one is incomplete. Qualification checks the exact source tag and a
successful release-assets workflow dispatch, plus a complete nonempty asset set.
A repository promotion hold still applies. There is no force bypass.

Promotion changes metadata and adds a timestamp to the selected daily's notes.
It clears prerelease on **every** older published release, including dev and
legacy tags, explicitly leaves those older releases non-Latest, and sets the
selected qualified daily as Latest. An interrupted cleanup resumes on the next
run. No historical assets, releases or tags are deleted. No historical cleanup
is performed merely by introducing this policy; cleanup happens during future
automatic promotion.

The updater verifies channel tag identity independently of GitHub's prerelease
flag. Stable verifies the release returned by GitHub Latest before reading its
signed manifest. Daily accepts prerelease daily/plain tags. Dev accepts only
dev tags even after their prerelease flags have been cleared. Promoted daily
versions can advance within the same source version using their day counter.
Existing plain-version Stable/Daily installs may migrate once to an eligible
same-core daily without toggling channels; later daily updates remain monotonic.
Daily and dev counters are never compared across channels. A same-core channel
transition requires an explicit saved user choice bound to the installed
version; that permission expires when a different version is installed. Same
channel updates remain monotonic, and lower core versions are always rejected.
Opt-in feeds paginate past intervening dev builds and fail closed if unavailable.
Existing installed clients receive this protection through the first daily
that includes the policy.

macOS keeps the existing explicit ad-hoc recovery switch and updater signing.
When recovery is enabled, Developer ID/notarization verification is reported as
skipped. Such artifacts are **not notarized**. The Developer ID path and its
trust checks remain in place for when existing credentials and policy support it.
No credentials, accounts, signing identities, security settings or quotas change.

The repository owns daily-release.yml, desktop-promote-stable.yml and release-policy.py.
Generic Code Foundry promotion generation is disabled in code-foundry.yml and the custom promoter has a separate filename so a future sync cannot delete
it or restore a generic scheduled promoter. Review and retain the repository
release caller's deferred-publication input when syncing its generated caller. Reverting this PR
restores the prior source/workflow behavior; published metadata and artifacts
are deliberately retained.
