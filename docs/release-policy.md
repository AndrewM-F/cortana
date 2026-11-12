# Desktop release policy

This policy supersedes the historical release-window and promotion sections in
[releases.md](releases.md). Release Please still owns source versions and changelogs.

Cortana Desktop releases ship the Electrobun shell (`apps/desktop-electrobun`) from GitLab
release tag pipelines, with the app-framework's `adea-desktop-release` and Cortana's hooks
(`.gitlab/desktop-release.yml`, `scripts/desktop-release-hooks.sh`).
`apps/desktop-electrobun/release-config.json` is the release configuration. Its `releaseWorkflows`
still names the GitHub workflows, which have not run since GitHub Actions was turned off on the
mirror (October 31); the local release mode does not use them.

- A Release Please tag `v<source version>` on main starts a tag pipeline whose
  `desktop-daily:macos-arm64` job, on the Mac shell runner, cuts that tag's daily, builds the
  macOS ARM64 installer and update archive with both Rust sidecars (ad-hoc signed), signs the
  daily and stable descriptors with the update key (key id `cortana-desktop-2026b`), adds the
  App Library add-on, uploads the staged tree to the release feed
  (`https://adea.dev/releases/cortana/`, channel pointers last), verifies the feed and links the
  files on the GitLab release.
- `desktop-stable` then promotes the newest qualified daily once `soakHours` (96) have passed
  since the last stable, so stable moves about every four days. `STABLE_PROMOTION_HELD=true`
  holds promotion.
- Both jobs run only when the protected project variable `DESKTOP_RELEASE_ENABLED` is `true`, one
  at a time. The update key, add-on key and R2 token are protected, masked project variables
  (`DESKTOP_UPDATE_SIGNING_KEY_B64`, `CORTANA_ADDON_SIGNING_KEY_B64`, `CLOUDFLARE_ACCOUNT_ID`,
  `R2_ACCESS_KEY_ID`, `R2_SECRET_ACCESS_KEY`), so only protected tags see them.
- `desktop-daily:linux-x64` adds the Linux x64 build to the same release, in an x86-64
  container on the Docker runner (emulated through Rosetta, so slow). It installs the build's
  aws CLI as root, then releases as the image's unprivileged user.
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
