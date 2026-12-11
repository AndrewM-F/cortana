[CmdletBinding()]
param([Parameter(Mandatory = $true)][string]$OutputDirectory)
$ErrorActionPreference = 'Stop'
Set-StrictMode -Version 3.0
if ($env:CI -cne 'true' -or $env:GITLAB_CI -cne 'true' -or $env:CI_SERVER_URL -cne 'https://gitlab.com' -or
    $env:CI_PROJECT_ID -cne '88668306' -or $env:CI_COMMIT_REF_PROTECTED -cne 'true' -or
    $env:CI_COMMIT_BRANCH -cne 'main' -or $env:CI_COMMIT_TAG -or $env:SHADOW_EXPECTED_SHA -or
    $env:CI_COMMIT_SHA -cnotmatch '^[0-9a-f]{40}$' -or $env:CI_JOB_ID -cnotmatch '^[1-9][0-9]{0,19}$' -or
    $env:CI_RUNNER_EXECUTABLE_ARCH -cne 'windows/amd64' -or
    [Environment]::OSVersion.Platform -ne [PlatformID]::Win32NT -or $env:PROCESSOR_ARCHITECTURE -cne 'AMD64') {
  throw 'The unsigned Cortana Windows candidate requires a GitLab Windows x64 job on protected main.'
}
foreach ($name in @('CLOUDFLARE_ACCOUNT_ID', 'R2_ACCESS_KEY_ID', 'R2_SECRET_ACCESS_KEY', 'DESKTOP_UPDATE_SIGNING_KEY_B64', 'GITLAB_RELEASE_TOKEN', 'GITLAB_EVIDENCE_TOKEN', 'NPM_ID_TOKEN', 'NPM_TOKEN')) {
  if ($null -ne [Environment]::GetEnvironmentVariable($name, [EnvironmentVariableTarget]::Process)) {
    throw 'The unsigned Cortana Windows candidate job must run without release credentials.'
  }
}

$repo = (Get-Location).Path
$head = & git.exe --no-replace-objects rev-parse HEAD
if ($LASTEXITCODE -ne 0 -or $head -cne $env:CI_COMMIT_SHA) { throw 'Source bundle checkout mismatch.' }
$dirty = & git.exe status --porcelain --untracked-files=all
if ($LASTEXITCODE -ne 0 -or $dirty) { throw 'A clean verified source bundle is required.' }
if (Test-Path -LiteralPath $OutputDirectory) { throw 'Windows artifact output already exists.' }

$vswhere = Join-Path ${env:ProgramFiles(x86)} 'Microsoft Visual Studio\Installer\vswhere.exe'
if (-not (Test-Path -LiteralPath $vswhere -PathType Leaf)) { throw 'Visual Studio discovery is unavailable.' }
$vs = & $vswhere -latest -products '*' -requires Microsoft.VisualStudio.Component.VC.Tools.x86.x64 -property installationPath
if ($LASTEXITCODE -ne 0 -or -not $vs) { throw 'Visual Studio native x64 C++ build tools are required.' }

