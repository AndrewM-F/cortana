#!/usr/bin/env bash
# Desktop release from a GitLab release-tag pipeline (.gitlab/desktop-release.yml). It builds,
# ad-hoc signs and publishes this machine's platform of a desktop release to the release feed
# (Cloudflare R2 bucket adea-releases, served at https://adea.dev/releases/), with the
# app-framework's local release mode, then links the published files on the GitLab release.
#
#   scripts/desktop-release.sh daily     build and publish the tag's daily (CI_COMMIT_TAG = v<version>)
#   scripts/desktop-release.sh stable    promote the newest qualified daily after the soak
#
# The same flow as `release-local.sh desktop` (adea-ai/misc/local-release lib/desktop.sh), which
# stays the fallback when CI cannot run. A second platform runner at the same tag adds its
# platform to the same release; windows-x64 has no runner and is recorded as skipped.
#
# Environment (protected, masked GitLab CI variables; they reach only protected tags):
#   DESKTOP_UPDATE_SIGNING_KEY_B64   base64 of the Ed25519 update key PEM (daily; refused when missing)
#   CORTANA_ADDON_SIGNING_KEY_B64    base64 of Cortana's add-on key PEM (Cortana daily only)
#   CLOUDFLARE_ACCOUNT_ID, R2_ACCESS_KEY_ID, R2_SECRET_ACCESS_KEY   R2 S3 API token
#   R2_BUCKET (default adea-releases), STABLE_PROMOTION_HELD (true holds promotion)
#   DESKTOP_RELEASE_DRY_RUN=1        cut and plan only: builds, signs and uploads nothing
# Secrets are decoded into the environment of the one process that needs each, never to disk.
set -euo pipefail
channel=${1:?daily|stable}
case "$channel" in daily|stable) ;; *) echo "channel must be daily or stable"; exit 2;; esac
dry=${DESKTOP_RELEASE_DRY_RUN:-}
bucket=${R2_BUCKET:-adea-releases}
say() { printf '%s\n' "$*"; }
sha256() { if command -v shasum >/dev/null; then shasum -a 256 "$1"; else sha256sum "$1"; fi | cut -d' ' -f1; }
b64d() { printf '%s' "$1" | base64 -d 2>/dev/null || printf '%s' "$1" | base64 -D; }

root=$(git rev-parse --show-toplevel)
cd "$root"
sha=${CI_COMMIT_SHA:-$(git rev-parse HEAD)}
[ "$sha" = "$(git rev-parse HEAD)" ] || { say "refusing: checkout is not at $sha"; exit 1; }
# Provenance is checked against origin/main with a credential-free origin (the framework records
# the GitLab project as owner/name). The runner sets its own fetch URL again for the next job.
if [ -n "${CI_PROJECT_URL:-}" ]; then git remote set-url origin "$CI_PROJECT_URL.git"; fi
git fetch --quiet origin "+refs/heads/main:refs/remotes/origin/main"
git merge-base --is-ancestor "$sha" refs/remotes/origin/main ||
  { say "refusing: $sha is not on origin/main"; exit 1; }
# The runner rewrites gitlab.com URLs to carry the job token (url.<token URL>.insteadOf in the
# checkout's config), and `git remote get-url` applies that rewrite, so the framework's cut would see
# a credentialed origin and refuse it. Drop the rewrite now that the fetch is done.
for key in $(git config --local --name-only --get-regexp '^url\..*\.insteadof$' || true); do
  git config --local --unset-all "$key"
done
say "origin: $(git remote get-url origin | sed -E 's#//[^/@]+@#//#')"
repo=${CI_PROJECT_NAME:-$(basename "$(git remote get-url origin)" .git)}
case "$repo" in
  adea) app_dir=apps/desktop renderer=cef ;;
  cortana) app_dir=apps/desktop-electrobun renderer=native ;;
  *) say "refusing: $repo has no desktop release"; exit 2 ;;
esac

bun install --frozen-lockfile
[ -z "$(git status --porcelain=v1 --untracked-files=all)" ] || { git status --short; say "refusing: install changed the checkout"; exit 1; }
cd "$app_dir"
cli=node_modules/@adea-ai/app-framework/dist/cli
[ -f node_modules/@adea-ai/app-framework/dist/release/local-release.js ] ||
  { say "refusing: installed app-framework has no local release mode"; exit 1; }
