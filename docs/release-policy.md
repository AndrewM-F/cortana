# Desktop release policy

This policy supersedes the historical release-window and promotion sections in
[releases.md](releases.md). Release Please still owns source versions and changelogs.

Cortana Desktop releases ship the Electrobun shell (`apps/desktop-electrobun`) from CircleCI on
each release tag, with the app-framework's `adea-desktop-release` and Cortana's hooks
(`.circleci/config.yml` workflow `desktop-release`, `scripts/desktop-release-hooks.sh`). GitLab's
runners only test merge requests; the jobs are thin wrappers around those scripts, so the lane can
move to another CI as is. `apps/desktop-electrobun/release-config.json` is the release
configuration; the lane runs the framework's local release mode, so it names no GitHub workflows.

- A Release Please tag `v<source version>` on main starts CircleCI's `desktop-release` workflow
  (a GitLab "Tag Push" trigger). `desktop-daily-macos` (CircleCI macOS, Apple silicon) cuts that
  tag's daily, builds the macOS ARM64 installer and update archive with both Rust sidecars
  (ad-hoc signed), signs the daily and stable descriptors with the update key (key id
  `cortana-desktop-2026b`), adds the App Library add-on and uploads the release to the release
  feed (`https://adea.dev/releases/cortana/`). It verifies the release from the feed before the
  channel pointers go up, and links every file on the GitLab release.
- `desktop-daily-linux` adds the Linux x64 build to the same release, on a native x86-64 VM.
  Electrobun's linux-x64 Hutch cannot run under Rosetta, which is why this left the Mac's
  emulated Docker runner.
- `desktop-stable` then promotes the newest qualified daily once `soakHours` (96) have passed
  since the last stable, so stable moves about every four days. It waits for both dailies, but
  not on the Linux daily's success. `STABLE_PROMOTION_HELD=true` in the `release-feed` context
  holds promotion.
- The jobs form one job group, `desktop-release-lane`, serialized as a unit by the `serial-group`
  on its workflow invocation, so one tag's lane finishes before the next tag's starts. Inside a
  tag, the Linux daily runs after the macOS daily (whatever its outcome), since both rewrite the
  release's shared files. The R2 token is in the CircleCI context `release-feed`, the update and
  add-on keys (`DESKTOP_UPDATE_SIGNING_KEY_B64`, `CORTANA_ADDON_SIGNING_KEY_B64`) are in
  `cortana-desktop-release`, and `release-please` holds `GITLAB_RELEASE_TOKEN`, which links the
  published files on the GitLab release.
- Windows x64 has no release runner yet, so a release records it as skipped.
  `release-local.sh desktop` (adea-ai/misc/local-release) runs the same steps by hand and stays
  the fallback (daily and stable only).

Cortana publishes only daily and stable; there is no dev channel. Development runs the App
Framework developer app, Cortana (Dev), from the checkout (`bun run desktop:developer-app`,
configured in `apps/desktop-electrobun/developer-app.json`). Daily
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
R2 tree, the `release:extend-plan` hook (`scripts/desktop-release-hooks.sh`, or the fallback
`release-local.sh desktop`) runs `scripts/sign-addon-manifest.mjs`. It copies
the release build's `cortana` runtime to `cortana/<tag>/cortana-addon-<tag>-<platform>` (`.exe` on
Windows), signs `<asset>.addon.json` beside it with `CORTANA_ADDON_SIGNING_KEY` (key id
`cortana-addon-2026`, separate from the desktop update key), lists both in the staged `release.json`
and the tag's channel pointers, and uploads both as immutable objects before `release.json`. A `--yes` run refuses before building while the key or its public half in
`packaging/app-library/signing-key.json` is missing.
