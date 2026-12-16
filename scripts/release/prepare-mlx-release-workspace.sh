#!/usr/bin/env bash
# Compile and seal only MLX on a trusted, protected-tag job on native Apple silicon.
#
# The identity is GitLab's: this project, gitlab.com, a protected tag, and the pipeline, iid and job
# ids the sealed receipt binds the runtime to. The daily job that consumes the workspace runs in the
# same pipeline, so the ids match by construction; a workspace from any other pipeline is refused by
# scripts/release/mlx-handoff.mjs.
#
# Writes the sealed tree to $CORTANA_MLX_EXPORT (default /tmp/cortana-mlx-export), which the job
# turns into its artifact.
set -euo pipefail
set +x
umask 077
# macOS /bin/bash 3.2 does not apply `set -e` to a failing bare `[[ ]]`, so every guard exits
# explicitly.
refuse() { printf 'refusing: %s\n' "$1" >&2; exit 1; }
[[ ${GITLAB_CI:-} == true ]] || refuse 'not a GitLab CI job'
[[ ${CI_SERVER_URL:-} == https://gitlab.com ]] || refuse 'CI server is not gitlab.com'
[[ ${CI_PROJECT_PATH:-} == adea-ai/ade/cortana ]] || refuse 'wrong project'
[[ ${CI_COMMIT_REF_PROTECTED:-} == true ]] || refuse 'ref is not protected'
[[ ${CI_PIPELINE_ID:-} =~ ^[1-9][0-9]*$ ]] || refuse 'no pipeline id'
[[ ${CI_PIPELINE_IID:-} =~ ^[1-9][0-9]*$ ]] || refuse 'no pipeline iid'
[[ ${CI_JOB_ID:-} =~ ^[1-9][0-9]*$ ]] || refuse 'no job id'
[[ ${CI_COMMIT_TAG:-} =~ ^v(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)$ ]] || refuse 'not a release tag'
[[ ${CI_COMMIT_SHA:-} =~ ^[a-f0-9]{40}$ ]] || refuse 'no commit sha'
[[ "$(git rev-parse HEAD)" == "$CI_COMMIT_SHA" ]] || refuse 'HEAD is not the pipeline commit'
[[ -z "$(git status --porcelain --untracked-files=all)" ]] || refuse 'checkout is not clean'
[[ "$(/usr/bin/uname -s)/$(/usr/bin/uname -m)" == Darwin/arm64 ]] || refuse 'not Darwin/arm64'
[[ "$(/usr/sbin/sysctl -in hw.optional.arm64)" == 1 ]] || refuse 'not Apple silicon'
[[ "$(/usr/sbin/sysctl -in sysctl.proc_translated || true)" != 1 ]] || refuse 'running under Rosetta'
# No-context alone is not enough if project-level secrets exist. Compiler and
# dependency-graph subprocesses receive only the literal variables below and
# isolated homes; never use the real runner home or log raw environment values.
work=$(mktemp -d)
trap 'rm -rf -- "$work"' EXIT
mkdir "$work/home" "$work/tmp" "$work/bin"
clean=(env -i PATH=/usr/bin:/usr/sbin:/bin:/sbin HOME="$work/home" TMPDIR="$work/tmp"
  CFFIXED_USER_HOME="$work/home" CI=true GITLAB_CI=true "CI_SERVER_URL=$CI_SERVER_URL"
  "CI_PROJECT_PATH=$CI_PROJECT_PATH" "CI_COMMIT_REF_PROTECTED=$CI_COMMIT_REF_PROTECTED"
  "CI_PIPELINE_ID=$CI_PIPELINE_ID" "CI_PIPELINE_IID=$CI_PIPELINE_IID" "CI_JOB_ID=$CI_JOB_ID"
  "CI_COMMIT_SHA=$CI_COMMIT_SHA" "CI_COMMIT_TAG=$CI_COMMIT_TAG")
# The MLX host CLI uses the lockfile-pinned Effect workspace. Install without lifecycle scripts
# or the runner's environment before entering the credential-free compiler process.
bun_bin="$(mise where bun)/bin/bun"
[[ -x "$bun_bin" ]] || refuse 'pinned Bun is unavailable'
[[ "$("${clean[@]}" "$bun_bin" --version)" == 1.4.5 ]] || refuse 'unexpected Bun version'
"${clean[@]}" BUN_INSTALL_CACHE_DIR="$work/bun-cache" "$bun_bin" install --frozen-lockfile --ignore-scripts
# Full checkout does not promise a local tag ref. Independently peel only
# the exact tag from canonical public GitLab in a disposable bare repository.
# Never alter any refs or FETCH_HEAD in the checked-out app repository.
tag_git="$work/tag-proof.git"
tag_env=(env -i PATH=/usr/bin:/bin HOME="$work/home" GIT_CONFIG_NOSYSTEM=1
  GIT_CONFIG_GLOBAL=/dev/null GIT_TERMINAL_PROMPT=0)
"${tag_env[@]}" /usr/bin/git init --quiet --bare "$tag_git"
"${tag_env[@]}" /usr/bin/git --git-dir="$tag_git" -c protocol.allow=never -c protocol.https.allow=always \
  -c http.followRedirects=false -c http.lowSpeedLimit=1024 -c http.lowSpeedTime=30 \
  fetch --quiet --no-tags --depth=1 "https://gitlab.com/$CI_PROJECT_PATH.git" "refs/tags/$CI_COMMIT_TAG"
[[ "$("${tag_env[@]}" /usr/bin/git --git-dir="$tag_git" rev-parse 'FETCH_HEAD^{commit}')" == "$CI_COMMIT_SHA" ]] || refuse 'the public tag does not peel to the pipeline commit'
"${clean[@]}" /usr/bin/curl --disable --silent --show-error --fail --location --proto '=https' --proto-redir '=https' \
  --retry 2 --max-time 240 --output "$work/node.tar.gz" https://nodejs.org/dist/v26.13.1/node-v26.13.1-darwin-arm64.tar.gz
printf '%s  %s\n' aec2514ea1ceb2ba52455e9ec65986f6749a06dd759e5db2a72e6889668c9735 "$work/node.tar.gz" | /usr/bin/shasum -a 256 -c -
/usr/bin/tar -xzf "$work/node.tar.gz" -C "$work" --strip-components=1 node-v26.13.1-darwin-arm64/bin/node
node="$work/bin/node"
"${clean[@]}" "$node" -e 'if (process.arch !== "arm64" || process.platform !== "darwin" || process.version !== "v26.13.1") process.exit(1)'
"${clean[@]}" CORTANA_MLX_PINNED_MACRO_APPROVAL=1 "$node" scripts/release/stage-mlx-runtime.mjs build "$PWD" "$work/verified"
exec="$work/verified/mlx/mlx-embeddings"
metal="$work/verified/mlx/mlx-swift_Cmlx.bundle/Contents/Resources/default.metallib"
[[ "$(/usr/bin/xcrun lipo -archs "$exec")" == arm64 ]] || refuse 'MLX executable is not arm64-only'
/usr/bin/xcrun vtool -show-build "$exec" | grep -Eq 'platform[[:space:]]+MACOS$'
[[ "$(LC_ALL=C dd if="$metal" bs=4 count=1 2>/dev/null)" == MTLB ]] || refuse 'default.metallib is not a Metal library'
"${clean[@]}" "$node" scripts/release/verify-mlx-handshake.mjs "$exec"
"${clean[@]}" "$node" scripts/release/mlx-handoff.mjs seal "$PWD" "$work/verified"
export_root=${CORTANA_MLX_EXPORT:-/tmp/cortana-mlx-export}
[[ ! -e "$export_root" && ! -L "$export_root" ]] || refuse 'export path already exists'
mkdir -m 700 "$export_root"
mv "$work/verified" "$export_root/cortana-mlx"
printf 'sealed MLX for %s (%s) in %s\n' "$CI_COMMIT_TAG" "$CI_COMMIT_SHA" "$export_root"