feed_app=$(bun -e 'const c=require("./release-config.json");if(!c.releaseFeed)process.exit(1);console.log(c.releaseFeed.app)') ||
  { say "refusing: release-config.json has no releaseFeed"; exit 1; }
[ "$feed_app" = "$repo" ] || { say "refusing: releaseFeed.app is $feed_app, not $repo"; exit 1; }

case "$(uname -s)/$(uname -m)" in
  Darwin/arm64) platform=macos-arm64 ;;
  Linux/x86_64) platform=linux-x64 ;;
  *) say "refusing: no release platform for $(uname -s)/$(uname -m)"; exit 1 ;;
esac

# Fail before a long build, not at upload, when the runner cannot publish.
if [ -z "$dry" ]; then
  command -v aws >/dev/null || { say "refusing: aws CLI is not on this runner's PATH"; exit 1; }
  for v in CLOUDFLARE_ACCOUNT_ID R2_ACCESS_KEY_ID R2_SECRET_ACCESS_KEY; do
    [ -n "${!v:-}" ] || { say "refusing: CI variable $v is not set"; exit 1; }
  done
fi

work=$(mktemp -d "${TMPDIR:-/tmp}/desktop-release-$repo-XXXX")
out="$work/out"
# The Linux build's Hutch/Cottontail preflight needs a run-owned RUNNER_TEMP, which only GitHub
# Actions sets.
export RUNNER_TEMP="${RUNNER_TEMP:-$work/runner-temp}"
mkdir -p "$RUNNER_TEMP"

# Adea's installer scripts ship beside each daily and stable release, before the pointers.
add_installers() { # <released sha>
  [ "$repo" = adea ] || return 0
  mkdir -p "$out/adea/install"
  for f in install.sh install.ps1; do
    git show "$1:scripts/$f" > "$out/adea/install/$f" ||
      { say "refusing: scripts/$f is missing at $1"; exit 1; }
  done
  bun -e '
    const fs = require("node:fs"), crypto = require("node:crypto"), out = process.argv[1]
    const path = out + "/upload-plan.json", plan = JSON.parse(fs.readFileSync(path, "utf8"))
    const extra = ["install.sh", "install.ps1"].map((name) => {
      const bytes = fs.readFileSync(`${out}/adea/install/${name}`)
      return { key: `adea/install/${name}`, size: bytes.length,
        sha256: crypto.createHash("sha256").update(bytes).digest("hex"),
        contentType: "text/plain", cacheControl: "no-cache" }
    })
    const at = plan.objects.findIndex((item) => item.key.startsWith("adea/channels/"))
    plan.objects.splice(at === -1 ? plan.objects.length : at, 0, ...extra)
    fs.writeFileSync(path, JSON.stringify(plan, null, 2) + "\n")' "$out"
}

# Uploads the staged plan in order: immutable files first (an existing one must already hold the
# same bytes), channel pointers last, each verified by size after the upload.
upload() {
  local plan="$out/upload-plan.json"
  bun -e '
    const plan = JSON.parse(require("node:fs").readFileSync(process.argv[1], "utf8"))
    for (const o of plan.objects) console.log([o.key, o.size, o.sha256, o.contentType, o.cacheControl].join("\t"))' "$plan" > "$work/objects.tsv"
  say "upload plan ($(wc -l < "$work/objects.tsv" | tr -d ' ') objects, in order) to s3://$bucket via R2 S3 API:"
  cut -f1,2 "$work/objects.tsv" | sed 's/^/  /'
  [ -z "$dry" ] || { say "dry run: nothing uploaded"; return 0; }
  local endpoint="https://$CLOUDFLARE_ACCOUNT_ID.r2.cloudflarestorage.com"
  s3() { AWS_ACCESS_KEY_ID="$R2_ACCESS_KEY_ID" AWS_SECRET_ACCESS_KEY="$R2_SECRET_ACCESS_KEY" \
    AWS_DEFAULT_REGION=auto AWS_REQUEST_CHECKSUM_CALCULATION=when_required \
    aws s3api "$@" --bucket "$bucket" --endpoint-url "$endpoint" --output text; }
  while IFS=$'\t' read -r key size digest type cache; do
    file="$out/$key"
    [ "$(wc -c < "$file" | tr -d ' ')" = "$size" ] && [ "$(sha256 "$file")" = "$digest" ] ||
      { say "refusing: $key changed after staging"; exit 1; }
    if [ "$cache" != no-cache ] && existing=$(s3 head-object --key "$key" --query ContentLength 2>/dev/null); then
      [ "$existing" = "$size" ] || { say "refusing: immutable $key exists with other bytes"; exit 1; }
      say "  exists $key"; continue
    fi
    s3 put-object --key "$key" --body "$file" --content-type "$type" --cache-control "$cache" >/dev/null
    [ "$(s3 head-object --key "$key" --query ContentLength)" = "$size" ] || { say "upload of $key did not verify"; exit 1; }
    say "  uploaded $key"
  done < "$work/objects.tsv"
}

