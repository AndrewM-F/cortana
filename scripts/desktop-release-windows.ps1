# The Windows x64 half of Cortana's desktop release lane (.gitlab-ci.yml desktop-daily-windows),
# on the CI-only Windows build host (windows11, shell runner tagged adea-windows).
#
# It prepares the pinned tools, installs the locked workspace and hands the release to Git Bash,
# where the framework's adea-desktop-release builds the CEF package, signs the descriptors, stages
# Cortana-<tag>-windows-x64-Setup.zip, Cortana-<tag>-windows-x64.tar.zst, daily-windows-x64.json, the
# standalone Cortana-<tag>-windows-x64-Setup.exe (listed in dailyRequiredDownloadAssets, built with the
# framework's pinned Zig) and the archive receipt (archive-receipt-windows-x64.json), uploads them to the tag's release on
# https://adea.dev/releases/cortana/ and links them on the GitLab release. A copy of the receipt is
# left in desktop-release-receipts/ for the job's artifacts.
#
# The build is UNSIGNED: there is no Authenticode certificate yet (post-MVP #320). The receipt says
# signed=false, and nothing here may present the package as trusted.
#
# Environment: the protected release variables the Linux and macOS halves use
# (DESKTOP_UPDATE_SIGNING_KEY_B64, CORTANA_ADDON_SIGNING_KEY_B64, CLOUDFLARE_ACCOUNT_ID or
# R2_ENDPOINT, R2_ACCESS_KEY_ID, R2_SECRET_ACCESS_KEY). DESKTOP_RELEASE_DRY_RUN=1 cuts and plans only.
[CmdletBinding()]
param()
$ErrorActionPreference = 'Stop'
Set-StrictMode -Version 3.0

if ($env:CI_COMMIT_TAG -cnotmatch '^v(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)$') {
  throw 'The Windows daily runs only in a release tag pipeline (v<major>.<minor>.<patch>).'
}
if ([Environment]::OSVersion.Platform -ne [PlatformID]::Win32NT -or $env:PROCESSOR_ARCHITECTURE -cne 'AMD64') {
  throw 'The Windows daily needs a Windows x64 runner.'
}
$bash = Join-Path $env:ProgramFiles 'Git\bin\bash.exe'
if (-not (Test-Path -LiteralPath $bash -PathType Leaf)) { throw 'Git Bash is not on this runner.' }
$awsDirectory = Join-Path $env:ProgramFiles 'Amazon\AWSCLIV2'
if (-not $env:DESKTOP_RELEASE_DRY_RUN -and -not (Test-Path -LiteralPath (Join-Path $awsDirectory 'aws.exe'))) {
  throw 'The aws CLI is not on this runner.'
}

$repo = (Get-Location).Path
$env:GIT_TERMINAL_PROMPT = '0'
$env:MISE_LOG_LEVEL = 'error'
# Tools are process-scoped: setup and the release run in this one PowerShell process.
. (Join-Path $repo 'scripts\setup-windows-ci.ps1')
$env:PATH = "$awsDirectory;$env:PATH"

# Bundled Chromium is the Windows renderer (apps/desktop-electrobun/src/app-config.ts); the release
# steps check the staged package against it.
$env:ADEA_APP_RENDERER = 'cef'
$env:DESKTOP_RELEASE_APP_DIR = 'apps/desktop-electrobun'
$env:DESKTOP_RELEASE_RECEIPT_DIR = Join-Path $repo 'desktop-release-receipts'
# The runner's checkout belongs to another account than Git Bash expects; trust it for this job only.
$env:GIT_CONFIG_COUNT = '1'
$env:GIT_CONFIG_KEY_0 = 'safe.directory'
$env:GIT_CONFIG_VALUE_0 = $repo.Replace('\', '/')

& bun install --frozen-lockfile
if ($LASTEXITCODE -ne 0) { throw 'Locked Cortana workspace install failed.' }

$release = @'
set -euo pipefail
test "$(uname -m)" = x86_64
for candidate in node_modules/@adea-ai/app-framework apps/desktop-electrobun/node_modules/@adea-ai/app-framework; do
  if [ -f "$candidate/ci/desktop-release.sh" ]; then framework=$candidate; break; fi
done
[ -n "${framework:-}" ] || { echo "the installed App Framework has no ci/desktop-release.sh"; exit 1; }
for tool in bun node git; do command -v "$tool" >/dev/null || { echo "the Windows runner is missing: $tool"; exit 1; }; done
bash "$framework/ci/desktop-release.sh" daily
'@
& $bash --noprofile --norc -eo pipefail -c $release
if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }
