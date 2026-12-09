param(
  [string] $RepositoryRoot = (Split-Path -Parent (Split-Path -Parent $PSScriptRoot))
)

$ErrorActionPreference = 'Stop'
Set-StrictMode -Version Latest

$miseVersion = '2026.11.5'
$archiveName = "mise-v$miseVersion-windows-x64.zip"
$archiveUrl = "https://github.com/jdx/mise/releases/download/v$miseVersion/$archiveName"
$archiveSize = [long]85547819
$archiveSha256 = 'd8842ae3b8d6cf3dd69e3189a69dcacabea85c677fce670266aefce46954e3e5'
$tools = @(
  @{ Name = 'mise/bin/mise.exe'; Size = [long]251568760; Sha256 = 'f310926e432d6ae16eeb822d205c7880ea6bd88540162d84b48d6b886f95ea80' },
  @{ Name = 'mise/bin/mise-shim.exe'; Size = [long]298624; Sha256 = 'aff219cd9b17fc58886fb3dbd9d137084bff7d13861f772b642bdbf45393a385' }
)

if (-not $env:LOCALAPPDATA) {
  throw 'LOCALAPPDATA is required for the Cortana Windows CI tool cache.'
}

$repository = (Resolve-Path -LiteralPath $RepositoryRoot).Path
$miseToml = Join-Path $repository '.mise.toml'
if (-not (Test-Path -LiteralPath $miseToml -PathType Leaf)) {
  throw 'The repository .mise.toml was not found.'
}

$toolCache = Join-Path $env:LOCALAPPDATA 'Adea\Cortana\ci-toolcache'
$miseDirectory = Join-Path $toolCache "mise-v$miseVersion-windows-x64"
$miseExe = Join-Path $miseDirectory 'bin/mise.exe'
$dataDirectory = Join-Path $toolCache 'mise-data'
$cacheDirectory = Join-Path $toolCache 'mise-cache'
$configDirectory = Join-Path $toolCache 'mise-config'
$rustupDirectory = Join-Path $toolCache 'rustup'
$cargoDirectory = Join-Path $toolCache 'cargo'
$uvCacheDirectory = Join-Path $toolCache 'uv-cache'

foreach ($directory in @(
  $toolCache,
  $dataDirectory,
  $cacheDirectory,
  $configDirectory,
  $rustupDirectory,
  $cargoDirectory,
  $uvCacheDirectory
)) {
  New-Item -ItemType Directory -Path $directory -Force | Out-Null
}

$env:MISE_DATA_DIR = $dataDirectory
$env:MISE_CACHE_DIR = $cacheDirectory
$env:MISE_CONFIG_DIR = $configDirectory
$env:RUSTUP_HOME = $rustupDirectory
$env:CARGO_HOME = $cargoDirectory
$env:UV_CACHE_DIR = $uvCacheDirectory

$scratch = Join-Path $toolCache ('.mise-bootstrap-' + [guid]::NewGuid().ToString('N'))
New-Item -ItemType Directory -Path $scratch | Out-Null

function Assert-PlainFile($Path, [long] $ExpectedSize, [string] $ExpectedSha256) {
  $item = Get-Item -LiteralPath $Path -ErrorAction Stop
  if ($item.PSIsContainer -or ($item.Attributes -band [IO.FileAttributes]::ReparsePoint)) {
    throw 'A cached mise executable is not a regular file.'
  }
  if ($item.Length -ne $ExpectedSize) {
    throw 'A cached mise executable has an unexpected size.'
  }
  $actualHash = (Get-FileHash -LiteralPath $Path -Algorithm SHA256).Hash.ToLowerInvariant()
  if ($actualHash -cne $ExpectedSha256) {
    throw 'A cached mise executable failed its SHA-256 check.'
  }
}

function Copy-VerifiedArchiveEntry($Entry, [string] $Destination, [long] $ExpectedSize, [string] $ExpectedSha256) {
  if ($Entry.Length -ne $ExpectedSize) {
    throw 'A mise archive executable has an unexpected size.'
  }
  $source = $Entry.Open()
  $target = [IO.File]::Open($Destination, [IO.FileMode]::CreateNew, [IO.FileAccess]::Write, [IO.FileShare]::None)
  try {
    $source.CopyTo($target)
  } finally {
    $target.Dispose()
    $source.Dispose()
  }
  Assert-PlainFile -Path $Destination -ExpectedSize $ExpectedSize -ExpectedSha256 $ExpectedSha256
}

