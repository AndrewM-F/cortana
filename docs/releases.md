# Releases

Each release is listed in [CHANGELOG.md](../CHANGELOG.md) and on
[GitLab releases](https://gitlab.com/adea-ai/ade/cortana/-/releases). Published tags are never
rewritten; a fix ships as a new patch release.

release-please opens the release merge request and updates the version below. CircleCI builds,
signs, and uploads the desktop packages after the release commit lands on `main`. Desktop updates
come from the daily and stable feeds at `https://adea.dev/releases/cortana/channels/`.

## Current release: v0.74.3 <!-- x-release-please-version -->

The current source version is `v0.74.3`. <!-- x-release-please-version --> It ships as a macOS
arm64 daily build. Check the [daily feed](https://adea.dev/releases/cortana/channels/daily.json)
for the version actually published. Builds are ad-hoc signed; there is no Developer ID
notarization yet.

What changed:

- Connector, sync, import, Buzz, and Apple Notes safety fixes.
- app-framework 0.28.0 and @adea-ai/ui 0.151.2.
- The App Library add-on falls back to lexical retrieval inside its deadline when no embedding
  service is running.
- M11 cross-device and managed mode: device identity and keys (`cortana identity`), the
  revisioned sync journal with encrypted per-device bundles and pairing, fleet task grants, the
  tenant and team-workspace control planes with quotas and the migration ledger, and the admin
  sync API.
- M13 build and performance: web bundle budgets with headroom reporting, the repaired desktop
  build, and a 4x faster knowledge evaluation latency gate.
- rustls 0.23.45 (RUSTSEC-2026-0285), getrandom 0.4, oxfmt 0.67, and CI time limits.
