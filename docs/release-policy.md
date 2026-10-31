# Desktop release policy

This policy supersedes the historical release-window and promotion sections in
[releases.md](releases.md). Release Please still owns source versions and changelogs.

Cortana Desktop releases ship the Electrobun shell (`apps/desktop-electrobun`) on the shared
app-framework release workflows. `apps/desktop-electrobun/release-config.json` is the release
configuration; its `releaseWorkflows` names the two callers whose runs carry release provenance.
Each caller pins the framework workflow it calls to a full commit SHA.

- `.github/workflows/desktop-release-control.yml` (`releaseWorkflows.control`) runs the
  schedule every framework app shares: a dev release on every push to main and, on each run of
  its cron (12:23 UTC today, any interval works), the daily release followed by promotion of the newest qualified daily once `soakHours` (96)
  have passed since the last stable, so stable moves about every four days.
  `CI_BILLING_PAUSED=true` skips the push and schedule cuts; `STABLE_PROMOTION_HELD=true` holds
  promotion. A manual dispatch runs one operation: `dev`, `daily` or `stable`.
- `.github/workflows/desktop-release-assets.yml` (`releaseWorkflows.assets`) is dispatched by
  each cut with the tag. It builds the macOS ARM64, Windows x64 and Linux x64 installers and
  update archives with both Rust sidecars (or reuses a retained build of the same source),
  executes and qualifies each installer on its native runner, signs the dev, daily or stable
  descriptors with the `DESKTOP_UPDATE_SIGNING_KEY` secret (key id `cortana-desktop-2026b`), and
  publishes the tested bytes.
- `.github/workflows/desktop-release-finalize.yml` publishes the Release Please draft for a
  daily tag. The daily assets run dispatches it with its own run ID and attempt once it
  succeeds; dev tags never finalize. To retry, dispatch
  it from main with the tag and the successful assets run ID and attempt.

Dev tags are `v<source version>-dev.N`, with N counting from 1 for each source version. Daily
tags are the Release Please tags (`v<source version>`); an unchanged source version reuses the
same daily tag, so the schedule's cron can run at any interval. The
installed app accepts a descriptor only when it is signed by a key in `releaseSigningKeys`,
names this app, repository and platform, and is newer than the running version.

Code Foundry's generic stable promoter stays disabled in `.github/code-foundry.yml`, and the
Release Please caller (`release.yml`) keeps `defer-publication: true`, so its drafts become
visible only through finalize. Keep both when syncing Code Foundry.

## App Library add-on

Each local desktop release also publishes the App Library add-on for the platform it builds
([contract](contracts/app-library-add-on.md#release-signing)). After `release:publish` stages the
R2 tree, the shared `release-local-desktop.sh` runs `scripts/sign-addon-manifest.mjs`. It copies
the release build's `cortana` runtime to `cortana/<tag>/cortana-addon-<tag>-<platform>` (`.exe` on
Windows), signs `<asset>.addon.json` beside it with `CORTANA_ADDON_SIGNING_KEY` (key id
`cortana-addon-2026`, separate from the desktop update key), lists both in the staged `release.json`
and the tag's channel pointers, and uploads both as immutable objects before `release.json`. A `--yes` run refuses before building while the key or its public half in
`packaging/app-library/signing-key.json` is missing.
