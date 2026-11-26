#!/usr/bin/env bash
# Protected manually opted-in CircleCI job only. This wrapper never accepts a version override.
set -euo pipefail
umask 077
mode=${1:?prepare or activate}
case "$mode" in
  prepare)
    # Check the ambient job before the env-i child strips aliases. The pinned shared
    # publisher repeats this presence-only check at its own entry point.
    for name in ADEA_PACKAGING_GPG_KEY_B64 R2_ACCESS_KEY_ID R2_SECRET_ACCESS_KEY R2_SESSION_TOKEN \
      AWS_ACCESS_KEY_ID AWS_SECRET_ACCESS_KEY AWS_SESSION_TOKEN AWS_SECURITY_TOKEN AWS_WEB_IDENTITY_TOKEN_FILE \
      CLOUDFLARE_API_TOKEN CF_API_TOKEN GITLAB_RELEASE_TOKEN \
      NPM_TOKEN NPM_AUTH_TOKEN NODE_AUTH_TOKEN NPM_ID_TOKEN; do
      if [[ -v $name ]]; then printf '%s\n' 'Refusing to stage with ambient publishing credentials' >&2; exit 1; fi
    done
    ;;
  activate) [[ -n ${ADEA_PACKAGING_GPG_KEY_B64:-} && -n ${R2_ACCESS_KEY_ID:-} && -n ${R2_SECRET_ACCESS_KEY:-} ]] ;;
  *) exit 1 ;;
esac
[[ ${CIRCLECI:-} == true && ${CIRCLE_BRANCH:-} == main && -z ${CIRCLE_TAG:-} && $(git rev-parse HEAD) == "${CIRCLE_SHA1:?}" && $(uname -m) == x86_64 ]]
bash scripts/assert-cortana-pacman-permit.sh "$CIRCLE_SHA1"
# Immutable protected App Framework commit containing the normal reviewed publisher.
framework_sha=d1ee46272655272e7227f12b86fcb8cadad96fb0
[[ $framework_sha =~ ^[a-f0-9]{40}$ ]] || { echo 'Pacman activation requires reviewed Framework protected SHA'; exit 1; }
private=$(mktemp -d)
trap 'rm -rf -- "$private"' EXIT
mkdir "$private/home" "$private/bin" "$private/cli" "$private/app"
repo=$PWD
safe=(env -i "PATH=$PATH" "HOME=$private/home" CI=true MISE_YES=1 MISE_DISABLE_TOOLS=java)
# Check the canonical protected ref before both legs. An intervening unrelated
# merge is allowed; withdrawal of the permit or policy changes fail closed.
"${safe[@]}" git fetch --no-tags https://gitlab.com/adea-ai/ade/cortana.git refs/heads/main
git merge-base --is-ancestor "$CIRCLE_SHA1" FETCH_HEAD
git diff --quiet "$CIRCLE_SHA1" FETCH_HEAD -- .circleci/config.yml .circleci/permits/cortana-pacman-091-gateless \
  scripts/assert-cortana-pacman-permit.sh scripts/private-cortana-pacman-retry.sh \
  apps/desktop-electrobun/pacman-first-activation-policy.json apps/desktop-electrobun/release-config.json

# shellcheck disable=SC2016 # The child Bash receives the install path as its first argument.
"${safe[@]}" bash -o pipefail -c 'curl --proto "=https" -fsSL https://mise.run | MISE_VERSION=v2026.11.5 MISE_INSTALL_PATH="$1" bash' _ "$private/bin/mise"
"${safe[@]}" git init -q "$private/framework"
"${safe[@]}" git -C "$private/framework" fetch --depth=1 --no-tags https://gitlab.com/adea-ai/ade/app-framework.git "$framework_sha"
"${safe[@]}" git -C "$private/framework" checkout --detach -q FETCH_HEAD
[[ $(git -C "$private/framework" rev-parse HEAD) == "$framework_sha" ]]
(
  cd "$private/framework"
  "${safe[@]}" "$private/bin/mise" trust "$PWD/.mise.toml"
  "${safe[@]}" "$private/bin/mise" install
  "${safe[@]}" "$private/bin/mise" exec -- bun install --frozen-lockfile --ignore-scripts
)
cat >"$private/cli/release-arch-cli.js" <<JS
const child = Bun.spawn(['bun', '--no-env-file', '$private/framework/packages/release-tools/src/cli.ts',
  'publish-arch', ...process.argv.slice(2)], { stdout:'inherit', stderr:'inherit' });
process.exit(await child.exited);
JS
# Keep the one-time signer pin out of the generic release config: adding it there
# could implicitly turn on the legacy Pacman publisher for future Daily tags.
python3 - "$repo/apps/desktop-electrobun" "$private/app" <<'PYTHON'
from pathlib import Path
import json, re, sys
source, output = map(Path, sys.argv[1:])
policy_bytes = (source / "pacman-first-activation-policy.json").read_bytes()
policy = json.loads(policy_bytes)
assert policy["schema"] == "pacman-first-activation/v1"
assert (policy["app"], policy["tag"]) == ("cortana", "v0.91.0")
assert re.fullmatch(r"[A-F0-9]{40}", policy["keyFingerprint"])
config = json.loads((source / "release-config.json").read_bytes())
repository = config["archPackage"]["repository"]
assert "keyFingerprint" not in repository
repository["keyFingerprint"] = policy["keyFingerprint"]
with (output / "release-config.json").open("x") as stream:
    json.dump(config, stream)
with (output / "pacman-activation-policy.json").open("xb") as stream:
    stream.write(policy_bytes)
PYTHON
cd "$private/app"
if [[ $mode == prepare ]]; then
  mkdir /tmp/pacman-first-activation
  "${safe[@]}" CIRCLECI=true CIRCLE_BRANCH=main "CIRCLE_SHA1=$CIRCLE_SHA1" "CIRCLE_WORKFLOW_ID=${CIRCLE_WORKFLOW_ID:?}" \
    ADEA_PACMAN_MODE=prepare ADEA_PACMAN_STAGE_DIR=/tmp/pacman-first-activation/staged \
    "$private/bin/mise" exec bun@1.4.4 node@24.22.3 -- bash "$private/framework/ci/pacman-repo.sh" v0.91.0 "$private/cli"
else
  [[ -n ${ADEA_PACKAGING_GPG_KEY_B64:-} && -n ${R2_ACCESS_KEY_ID:-} && -n ${R2_SECRET_ACCESS_KEY:-} ]]
  export HOME="$private/home" MISE_YES=1 MISE_DISABLE_TOOLS=java
  ADEA_PACMAN_MODE=activate ADEA_PACMAN_STAGE_DIR=/tmp/pacman-first-activation/staged \
    "$private/bin/mise" exec bun@1.4.4 node@24.22.3 -- bash "$private/framework/ci/pacman-repo.sh" v0.91.0 "$private/cli"
fi
