#!/usr/bin/env bash
# Publishes Cortana's signed pacman repository for the release the feed's Stable pointer names.
# The pacman-repository job runs it as root in the Arch image the framework pins for its own
# publisher. The framework's ci/pacman-repo.sh starts that image through Docker, which CI job
# containers do not have, so this runs the same stages in the job container and reuses the
# framework's verified PKGBUILD (`publish-arch`) and its bucket helpers.
#
# The repository never goes back to an older version, and a rerun for the version it already serves
# changes nothing.
#
# Environment:
#   CORTANA_PACKAGING_GPG_KEY_B64   base64 of the ASCII-armored packaging private key; without it
#                                   nothing is built or published and the script succeeds
#   CLOUDFLARE_ACCOUNT_ID, R2_ACCESS_KEY_ID, R2_SECRET_ACCESS_KEY   release feed credentials
#   R2_BUCKET                       default adea-releases
set -euo pipefail

say() { printf '%s\n' "$*"; }
refuse() { say "refusing: $*" >&2; exit 1; }

if [ -z "${CORTANA_PACKAGING_GPG_KEY_B64:-}" ]; then
  say 'skipped: CORTANA_PACKAGING_GPG_KEY_B64 is not set; the pacman repository is unchanged'
  exit 0
fi
for name in CLOUDFLARE_ACCOUNT_ID R2_ACCESS_KEY_ID R2_SECRET_ACCESS_KEY; do
  [ -n "${!name:-}" ] || refuse "$name is not set"
done
for tool in aws bun curl gpg tar; do
  command -v "$tool" >/dev/null || refuse "$tool is not installed"
done

cd "$(dirname "${BASH_SOURCE[0]}")/../../apps/desktop-electrobun"
framework=$PWD/node_modules/@adea-ai/app-framework/ci
# shellcheck disable=SC2034 # read by the framework's bucket helpers
bucket=${R2_BUCKET:-adea-releases}

