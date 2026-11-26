#!/usr/bin/env bash
set -euo pipefail

# This is an inert, public, one-use VCS permit. A GitLab protected-main push
# with its reviewed first-parent merge is the only source of package authority.
subject="Merge branch 'ci/cortana-pacman-091-gateless-permit' into 'main'"
permit=.circleci/permits/cortana-pacman-091-gateless
expected=$(printf '%s\n' 'cortana-pacman-091-first-activation-v3' | git hash-object --stdin)
sha=${1:?expected checkout SHA}
[[ ${CIRCLECI:-} == true && ${CIRCLE_BRANCH:-} == main && -z ${CIRCLE_TAG:-} &&
   "$sha" =~ ^[a-f0-9]{40}$ && "$sha" == "${CIRCLE_SHA1:?}" && "$sha" == "$(git rev-parse HEAD)" &&
   "$(git log -1 --format=%s "$sha")" == "$subject" ]] ||
  { echo 'Refusing: incorrect Cortana Pacman permit source'; exit 1; }
read -r commit first second extra < <(git rev-list --parents -n 1 "$sha")
[[ "$commit" == "$sha" && "$first" =~ ^[a-f0-9]{40}$ && "$second" =~ ^[a-f0-9]{40}$ && -z "$extra" ]]
[[ "$(git diff --no-renames --name-status "$first" "$sha")" == "$(printf 'A\t%s' "$permit")" &&
   "$(git ls-tree "$sha" "$permit")" == "$(printf '100644 blob %s\t%s' "$expected" "$permit")" ]] ||
  { echo 'Refusing: expected the reviewed permit-only merge'; exit 1; }
