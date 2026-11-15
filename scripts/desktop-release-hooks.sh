#!/usr/bin/env bash
# Cortana's hooks for the framework's adea-desktop-release (.circleci/config.yml). The
# framework runs them from apps/desktop-electrobun as package scripts:
#
#   release:preflight <tag> <platform>                            before the build
#   release:extend-plan <channel> <tag> <platform> <out> <sha>    after release:publish staged the plan
#
# preflight checks the App Library signing key before a long build. extend-plan signs the add-on
# for the daily's platform and the typed model catalog, then adds both to the staged plan ahead of
# release.json. Stable promotion adds nothing: both immutable assets are already in the daily.
#
# Environment: CORTANA_ADDON_SIGNING_KEY_B64 (CircleCI context cortana-desktop-release), base64 of
# the shared add-on/model-catalog key PEM. It is decoded only into each signing process's
# environment, never to disk.
set -euo pipefail
say() { printf '%s\n' "$*"; }
b64d() { printf '%s' "$1" | base64 -d 2>/dev/null || printf '%s' "$1" | base64 -D; }
signer="$(cd "$(dirname "$0")" && pwd)/sign-addon-manifest.mjs"
catalog_signer="$(cd "$(dirname "$0")" && pwd)/sign-model-catalog.mjs"
need_key() {
  [ -n "${CORTANA_ADDON_SIGNING_KEY_B64:-}" ] || { say "refusing: CORTANA_ADDON_SIGNING_KEY_B64 is not set"; exit 1; }
}

case "${1:-}" in
  preflight)
    need_key
    CORTANA_ADDON_SIGNING_KEY="$(b64d "$CORTANA_ADDON_SIGNING_KEY_B64")" bun "$signer" --check
    CORTANA_ADDON_SIGNING_KEY="$(b64d "$CORTANA_ADDON_SIGNING_KEY_B64")" bun "$catalog_signer" --check
    ;;
  extend-plan)
    channel=${2:?channel} tag=${3:?tag} platform=${4:?platform} out=${5:?out}
    [ "$channel" = daily ] || exit 0
    need_key
    CORTANA_ADDON_SIGNING_KEY="$(b64d "$CORTANA_ADDON_SIGNING_KEY_B64")" bun "$signer" "$tag" "$platform" "$out"
    CORTANA_ADDON_SIGNING_KEY="$(b64d "$CORTANA_ADDON_SIGNING_KEY_B64")" bun "$catalog_signer" "$tag" "$out"
    bun -e '
      const [plan, tag, platform] = process.argv.slice(1)
      const keys = JSON.parse(require("node:fs").readFileSync(plan, "utf8")).objects.map((o) => o.key)
      const artifact = `cortana/${tag}/cortana-addon-${tag}-${platform}`
      const required = [artifact, `${artifact}.addon.json`, `cortana/${tag}/model-catalog-v1.json`]
      const missing = required.filter((key) => !keys.includes(key))
      if (missing.length) { console.error("refusing: required release assets missing from the plan: " + missing.join(", ")); process.exit(1) }' \
      "$out/upload-plan.json" "$tag" "$platform"
    ;;
  *) say "usage: desktop-release-hooks.sh preflight|extend-plan ..."; exit 2 ;;
esac
