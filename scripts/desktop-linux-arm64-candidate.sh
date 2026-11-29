#!/usr/bin/env bash
# A native build-only candidate. Nothing in this job publishes or signs an artifact.
set -euo pipefail
set +x
unset CLOUDFLARE_ACCOUNT_ID R2_ACCESS_KEY_ID R2_SECRET_ACCESS_KEY DESKTOP_UPDATE_SIGNING_KEY_B64
unset GITLAB_RELEASE_TOKEN GITLAB_EVIDENCE_TOKEN NPM_ID_TOKEN NPM_TOKEN
refuse() { printf '%s\n' "$*" >&2; exit 1; }
[ "${CIRCLECI:-}" = true ] && [ "${CIRCLE_BRANCH:-}" = main ] &&
  [ -z "${CIRCLE_TAG:-}" ] && [[ "${CIRCLE_SHA1:-}" =~ ^[0-9a-f]{40}$ ]] &&
  [ "$(uname -s)/$(uname -m)" = Linux/aarch64 ] ||
  refuse "Cortana candidates require native Linux ARM64 on protected CircleCI main"
[ "$(git rev-parse HEAD)" = "$CIRCLE_SHA1" ] &&
  git merge-base --is-ancestor "$CIRCLE_SHA1" refs/remotes/origin/main &&
  [ -z "$(git status --porcelain --untracked-files=all)" ] ||
  refuse "Candidate checkout is not the clean protected source"

output=/tmp/cortana-linux-arm64-candidate
[ ! -e "$output" ] || refuse "Expected a fresh candidate output directory"
scratch="$(mktemp -d)"
trap 'rm -rf -- "$scratch"' EXIT
export RUNNER_TEMP="$scratch"
export ADEA_APP_RENDERER=native

bun install --frozen-lockfile
(cd apps/desktop-electrobun && bun run build:release)
archive="$PWD/apps/desktop-electrobun/artifacts/stable-linux-arm64-Cortana.tar.zst"
[ -f "$archive" ] && [ ! -L "$archive" ] || refuse "Missing the exact Cortana ARM64 archive"

# The shared producer verifies both executable digests before invoking either tool.
curl --fail --silent --show-error --location --proto '=https' --proto-redir '=https' --retry 3 \
  -o "$scratch/appimagetool" \
  https://github.com/AppImage/appimagetool/releases/download/1.9.1/appimagetool-aarch64.AppImage
curl --fail --silent --show-error --location --proto '=https' --proto-redir '=https' --retry 3 \
  -o "$scratch/runtime" \
  https://github.com/AppImage/type2-runtime/releases/download/continuous/runtime-aarch64
(
  cd apps/desktop-electrobun
  bun node_modules/@adea-ai/app-framework-release-tools/dist/private-linux-format-producer.js \
    "$CIRCLE_SHA1" "$archive" "$(stat -c %s "$archive")" "$(sha256sum "$archive" | cut -d' ' -f1)" \
    "$scratch/appimagetool" "$scratch/runtime" "$output"
)
