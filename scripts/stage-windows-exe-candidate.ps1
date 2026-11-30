[CmdletBinding()]
param([Parameter(Mandatory = $true)][string]$OutputDirectory)
$ErrorActionPreference = 'Stop'
Set-StrictMode -Version 3.0
foreach ($name in @('CLOUDFLARE_ACCOUNT_ID', 'R2_ACCESS_KEY_ID', 'R2_SECRET_ACCESS_KEY', 'DESKTOP_UPDATE_SIGNING_KEY_B64', 'GITLAB_RELEASE_TOKEN', 'GITLAB_EVIDENCE_TOKEN', 'NPM_ID_TOKEN', 'NPM_TOKEN')) {
  Remove-Item -LiteralPath "Env:$name" -ErrorAction SilentlyContinue
}
if ($env:CI -cne 'true' -or $env:CIRCLECI -cne 'true' -or $env:CIRCLE_PROJECT_ID -cne '4f849386-d530-4570-8f19-a7514df64210' -or
    $env:CIRCLE_BRANCH -cne 'main' -or $env:CIRCLE_TAG -or $env:CIRCLE_SHA1 -cnotmatch '^[0-9a-f]{40}$' -or
    $env:PROCESSOR_ARCHITECTURE -cne 'AMD64' -or $env:ADEA_CI_RESOURCE_CLASS -cne 'windows.medium') {
  throw 'The unsigned Windows candidate must run on hosted Windows x64 for protected main.'
}

function Assert-RegularFile([string]$Path, [long]$Maximum) {
  $item = Get-Item -LiteralPath $Path
  if ($item.PSIsContainer -or ($item.Attributes -band [IO.FileAttributes]::ReparsePoint) -or $item.Length -lt 1 -or $item.Length -gt $Maximum) {
    throw "Not a regular bounded file: $([IO.Path]::GetFileName($Path))"
  }
  return $item
}
function Get-Sha256([string]$Path) {
  return (Get-FileHash -LiteralPath $Path -Algorithm SHA256).Hash.ToLowerInvariant()
}

$repo = (Get-Location).Path
$head = & git.exe rev-parse HEAD
if ($LASTEXITCODE -ne 0 -or $head -cne $env:CIRCLE_SHA1) { throw 'Source bundle checkout mismatch.' }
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
  . .\scripts\setup-windows-ci.ps1
  & bun install --frozen-lockfile
  if ($LASTEXITCODE -ne 0) { throw 'Locked Cortana workspace install failed.' }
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
  $null = Assert-RegularFile $builtZip 1GB
  $null = Assert-RegularFile $builtArchive 1GB
  $archiveName = $archiveTemplate.Replace('{tag}', $tag)
  $archivePath = Join-Path $work $archiveName
  [IO.File]::Copy($builtArchive, $archivePath, $false)

  Add-Type -AssemblyName System.IO.Compression
  Add-Type -AssemblyName System.IO.Compression.FileSystem
  $members = Join-Path $work 'hutch'
  New-Item -ItemType Directory -Path (Join-Path $members '.installer') -Force | Out-Null
  $expected = [ordered]@{
    'Cortana-Setup.exe' = 256MB
    '.installer/Cortana-Setup.metadata.json' = 1MB
    '.installer/Cortana-Setup.tar.zst' = 1GB
  }
  $zip = [IO.Compression.ZipFile]::OpenRead($builtZip)
  try {
    if ($zip.Entries.Count -gt 4) { throw 'Unexpected Hutch ZIP members.' }
    # Windows PowerShell 5.1 Compress-Archive writes backslashes; other ZIP writers
    # use forward slashes. Normalize only the separator, never the file name or case.
    foreach ($entry in $zip.Entries) {
      $memberName = $entry.FullName.Replace('\', '/')
      if ($memberName -ceq '.installer/' -and $entry.Length -eq 0) { continue }
      if ($expected.Keys -cnotcontains $memberName) { throw 'Unexpected Hutch ZIP path.' }
    }
    foreach ($name in $expected.Keys) {
      $entries = @($zip.Entries | Where-Object { $_.FullName.Replace('\', '/') -ceq $name })
      if ($entries.Count -ne 1 -or $entries[0].Length -lt 1 -or $entries[0].Length -gt $expected[$name]) { throw 'Missing or invalid Hutch ZIP member.' }
      $destination = Join-Path $members $name
      [IO.Compression.ZipFileExtensions]::ExtractToFile($entries[0], $destination, $false)
      $null = Assert-RegularFile $destination $expected[$name]
    }
  } finally {
    $zip.Dispose()
  }

  # Download and verify the complete official ZIP before extracting its bundled compiler and stdlib.
  $zigZip = Join-Path $work 'zig.zip'
  $zigZipSha = '3a0ed1e8799a2f8ce2a6e6290a9ff22e6906f8227865911fb7ddedc3cc14cb0c'
  $zigExeSha = 'd408dd38eed3e5204af841bcebf70502a4dbbb8399a3a3262be55059370bc018'
  & curl.exe --fail --silent --show-error --proto '=https' --max-filesize 92614574 --retry 2 --output $zigZip 'https://ziglang.org/download/0.15.2/zig-x86_64-windows-0.15.2.zip'
  if ($LASTEXITCODE -ne 0) { throw 'Pinned Zig archive download failed.' }
  $zigZipFile = Assert-RegularFile $zigZip 92614574
  if ($zigZipFile.Length -ne 92614574 -or (Get-Sha256 $zigZip) -cne $zigZipSha) { throw 'Pinned Zig archive digest mismatch.' }
  Expand-Archive -LiteralPath $zigZip -DestinationPath $work
  $zig = Join-Path $work 'zig-x86_64-windows-0.15.2/zig.exe'
  $zigFile = Assert-RegularFile $zig 176669696
  if ($zigFile.Length -ne 176669696 -or (Get-Sha256 $zig) -cne $zigExeSha) { throw 'Pinned Zig executable digest mismatch.' }

  $exeName = $template.Replace('{tag}', $tag)
  $exe = Join-Path $work $exeName
  $cli = Join-Path $repo 'apps/desktop-electrobun/node_modules/@adea-ai/app-framework-release-tools/dist/cli.js'
  $null = Assert-RegularFile $cli 64MB
  & bun $cli build-windows-standalone $profilePath $tag $members $archivePath $zig $zigExeSha $exe
  if ($LASTEXITCODE -ne 0) { throw 'Shared Windows standalone candidate build failed.' }
  $exeFile = Assert-RegularFile $exe 2GB
  $archiveFile = Assert-RegularFile $archivePath 1GB
  $receipt = @{
    schema = 'private-cortana-windows-installer/v1'
    releaseAuthorized = $false
    signed = $false
    nativeClientInstallVerified = $false
    platform = 'windows-x64'
    tag = $tag
    sourceSha = $env:CIRCLE_SHA1
    artifacts = @(
      @{ name = $exeName; size = $exeFile.Length; sha256 = (Get-Sha256 $exe) }
      @{ name = $archiveName; size = $archiveFile.Length; sha256 = (Get-Sha256 $archivePath) }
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