# Links every published file of <tag> on its GitLab release (creating the release when release
# tooling has not), pointing at the feed. Links that already exist are kept.
link_release() { # <tag>
  [ -z "$dry" ] && [ -n "${CI_JOB_TOKEN:-}" ] && [ -n "${CI_API_V4_URL:-}" ] || { say "GitLab release links skipped"; return 0; }
  bun -e '
    const [api, project, token, tag, base, app, outDir] = process.argv.slice(1)
    const fs = require("node:fs")
    const release = JSON.parse(fs.readFileSync(`${outDir}/${app}/${tag}/release.json`, "utf8"))
    const url = `${api}/projects/${project}/releases/${encodeURIComponent(tag)}`
    const call = (method, path, body) => fetch(url + path, { method,
      headers: { "JOB-TOKEN": token, "content-type": "application/json" },
      body: body && JSON.stringify(body) })
    let res = await call("GET", "")
    if (res.status === 404) {
      res = await fetch(`${api}/projects/${project}/releases`, { method: "POST",
        headers: { "JOB-TOKEN": token, "content-type": "application/json" },
        body: JSON.stringify({ tag_name: tag, name: tag, description: `Desktop release ${tag}.` }) })
      if (!res.ok) throw new Error(`creating release ${tag}: ${res.status} ${await res.text()}`)
      res = await call("GET", "")
    }
    if (!res.ok) throw new Error(`reading release ${tag}: ${res.status}`)
    const have = new Set((await res.json()).assets.links.map((link) => link.name))
    const files = [...release.assets.map((a) => a.name), "release.json"]
    for (const name of files) {
      if (have.has(name)) continue
      const link = await call("POST", "/assets/links", { name, url: `${base}${app}/${tag}/${name}`,
        link_type: /\.(json)$/.test(name) ? "other" : "package" })
      if (!link.ok) throw new Error(`linking ${name}: ${link.status} ${await link.text()}`)
      console.log(`  linked ${name}`)
    }' "$CI_API_V4_URL" "$CI_PROJECT_ID" "$CI_JOB_TOKEN" "$1" "https://adea.dev/releases/" "$repo" "$out"
}

if [ "$channel" = stable ]; then
  result=$(bun "$cli/release-promote-cli.js" --local release-config.json "$out")
  say "promotion: $result"
  tag=$(printf '%s' "$result" | bun -e 'const r=JSON.parse(require("node:fs").readFileSync(0,"utf8"));console.log(r.status==="stable"?r.tag:"")')
  [ -n "$tag" ] || { say "nothing to promote"; exit 0; }
  released=$(bun -e 'const l=require(process.argv[1]);console.log(l.releases.find(r=>r.tag===process.argv[2]).sourceSha)' "$out/$repo/index.json" "$tag")
  add_installers "$released"
  upload
  [ -n "$dry" ] || bun "$cli/release-finalize-cli.js" --local release-config.json "$tag"
  exit 0
fi

[ -n "${CI_COMMIT_TAG:-}" ] || { say "refusing: a daily publishes only from a release tag pipeline"; exit 1; }
[ -n "${DESKTOP_UPDATE_SIGNING_KEY_B64:-}" ] || { say "refusing: DESKTOP_UPDATE_SIGNING_KEY_B64 is not set"; exit 1; }
key_id=$(bun -e 'const k=Object.keys(require("./release-config.json").releaseSigningKeys||{});if(k.length!==1)process.exit(1);console.log(k[0])') ||
  { say "refusing: release-config.json must list exactly one releaseSigningKeys entry"; exit 1; }

