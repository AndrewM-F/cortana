#!/usr/bin/env bash
# Independent disposable VM: test the packages, not the build tree; do not publish.
set -euo pipefail
set +x
unset CLOUDFLARE_ACCOUNT_ID R2_ACCESS_KEY_ID R2_SECRET_ACCESS_KEY DESKTOP_UPDATE_SIGNING_KEY_B64
unset GITLAB_RELEASE_TOKEN GITLAB_EVIDENCE_TOKEN NPM_ID_TOKEN NPM_TOKEN
refuse() { printf '%s\n' "$*" >&2; exit 1; }
[ "${CIRCLECI:-}" = true ] && [ "${CIRCLE_BRANCH:-}" = main ] &&
  [ -z "${CIRCLE_TAG:-}" ] && [[ "${CIRCLE_SHA1:-}" =~ ^[0-9a-f]{40}$ ]] &&
  [ "$(uname -s)/$(uname -m)" = Linux/aarch64 ] && [ "$(id -u)" -ne 0 ] ||
  refuse "Cortana install smoke requires untagged protected native ARM64 CircleCI"
if [ "$(git rev-parse HEAD)" != "$CIRCLE_SHA1" ] ||
  ! git merge-base --is-ancestor "$CIRCLE_SHA1" refs/remotes/origin/main; then
  refuse "Smoke checkout does not match the protected source"
fi
. /etc/os-release
[ "$ID/$VERSION_ID" = ubuntu/24.04 ] && [ "$(dpkg --print-architecture)" = arm64 ] ||
  refuse "Expected the native Ubuntu 24.04 install host"

candidate=/tmp/cortana-linux-arm64-candidate
metadata="$candidate/private-linux-format-build.json"
report=/tmp/cortana-linux-arm64-smoke
[ -d "$candidate" ] && [ ! -L "$candidate" ] &&
  [ -f "$metadata" ] && [ ! -L "$metadata" ] && [ "$(stat -c %s "$metadata")" -le 65536 ] &&
  [ ! -e "$report" ] || refuse "Expected only a bounded same-workflow candidate transfer"
version="$(node -p 'require("./apps/web/package.json").version')"
[[ "$version" =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]] || refuse "Invalid protected product version"
stem="Cortana-v$version-linux-arm64"
deb="$candidate/$stem.deb"
image="$candidate/$stem.AppImage"
jq -e --arg source "$CIRCLE_SHA1" --arg tag "v$version" --arg deb "$stem.deb" \
  --arg image "$stem.AppImage" '
    .schema == "private-linux-package-formats/v1" and .releaseAuthorized == false and
    .appName == "Cortana" and .sourceSha == $source and .tag == $tag and .platform == "linux-arm64" and
    (.artifacts | length == 2 and (map(.name) | sort) == ([$deb,$image] | sort) and
      all(.[]; .size > 0 and .size <= 1073741824 and (.sha256 | test("^[0-9a-f]{64}$"))))
  ' "$metadata" >/dev/null || refuse "Workspace receipt does not match this candidate"
for f in "$deb" "$image"; do
  [ -f "$f" ] && [ ! -L "$f" ] || refuse "Candidate file not regular"
  read -r size expected < <(jq -r --arg name "${f##*/}" '.artifacts[]|select(.name==$name)|[.size,.sha256]|@tsv' "$metadata")
  [ "$(stat -c %s "$f")" = "$size" ] &&
    [ "$(sha256sum "$f" | cut -d ' ' -f1)" = "$expected" ] ||
    refuse "Candidate file bytes disagree with receipt"
done

if [ -e /usr/bin/cortana-desktop ] ||
  dpkg-query -W -f='${db:Status-Abbrev}' cortana-desktop 2>/dev/null | grep -q '^ii'; then
  refuse "The Debian package must start from a clean host"
fi
[ "$(dpkg-deb -f "$deb" Package)" = cortana-desktop ] &&
  [ "$(dpkg-deb -f "$deb" Architecture)" = arm64 ] &&
  [ "$(dpkg-deb -f "$deb" Version)" = "$version" ] || refuse "Debian control identity mismatch"

mkdir -- "$report"
sudo apt-get update
# Runtime library dependencies must be resolved by the .deb, not a preinstalled build toolchain.
sudo apt-get install -y --no-install-recommends xvfb xauth dbus-x11 gnome-keyring libsecret-tools
package_inventory() {
  dpkg-query -W -f='${db:Status-Abbrev}\t${binary:Package}\t${Version}\n' |
    awk -F '\t' '$1 ~ /^ii/ {print $2 "\t" $3}' | LC_ALL=C sort
}
package_inventory > "$report/before-deb.tsv"
sudo apt-get install -y --no-install-recommends "$deb"
[ "$(dpkg-query -W -f='${Status} ${Version}' cortana-desktop)" = "install ok installed $version" ]
run() {
  local launcher="$1" name="$2" log="$report/$2.log"
  APPIMAGE_EXTRACT_AND_RUN=1 bash scripts/run-linux-desktop-smoke-session.sh bun -e '
    import { runSmoke } from "./apps/desktop-electrobun/scripts/smoke.ts";
    await runSmoke(process.argv[1], 180_000, false);
  ' "$launcher" 2>&1 | tee "$log"
  sed -n 's/^.*CORTANA_DESKTOP_SMOKE_RESULT=pass //p' "$log" |
    jq -es --arg version "$version" 'length == 1 and .[0].desktop_version == $version' >/dev/null ||
    refuse "The $name launcher did not report the protected version"
}
run /usr/bin/cortana-desktop deb
sudo apt-get purge -y cortana-desktop
[ ! -e /usr/bin/cortana-desktop ] || refuse "Debian purge left the installed launcher"
package_inventory > "$report/appimage-runtime.tsv"
# Package versions newly present after the .deb install and purge; the AppImage inherits them.
LC_ALL=C comm -13 "$report/before-deb.tsv" "$report/appimage-runtime.tsv" > "$report/deb-retained-dependencies.tsv"
chmod +x "$image"
# Run the actual AppImage runtime with extract-and-run (no FUSE requirement on this VM).
run "$image" appimage

jq --rawfile retained "$report/deb-retained-dependencies.tsv" '
  {schema:"private-cortana-linux-install-smoke/v1",releaseAuthorized:false,sourceSha,tag,platform,artifacts,
   Debian:"fresh-apt-install-launch-purge",
   AppImage:"extract-and-run-after-debian-runtime-prerequisites",
   appImageFreshBaselineVerified:false, appImageFuseVerified:false, upgradeVerified:false,
   appImageInheritedPackageVersions:($retained | split("\n") | map(select(length > 0) | split("\t") |
     {package:.[0], version:.[1]}))}
' "$metadata" > "$report/install-smoke.json"
