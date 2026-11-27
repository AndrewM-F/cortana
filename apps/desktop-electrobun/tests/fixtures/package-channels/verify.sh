#!/usr/bin/env bash
# Offline fixture only; caller supplies the verified release-tools 0.10.0 executable.
set -euo pipefail
planner=$(realpath "${1:?path to existing adea-release executable}")
[[ -x $planner ]]
src=$(cd -- "$(dirname -- "$0")" && pwd)
app="$src/../../.."
policy="$src/policy.json"
test "$(jq -r .appId "$policy")" = "$(jq -r .appId "$app/release-config.json")"
for key in homebrew winget; do
  asset=$(jq -r --arg key "$key" '.channels[$key].artifact' "$policy")
  jq -e --arg asset "$asset" '.platforms[][] | select(. == $asset)' "$app/release-config.json" >/dev/null
done
work=$(mktemp -d)
trap 'rm -rf -- "$work"' EXIT
tag=v9.0.0
declare -a rows=()
for format in macos-arm64.dmg windows-x64-Setup.zip linux-x64.deb; do
  name="Cortana-$tag-$format"
  digest=$(printf 'fixture:%s\n' "$name" | sha256sum)
  rows+=("$(jq -cn --arg name "$name" --arg hash "${digest%% *}" '{name:$name,size:42,sha256:$hash}')")
done
assets=$(printf '%s\n' "${rows[@]}" | jq -s .)
source=$(printf '1%.0s' {1..40})
app_id=$(jq -r .appId "$policy")
jq -n --arg app "$app_id" --arg tag "$tag" --arg src "$source" --argjson assets "$assets" \
  '{schema:"framework/daily-batch/v1",identity:{appId:$app,tag:$tag,sourceSha:$src},artifacts:$assets}' >"$work/daily.json"
jq -n --arg tag "$tag" --argjson assets "$assets" \
  '{tag:$tag,channel:"stable",assets:$assets}' >"$work/stable.json"
for c in daily stable; do
  jq --arg c "$c" ' .channels.apt.suite=$c ' "$policy" >"$work/$c.policy.json"
  "$planner" package-channels "$work/$c.policy.json" "$work/$c.json" "$work/$c"
  jq -e --arg c "$c" --arg app "$app_id" --arg tag "$tag" '
    .appId==$app and .tag==$tag and .channel==$c and
    (.channels | keys == ["apt","homebrew","winget"]) and
    (.channels | to_entries | all(.value.status=="planned"))
  ' "$work/$c/package-channels.json" >/dev/null
done
jq -e '[.channels.homebrew.catalogEligible, .channels.winget.catalogEligible] == [false,false]' "$work/daily/package-channels.json" >/dev/null
jq -e '[.channels.homebrew.catalogEligible, .channels.winget.catalogEligible] == [true,true]' "$work/stable/package-channels.json" >/dev/null
test -f "$work/daily/homebrew/Casks/cortana-fixture@daily.rb"
test -f "$work/stable/homebrew/Casks/cortana-fixture.rb"
test -f "$work/stable/winget/manifests/c/CortanaFixture/Cortana/9.0.0/CortanaFixture.Cortana.installer.yaml"
grep -rFq 'https://cortana-fixture.example.invalid/apt/' "$work/stable/apt"
jq '.artifacts |= map(select(.name | endswith(".deb") | not))' "$work/daily.json" >"$work/no-deb.json"
if "$planner" package-channels "$work/daily.policy.json" "$work/no-deb.json" "$work/no-deb"; then
  echo "missing artifact should fail the requested channel" >&2; exit 1
fi
jq -e '.channels.apt.status == "failed" and .channels.homebrew.status == "planned" and .channels.winget.status == "planned"' "$work/no-deb/package-channels.json" >/dev/null
jq '.identity.appId="unrelated.fixture.app"' "$work/daily.json" >"$work/wrong-app.json"
if "$planner" package-channels "$policy" "$work/wrong-app.json" "$work/wrong-app"; then
  echo "wrong product should fail planning" >&2; exit 1
fi
test ! -e "$work/wrong-app/package-channels.json"
echo 'PASS: Cortana fixture renders Daily/Stable Brew, WinGet, APT; rejects missing artifact and wrong app'