IFS=$'\t' read -r feed pkgname repo prefix key_name fingerprint < <(bun -e '
  const { releaseFeed, archPackage: arch } = require("./release-config.json")
  const { name, base, publicKey, keyFingerprint } = arch.repository
  if (arch.channel !== "stable") throw new Error("archPackage.channel must be stable")
  if (!/^[A-F0-9]{40}$/.test(keyFingerprint)) throw new Error("the packaging key is not pinned")
  if (!base.startsWith(releaseFeed.base)) throw new Error("the repository is outside the feed")
  console.log([releaseFeed.base + releaseFeed.app, arch.pkgname, name,
    base.slice(releaseFeed.base.length) + "x86_64", publicKey.split("/").pop(), keyFingerprint].join("\t"))') ||
  refuse 'release-config.json does not describe the pacman repository'

# Read from the pipe, so a wrong key stops here without reaching the disk.
primary=$(printf '%s' "$CORTANA_PACKAGING_GPG_KEY_B64" | base64 -d 2>/dev/null |
  gpg --batch --with-colons --show-keys 2>/dev/null |
  awk -F: '$1=="sec" {want=1; next} want && $1=="fpr" {print $10; want=0}') || true
[ "$primary" = "$fingerprint" ] ||
  refuse "the packaging key is ${primary:-unreadable}, not the pinned $fingerprint"

# GnuPG's agent socket needs a short path, and the unprivileged build a parent it can enter.
work=$(mktemp -d /tmp/cortana-pacman.XXXXXX)
build=$(mktemp -d /tmp/cortana-makepkg.XXXXXX)
export GNUPGHOME=$work/gnupg
cleanup() {
  gpgconf --kill all >/dev/null 2>&1 || true
  rm -rf -- "$work" "$build"
}
trap cleanup EXIT
mkdir "$work/pkg" "$work/out" "$work/served"
mkdir -m 700 "$GNUPGHOME"
# shellcheck source=/dev/null
source "$framework/desktop-release-feed.sh"
# shellcheck source=/dev/null
source "$framework/pacman-repo-upload.sh"

curl -fsSL --retry 3 --proto '=https' "$feed/channels/stable.json" -o "$work/stable.json" ||
  refuse 'could not read the Stable pointer'
tag=$(bun -e 'console.log(require(process.argv[1]).tag)' "$work/stable.json")
[[ "$tag" =~ ^v(0|[1-9][0-9]*)(\.(0|[1-9][0-9]*)){2}$ ]] || refuse "invalid Stable tag $tag"
version=${tag#v}-1

# The bucket, not the public cache, says what users can already have installed.
found=$(pacman_fetch_signature "$prefix/$repo.db" "$work/served/db") || exit 1
if [ "$found" = present ]; then
  served=$(tar -xzOf "$work/served/db" --wildcards "$pkgname-*/desc" |
    awk '$0=="%VERSION%" {getline; print}') || refuse 'could not read the published index'
  [[ "$served" =~ ^[0-9]+\.[0-9]+\.[0-9]+-[0-9]+$ ]] ||
    refuse "the published index has no single $pkgname version"
  # The index is uploaded last, so everything it names is already there.
  [ "$served" != "$version" ] || { say "the pacman repository already serves $served"; exit 0; }
  [ "$(printf '%s\n' "$served" "$version" | sort -V | tail -1)" = "$version" ] ||
    refuse "Stable is $version but the pacman repository already serves $served"
  say "updating the pacman repository from $served to $version"
fi

for tool in fakeroot makepkg repo-add setpriv; do
  command -v "$tool" >/dev/null || refuse "$tool is not installed"
done

# GitLab answers anonymous reads of the licence with 429 when one address asks too often.
retry() {
  local wait
  for wait in 30 90; do
    "$@" && return
    say "retrying in $wait seconds"
    sleep "$wait"
  done
  "$@"
}

# Rendered only for the current Stable, from the archive its signed descriptor binds.
render() {
  bun node_modules/@adea-ai/app-framework-release-tools/dist/cli.js \
    publish-arch release-config.json "$tag" --dry-run --print "$work/pkg" >"$work/arch.log"
}
{ retry render && [ -f "$work/pkg/PKGBUILD" ]; } || refuse "the package was not rendered: $(head -c 400 "$work/arch.log")"

signed_by_pin() { # <signature> <file>
  gpg --batch --status-fd 1 --verify "$1" "$2" 2>/dev/null |
    awk -v pin="$fingerprint" '$2=="VALIDSIG" {seen++; if ($NF==pin) good++} END {exit !(seen==1 && good==1)}'
}
import_key() {
  printf '%s' "$CORTANA_PACKAGING_GPG_KEY_B64" | base64 -d | gpg --batch --quiet --import
  unset CORTANA_PACKAGING_GPG_KEY_B64
}
sign() { gpg --batch --yes --local-user "$fingerprint" --output "$1.sig" --detach-sign "$1"; }

package=$pkgname-$version-x86_64.pkg.tar.zst
cd "$work/out"
# A build is not byte-stable, so an interrupted run's package is reused, never replaced. Its
# signature was uploaded first, so a stored package always has one to check.
found=$(pacman_fetch_signature "$prefix/$package" "$package") || exit 1
if [ "$found" = present ]; then
  import_key
  found=$(pacman_fetch_signature "$prefix/$package.sig" "$package.sig") || exit 1
  if [ "$found" != present ] || ! signed_by_pin "$package.sig" "$package"; then
    refuse "the stored $package is not signed by the pinned key"
  fi
  say "reusing the stored $package"
else
  # Built before the private key is on disk, as an account that owns nothing else and with an
  # environment that names no secret.
  say "building $package"
  cp -- "$work/pkg/PKGBUILD" "$build/"
  chown -R 65534:65534 "$build"
  run_makepkg() {
    (cd "$build" && setpriv --reuid=65534 --regid=65534 --clear-groups --no-new-privs \
      env -i PATH="$PATH" HOME="$build" LANG=C.UTF-8 PACKAGER='Adea <release at adea dot dev>' \
      makepkg --nodeps --noconfirm --cleanbuild)
  }
  retry run_makepkg >"$work/makepkg.log" 2>&1 ||
    { tail -30 "$work/makepkg.log"; refuse 'makepkg failed'; }
  [ -f "$build/$package" ] && [ ! -L "$build/$package" ] || refuse "makepkg did not write $package"
  install -m 0644 -- "$build/$package" "$package"
  import_key
  sign "$package"
fi

repo-add --quiet "$repo.db.tar.gz" "$package" >/dev/null
# The bucket has no symlinks: store the indexes under the names pacman asks for.
for index in db files; do
  rm -- "$repo.$index"
  cp -- "$repo.$index.tar.gz" "$repo.$index"
  sign "$repo.$index"
  cp -- "$repo.$index.sig" "$repo.$index.tar.gz.sig"
done
for name in "$package" "$repo".{db,files}{,.tar.gz}; do
  signed_by_pin "$name.sig" "$name" || refuse "$name is not signed by the pinned key"
done
gpg --batch --armor --export "$fingerprint" >"$key_name"
cp -- "$work/pkg/install.sh" "$work/pkg/pacman.conf" .

put() { # <file> <content-type>
  feed_s3 put-object --key "$prefix/$1" --body "$1" --content-type "$2" --cache-control no-cache >/dev/null
}
# The index pacman reads goes last: until then users keep the version they have.
put "$package.sig" application/pgp-signature
pacman_put_immutable "$prefix/$package" "$package" application/octet-stream
put "$key_name" application/pgp-keys
put install.sh text/x-shellscript
put pacman.conf text/plain
for name in "$repo".{files.tar.gz.sig,files.tar.gz,files.sig,files,db.tar.gz.sig,db.tar.gz,db.sig,db}; do
  put "$name" application/octet-stream
done
say "published $package to the $repo pacman repository"