$work = Join-Path ([IO.Path]::GetTempPath()) ('cortana-win-' + [Guid]::NewGuid().ToString('N'))
New-Item -ItemType Directory -Path $work | Out-Null
try {
  $env:RUNNER_TEMP = $work
  $env:GIT_TERMINAL_PROMPT = '0'
  $env:ADEA_APP_RENDERER = 'native'
  . (Join-Path $repo 'scripts\ci\setup-windows-ci.ps1')
  & bun install --frozen-lockfile
  if ($LASTEXITCODE -ne 0) { throw 'Locked Cortana workspace install failed.' }
  $package = Join-Path $repo 'apps/desktop-electrobun/node_modules/@adea-ai/app-framework-release-tools/dist'
  . (Join-Path $package 'windows-candidate-inputs.ps1')
  & bun run --cwd apps/desktop-electrobun build:release
  if ($LASTEXITCODE -ne 0) { throw 'Native Cortana Windows build failed.' }

  $config = Get-Content -LiteralPath 'apps/desktop-electrobun/release-config.json' -Raw | ConvertFrom-Json
  if ($config.appName -cne 'Cortana' -or $config.appId -cne 'ai.cortana.desktop.electrobun' -or
      $config.versionSource.kind -cne 'source-manifest' -or $config.versionSource.path -cne 'apps/web/package.json') {
    throw 'Unexpected protected Windows candidate identity.'
  }
  $version = (Get-Content -LiteralPath $config.versionSource.path -Raw | ConvertFrom-Json).version
  if ($version -cnotmatch '^(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)$') { throw 'Invalid Cortana candidate version.' }
  $tag = "v$version"
  $template = 'Cortana-{tag}-windows-x64-Setup.exe'
  $archiveTemplate = 'Cortana-{tag}-windows-x64.tar.zst'
  if ($config.dailyRequiredDownloadAssets -cnotcontains $template -or $config.platforms.'windows-x64' -cnotcontains $archiveTemplate) {
    throw 'Protected release config does not declare these Windows downloads.'
  }
  $profile = @{
    dailyReleaseProfile = 'desktop-v2'
    appName = $config.appName
    appId = $config.appId
    platforms = @{ 'windows-x64' = @($template, $archiveTemplate) }
  }
  $profilePath = Join-Path $work 'candidate-profile.json'
  [IO.File]::WriteAllText($profilePath, ($profile | ConvertTo-Json -Compress -Depth 4), [Text.UTF8Encoding]::new($false))

  $built = Join-Path $repo 'apps/desktop-electrobun/artifacts'
  $builtZip = Join-Path $built 'win-x64-Cortana-Setup.zip'
  $builtArchive = Join-Path $built 'stable-win-x64-Cortana.tar.zst'
  $null = Assert-ReleaseWindowsFile $builtArchive 1GB
  $archiveName = $archiveTemplate.Replace('{tag}', $tag)
  $archivePath = Join-Path $work $archiveName
  [IO.File]::Copy($builtArchive, $archivePath, $false)

  $members = Join-Path $work 'hutch'
  Expand-ReleaseHutchSetup $builtZip $config.appName $members
  $zig = Get-ReleaseWindowsZig $work

  $exeName = $template.Replace('{tag}', $tag)
  $exe = Join-Path $work $exeName
  $cli = Join-Path $package 'cli.js'
  $null = Assert-ReleaseWindowsFile $cli 64MB
  & bun $cli build-windows-standalone $profilePath $tag $members $archivePath $zig.Path $zig.Sha256 $exe
  if ($LASTEXITCODE -ne 0) { throw 'Shared Windows standalone candidate build failed.' }
  $exeFile = Assert-ReleaseWindowsFile $exe 2GB
  $archiveFile = Assert-ReleaseWindowsFile $archivePath 1GB
  $receipt = @{
    schema = 'private-cortana-windows-installer/v1'
    releaseAuthorized = $false
    signed = $false
    nativeClientInstallVerified = $false
    platform = 'windows-x64'
    tag = $tag
    sourceSha = $head
    artifacts = @(
      @{ name = $exeName; size = $exeFile.Length; sha256 = (Get-ReleaseWindowsSha256 $exe) }
      @{ name = $archiveName; size = $archiveFile.Length; sha256 = (Get-ReleaseWindowsSha256 $archivePath) }
    )
  }
  New-Item -ItemType Directory -Path $OutputDirectory | Out-Null
  [IO.File]::Copy($exe, (Join-Path $OutputDirectory $exeName), $false)
  [IO.File]::Copy($archivePath, (Join-Path $OutputDirectory $archiveName), $false)
  [IO.File]::WriteAllText((Join-Path $OutputDirectory 'private-windows-installer.json'),
    ($receipt | ConvertTo-Json -Compress -Depth 4), [Text.UTF8Encoding]::new($false))
} finally {
  Remove-Item -LiteralPath $work -Recurse -Force -ErrorAction SilentlyContinue
}