cut=$(bun "$cli/release-cut-cli.js" --local daily release-config.json "$sha")
say "cut: $cut"
read -r tag status < <(printf '%s' "$cut" | bun -e 'const r=JSON.parse(require("node:fs").readFileSync(0,"utf8"));console.log(r.tag, r.status)')
[ "$tag" = "$CI_COMMIT_TAG" ] || { say "refusing: the daily at $sha is $tag, not the pipeline's tag $CI_COMMIT_TAG"; exit 1; }
if [ "$status" != dispatched ]; then
  say "$tag already publishes $platform; nothing to build"
  link_release "$tag"
  exit 0
fi
say "desktop $repo $tag at $sha: building $platform; windows-x64 SKIPPED (no Windows runner)"

if [ "$repo" = cortana ]; then
  [ -n "${CORTANA_ADDON_SIGNING_KEY_B64:-}" ] || { say "refusing: CORTANA_ADDON_SIGNING_KEY_B64 is not set"; exit 1; }
  CORTANA_ADDON_SIGNING_KEY="$(b64d "$CORTANA_ADDON_SIGNING_KEY_B64")" bun ../../scripts/sign-addon-manifest.mjs --check
fi

export RELEASE_TAG="$tag" SOURCE_SHA="$sha" ADEA_APP_RELEASE_VERSION="${tag#v}" ADEA_APP_RENDERER="$renderer"
staged="$work/staged"
if [ -n "$dry" ]; then say "dry run: would build, sign, stage and upload $tag for $platform"; exit 0; fi
bun run build:release
bun run release:stage-build "$platform" "$staged"
bun run release:inspect --local "$platform" "$staged"
# The private key reaches only the signing process, through its environment.
ADEA_RELEASE_SIGNING_KEY="$(b64d "$DESKTOP_UPDATE_SIGNING_KEY_B64")" ADEA_RELEASE_SIGNING_KEY_ID="$key_id" \
  RELEASE_RUN_ID="${CI_PIPELINE_ID:-$(date -u +%Y%m%d%H%M%S)}" \
  bun "$cli/release-descriptor-staging-cli.js" --local "$staged" release-config.json
bun "$cli/release-publish-cli.js" --local "$staged" release-config.json "$out"
# Command artifacts (Adea's CLI) ride the same release: their archive and cli-daily/stable
# descriptors must be in the plan before anything is uploaded.
bun -e '
  const [plan, cfg, app, tag, platform] = process.argv.slice(1)
  const keys = new Set(JSON.parse(require("node:fs").readFileSync(plan, "utf8")).objects.map((o) => o.key))
  const config = require(cfg), channels = ["daily", "stable"]
  const missing = Object.values(config.commandArtifacts ?? {}).flatMap((artifact) => [
    artifact.platforms[platform].replace("{tag}", tag),
    ...channels.flatMap((channel) => config[`${channel}DiscoveryAssets`].filter((name) =>
      config.descriptors[name].allowedPayloads.includes(artifact.platforms[platform]))),
  ]).filter((name) => !keys.has(`${app}/${tag}/${name}`))
  if (missing.length) { console.error("command artifacts missing from the plan: " + missing.join(", ")); process.exit(1) }' \
  "$out/upload-plan.json" "$PWD/release-config.json" "$repo" "$tag" "$platform"
add_installers "$sha"
# Cortana's App Library add-on joins the plan before release.json; Adea installs it from there.
if [ "$repo" = cortana ]; then
  CORTANA_ADDON_SIGNING_KEY="$(b64d "$CORTANA_ADDON_SIGNING_KEY_B64")" \
    bun ../../scripts/sign-addon-manifest.mjs "$tag" "$platform" "$out"
  bun -e '
    const [plan, tag, platform] = process.argv.slice(1)
    const keys = JSON.parse(require("node:fs").readFileSync(plan, "utf8")).objects.map((o) => o.key)
    const artifact = `cortana/${tag}/cortana-addon-${tag}-${platform}`
    const missing = [artifact, `${artifact}.addon.json`].filter((key) => !keys.includes(key))
    if (missing.length) { console.error("refusing: add-on missing from the plan: " + missing.join(", ")); process.exit(1) }' \
    "$out/upload-plan.json" "$tag" "$platform"
fi
upload
verified=$(bun "$cli/release-finalize-cli.js" --local release-config.json "$tag")
say "verified from the feed: $verified"
link_release "$tag"