function Download-VerifiedArchive([string] $Destination) {
  Add-Type -AssemblyName System.Net.Http
  $handler = [System.Net.Http.HttpClientHandler]::new()
  $client = [System.Net.Http.HttpClient]::new($handler)
  $client.Timeout = [TimeSpan]::FromMinutes(10)
  $response = $null
  $source = $null
  $target = $null
  try {
    $response = $client.GetAsync(
      [Uri] $archiveUrl,
      [System.Net.Http.HttpCompletionOption]::ResponseHeadersRead
    ).GetAwaiter().GetResult()
    if ($response.StatusCode -ne [System.Net.HttpStatusCode]::OK) {
      throw 'The pinned mise release download did not return HTTP 200.'
    }
    if ($response.Content.Headers.ContentLength -and $response.Content.Headers.ContentLength -ne $archiveSize) {
      throw 'The pinned mise release download has an unexpected Content-Length.'
    }

    $source = $response.Content.ReadAsStreamAsync().GetAwaiter().GetResult()
    $target = [IO.File]::Open($Destination, [IO.FileMode]::CreateNew, [IO.FileAccess]::Write, [IO.FileShare]::None)
    $buffer = [byte[]]::new(65536)
    $total = [long]0
    while (($read = $source.Read($buffer, 0, $buffer.Length)) -gt 0) {
      $total += $read
      if ($total -gt $archiveSize) {
        throw 'The pinned mise release download exceeded its byte limit.'
      }
      $target.Write($buffer, 0, $read)
    }
    if ($total -ne $archiveSize) {
      throw 'The pinned mise release download has an unexpected byte count.'
    }
  } finally {
    if ($target) { $target.Dispose() }
    if ($source) { $source.Dispose() }
    if ($response) { $response.Dispose() }
    $client.Dispose()
    $handler.Dispose()
  }

  $actualHash = (Get-FileHash -LiteralPath $Destination -Algorithm SHA256).Hash.ToLowerInvariant()
  if ($actualHash -cne $archiveSha256) {
    throw 'The pinned mise release archive failed its SHA-256 check.'
  }
}

try {
  if (Test-Path -LiteralPath $miseDirectory) {
    $directory = Get-Item -LiteralPath $miseDirectory
    if (-not $directory.PSIsContainer -or ($directory.Attributes -band [IO.FileAttributes]::ReparsePoint)) {
      throw 'The cached mise directory is not a regular directory.'
    }
    foreach ($tool in $tools) {
      $path = Join-Path $miseDirectory ($tool.Name -replace '^mise/', '')
      Assert-PlainFile -Path $path -ExpectedSize $tool.Size -ExpectedSha256 $tool.Sha256
    }
  } else {
    $archivePath = Join-Path $scratch $archiveName
    Download-VerifiedArchive -Destination $archivePath

    Add-Type -AssemblyName System.IO.Compression
    Add-Type -AssemblyName System.IO.Compression.FileSystem
    $archive = [IO.Compression.ZipFile]::OpenRead($archivePath)
    $stagingDirectory = Join-Path $scratch 'mise'
    New-Item -ItemType Directory -Path (Join-Path $stagingDirectory 'bin') -Force | Out-Null
    try {
      foreach ($tool in $tools) {
        $matches = @($archive.Entries | Where-Object { $_.FullName -ceq $tool.Name })
        if ($matches.Count -ne 1) {
          throw 'The pinned mise archive does not contain exactly one expected executable.'
        }
        $relative = $tool.Name -replace '^mise/', ''
        $destination = Join-Path $stagingDirectory $relative
        Copy-VerifiedArchiveEntry -Entry $matches[0] -Destination $destination -ExpectedSize $tool.Size -ExpectedSha256 $tool.Sha256
      }
    } finally {
      $archive.Dispose()
    }
    Move-Item -LiteralPath $stagingDirectory -Destination $miseDirectory
  }

  $versionOutput = (& $miseExe --version 2>$null) -join "`n"
  if ($LASTEXITCODE -ne 0 -or $versionOutput -notmatch '(^|\s)2026\.11\.5(?:\s|$)') {
    throw 'The verified mise executable reports an unexpected version.'
  }

  Push-Location $repository
  try {
    & $miseExe trust --yes $miseToml
    if ($LASTEXITCODE -ne 0) { throw 'mise could not trust the repository tool pins.' }
    & $miseExe install --yes
    if ($LASTEXITCODE -ne 0) { throw 'mise could not install the pinned Windows toolchain.' }

    $activation = & $miseExe activate pwsh
    if ($LASTEXITCODE -ne 0) { throw 'mise could not prepare process-scoped PowerShell activation.' }
    Invoke-Expression ($activation -join [Environment]::NewLine)
  } finally {
    Pop-Location
  }

  $versions = @(
    @{ Command = 'node'; Expected = '^v26\.13\.1$' },
    @{ Command = 'bun'; Expected = '^1\.4\.5$' },
    @{ Command = 'rustc'; Expected = '^rustc 1\.100\.0(?:\s|$)' },
    @{ Command = 'uv'; Expected = '^uv 0\.13\.7(?:\s|$)' }
  )
  foreach ($tool in $versions) {
    if (-not (Get-Command $tool.Command -ErrorAction SilentlyContinue)) {
      throw "The pinned $($tool.Command) executable is missing from the current process PATH."
    }
    $output = (& $tool.Command --version 2>$null) -join "`n"
    if ($LASTEXITCODE -ne 0 -or $output -notmatch $tool.Expected) {
      throw "The current process PATH selected an unexpected $($tool.Command) version."
    }
  }

  $gitExe = (Get-Command git.exe -CommandType Application -ErrorAction Stop).Source
  $gitBashDirectory = Join-Path (Split-Path -Parent (Split-Path -Parent $gitExe)) 'bin'
  if (Test-Path -LiteralPath (Join-Path $gitBashDirectory 'bash.exe') -PathType Leaf) {
    $env:PATH = "$gitBashDirectory;$env:PATH"
  }

  Write-Output "Windows CI tools ready (mise $miseVersion; Node 26.13.1; Bun 1.4.5; Rust 1.100.0; uv 0.13.7)."
} finally {
  Remove-Item -LiteralPath $scratch -Recurse -Force -ErrorAction SilentlyContinue
}
