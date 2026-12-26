#!/usr/bin/env bash
# One disposable, instrumented predecessor. Only the updater may start its successor.
set -euo pipefail
[[ "${RUNNER_ENVIRONMENT:-}" == github-hosted && "$RUNNER_OS" == macOS && "$RUNNER_ARCH" == X64 ]]
[[ "$(uname -m)" == x86_64 ]]
root=$(mktemp -d "$RUNNER_TEMP/cortana-upgrade.XXXXXX")
cd "$root"
root=$(pwd -P)
framework="$RUNNER_TEMP/framework"
test "$(git -C "$framework" rev-parse HEAD)" = "$FRAMEWORK_REV"
curl -fLsS --retry 3 -o base.tar.zst https://github.com/AndrewM-F/cortana/releases/download/v0.96.4/Cortana-v0.96.4-macos-x64.tar.zst
echo '95f71165b614e7461c4ece16af845bdcc0523035adc8f48e7865d00d6402d75f  base.tar.zst' | shasum -a 256 -c -
zstd -dc base.tar.zst | tar -xf -
bundle="$root/Cortana.app"
resources="$bundle/Contents/Resources"
launcher="$bundle/Contents/MacOS/launcher"
lipo "$launcher" -verify_arch x86_64
bun "$GITHUB_WORKSPACE/scripts/release/prepare-intel-updater.mjs" "$framework" "$resources"
codesign --force --sign - --preserve-metadata=entitlements,requirements,flags "$bundle"
codesign --verify "$bundle"
export CORTANA_DESKTOP_SMOKE=1 CORTANA_DESKTOP_SMOKE_RESULT_FILE="$root/restarted.txt"
export CORTANA_UPGRADE_RECEIPT="$root/offered.json"
cd "$(dirname "$launcher")"
"$launcher" &
first=$!
for i in {1..480}; do
  if [[ -s "$CORTANA_DESKTOP_SMOKE_RESULT_FILE" ]] && ! kill -0 "$first" 2>/dev/null; then break; fi
  sleep 1
done
if kill -0 "$first" 2>/dev/null; then echo 'Predecessor failed to exit'; exit 1; fi
wait "$first"
test -s "$CORTANA_UPGRADE_RECEIPT"
test -s "$CORTANA_DESKTOP_SMOKE_RESULT_FILE"
cd "$root"
echo '2790a64dae3f7ccd354c522fbf1c46d422274480b96d2a4416aa7dc4fb4ca420  Cortana.app/Contents/Resources/app/bun/index.js' | shasum -a 256 -c -
bun -e '
  const offered = await Bun.file("offered.json").json()
  const installed = await Bun.file("Cortana.app/Contents/Resources/version.json").json()
  const report = await Bun.file("restarted.txt").text()
  const info = JSON.parse(/^CORTANA_DESKTOP_SMOKE_RESULT=pass (.+)$/m.exec(report)?.[1] ?? "null")
  if (offered.from !== "0.96.4" || offered.to !== "0.96.5" ||
      installed.version !== offered.to || info?.desktop_version !== installed.version ||
      installed.identifier !== "ai.cortana.desktop.electrobun") throw Error("Upgrade verification failed")
  console.log(JSON.stringify({ ...offered, installed: installed.version, relaunched: info.desktop_version,
    framework: process.env.FRAMEWORK_REV, platform: process.platform, arch: process.arch }))
'
