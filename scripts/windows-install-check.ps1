# Cortana Windows x64 install / upgrade / uninstall check (cortana#216). No GUI interaction: it runs
# the Setup ZIP's installer unattended, checks the installed tree, launches the installed app in its
# smoke mode (the bridge must answer desktop_info), upgrades to a newer Setup ZIP, checks the version
# and that user data survived, and uninstalls. See docs/windows-install-check.md.
#
#   windows-install-check.ps1 -Step install   -SetupZip <Cortana-vX-windows-x64-Setup.zip> -ExpectVersion X
#   windows-install-check.ps1 -Step launch    -ExpectVersion X [-SeedData]
#   windows-install-check.ps1 -Step upgrade   -SetupZip <newer Setup.zip> -ExpectVersion Y
#   windows-install-check.ps1 -Step verify-data
#   windows-install-check.ps1 -Step uninstall
#   windows-install-check.ps1 -Step all -SetupZip <old> -ExpectVersion X -UpgradeZip <new> -UpgradeVersion Y
#
# Every step appends one JSON line to -Evidence (default .\windows-install-check.jsonl) and exits
# non-zero on failure. Run `launch` from an interactive desktop session: Windows gives a session-0
# (service or SSH) process no usable window station for the renderer.
[CmdletBinding()]
param(
  [Parameter(Mandatory = $true)]
  [ValidateSet('install', 'launch', 'upgrade', 'verify-data', 'uninstall', 'all')]
  [string]$Step,
  [string]$SetupZip,
  [string]$ExpectVersion,
  [string]$UpgradeZip,
  [string]$UpgradeVersion,
  [switch]$SeedData,
  [int]$TimeoutSeconds = 240,
  [string]$Evidence = (Join-Path (Get-Location).Path 'windows-install-check.jsonl'),
  [string]$Identifier = 'ai.cortana.desktop.electrobun',
  [string]$AppName = 'Cortana'
)
$ErrorActionPreference = 'Stop'
Set-StrictMode -Version 3.0

$installRoot = Join-Path $env:LOCALAPPDATA $Identifier
$marker = 'windows-install-check.marker'
$sidecars = @('cortana-desktop-bridge.exe', 'cortana.exe')
# CEF's runtime as Electrobun bundles it beside the launcher.
$cefFiles = @('libcef.dll', 'icudtl.dat', 'v8_context_snapshot.bin', 'chrome_elf.dll')

function Write-Evidence([string]$Name, [bool]$Pass, [hashtable]$Detail) {
  $os = Get-CimInstance Win32_OperatingSystem
  $line = [ordered]@{
    step = $Name
    pass = $Pass
    at = (Get-Date).ToUniversalTime().ToString('o')
    host = $env:COMPUTERNAME
    windows = "$($os.Caption) $($os.Version) build $($os.BuildNumber)"
    session = (Get-Process -Id $PID).SessionId
    detail = $Detail
  }
  $json = $line | ConvertTo-Json -Compress -Depth 6
  [IO.File]::AppendAllText($Evidence, $json + "`n", [Text.UTF8Encoding]::new($false))
  $mark = 'FAIL'
  if ($Pass) { $mark = 'PASS' }
  # Host output, so a step's result line never joins the caller's return value.
  Write-Host "[$mark] $Name $json"
}

function Stop-Cortana {
  $root = $installRoot.ToLowerInvariant()
  Get-CimInstance Win32_Process | Where-Object {
    $_.ExecutablePath -and $_.ExecutablePath.ToLowerInvariant().StartsWith($root)
  } | ForEach-Object { Stop-Process -Id $_.ProcessId -Force -ErrorAction SilentlyContinue }
  Start-Sleep -Seconds 2
}

function Find-One([string]$Root, [string]$Name) {
  if (-not (Test-Path -LiteralPath $Root)) { return $null }
  $found = @(Get-ChildItem -LiteralPath $Root -Recurse -File -Filter $Name -ErrorAction SilentlyContinue |
      Where-Object { $_.FullName -notmatch '\\(self-extraction|\.installer)\\' })
  if ($found.Count -eq 0) { return $null }
  return $found[0]
}

function Get-InstalledVersion {
  # Electrobun writes Resources\version.json into the installed app.
  $file = Find-One $installRoot 'version.json'
  if (-not $file) { return $null }
  return (Get-Content -LiteralPath $file.FullName -Raw | ConvertFrom-Json).version
}

function Get-DataDirectory {
  # The host keeps its loopback port file in its data directory (src/bun/index.ts).
  $file = Find-One $installRoot 'desktop-origin-port'
  if (-not $file) { return $null }
  return $file.DirectoryName
}

function Invoke-Setup([string]$Zip, [string]$Name) {
  if (-not $Zip -or -not (Test-Path -LiteralPath $Zip -PathType Leaf)) { throw "$Name needs -SetupZip" }
  $staging = Join-Path ([IO.Path]::GetTempPath()) ('cortana-setup-' + [Guid]::NewGuid().ToString('N'))
  New-Item -ItemType Directory -Path $staging | Out-Null
  try {
    $zipHash = (Get-FileHash -LiteralPath $Zip -Algorithm SHA256).Hash.ToLowerInvariant()
    $saved = $global:ProgressPreference
    try { $global:ProgressPreference = 'SilentlyContinue'; Expand-Archive -LiteralPath $Zip -DestinationPath $staging -Force }
    finally { $global:ProgressPreference = $saved }
    $setup = Get-ChildItem -LiteralPath $staging -Filter '*Setup*.exe' -File | Select-Object -First 1
    if (-not $setup) { throw 'The Setup ZIP has no installer EXE.' }
    $payload = @(Get-ChildItem -LiteralPath (Join-Path $staging '.installer') -Filter '*.tar.zst' -File -ErrorAction SilentlyContinue)
    $signature = (Get-AuthenticodeSignature -LiteralPath $setup.FullName).Status.ToString()
    Stop-Cortana
    $savedAutoclose = $env:ELECTROBUN_INSTALLER_UI_AUTOCLOSE
    try {
      # Closes the installer's "Installation complete" dialog, which otherwise waits for a click.
      $env:ELECTROBUN_INSTALLER_UI_AUTOCLOSE = '1'
      $started = Get-Date
      $process = Start-Process -FilePath $setup.FullName -WorkingDirectory $staging -PassThru
    } finally { $env:ELECTROBUN_INSTALLER_UI_AUTOCLOSE = $savedAutoclose }
    if (-not $process.WaitForExit($TimeoutSeconds * 1000)) {
      Stop-Process -Id $process.Id -Force -ErrorAction SilentlyContinue
      throw "The installer did not finish within $TimeoutSeconds s."
    }
    $seconds = [int]((Get-Date) - $started).TotalSeconds
    # The installer opens the app when it is done; this check launches it itself.
    Start-Sleep -Seconds 3
    Stop-Cortana
    return @{ zip = (Split-Path -Leaf $Zip); zipSha256 = $zipHash; installer = $setup.Name
      installerPayload = $payload.Count; authenticode = $signature; exitCode = $process.ExitCode; seconds = $seconds }
  } finally {
    Remove-Item -LiteralPath $staging -Recurse -Force -ErrorAction SilentlyContinue
  }
}

function Test-Tree([string]$Version) {
  $launcher = Find-One $installRoot 'launcher.exe'
  $found = @{}
  foreach ($name in $sidecars + $cefFiles) { $found[$name] = [bool](Find-One $installRoot $name) }
  $version = Get-InstalledVersion
  $shortcuts = @(
    (Join-Path $env:APPDATA "Microsoft\Windows\Start Menu\Programs\$AppName.lnk"),
    (Join-Path ([Environment]::GetFolderPath('Desktop')) "$AppName.lnk")
  ) | Where-Object { Test-Path -LiteralPath $_ } | ForEach-Object { $_.Replace($env:APPDATA, '%APPDATA%').Replace($env:USERPROFILE, '%USERPROFILE%') }
  $missing = @($found.Keys | Where-Object { -not $found[$_] })
  $ok = (Test-Path -LiteralPath $installRoot) -and $launcher -and $missing.Count -eq 0 -and
    ((-not $Version) -or $version -ceq $Version)
  $launcherPath = $null
  if ($launcher) { $launcherPath = $launcher.FullName.Replace($env:LOCALAPPDATA, '%LOCALAPPDATA%') }
  return @{ ok = [bool]$ok; installRoot = "%LOCALAPPDATA%\$Identifier"; launcher = $launcherPath
    version = $version; expectVersion = $Version; missing = $missing; files = $found; shortcuts = @($shortcuts) }
}

function Invoke-Launch([string]$Version) {
  $launcher = Find-One $installRoot 'launcher.exe'
  if (-not $launcher) { throw 'Cortana is not installed.' }
  $result = Join-Path ([IO.Path]::GetTempPath()) ('cortana-smoke-' + [Guid]::NewGuid().ToString('N') + '.txt')
  $env:CORTANA_DESKTOP_SMOKE = '1'
  $env:CORTANA_DESKTOP_SMOKE_RESULT_FILE = $result
  try {
    $started = Get-Date
    $process = Start-Process -FilePath $launcher.FullName -WorkingDirectory $launcher.DirectoryName -PassThru
  } finally {
    Remove-Item Env:CORTANA_DESKTOP_SMOKE, Env:CORTANA_DESKTOP_SMOKE_RESULT_FILE -ErrorAction SilentlyContinue
  }
  $deadline = $started.AddSeconds($TimeoutSeconds)
  $report = ''
  while ((Get-Date) -lt $deadline) {
    if (Test-Path -LiteralPath $result) {
      $report = Get-Content -LiteralPath $result -Raw
      if ($report -match 'CORTANA_DESKTOP_SMOKE_RESULT=') { break }
    }
    Start-Sleep -Milliseconds 500
  }
  $seconds = [int]((Get-Date) - $started).TotalSeconds
  Start-Sleep -Seconds 2
  Stop-Cortana
  Remove-Item -LiteralPath $result -Force -ErrorAction SilentlyContinue
  $lines = @($report -split "`r?`n" | Where-Object { $_ -match '^CORTANA_DESKTOP_SMOKE_(RESULT|RENDERER|STAGE)=' })
  $verdict = $null; $info = $null
  foreach ($line in $lines) {
    if ($line -match '^CORTANA_DESKTOP_SMOKE_RESULT=(\w+) ?(.*)$') {
      $verdict = $Matches[1]
      if ($Matches[2]) { try { $info = $Matches[2] | ConvertFrom-Json } catch { $info = $null } }
    }
  }
  $reported = $null
  if ($info -and ($info.PSObject.Properties.Name -contains 'desktop_version')) { $reported = $info.desktop_version }
  $ok = $verdict -ceq 'pass' -and ((-not $Version) -or $reported -ceq $Version)
  return @{ ok = [bool]$ok; verdict = $verdict; desktopVersion = $reported; seconds = $seconds; report = $lines }
}

function Invoke-Uninstall {
  Stop-Cortana
  $removed = @()
  $keys = @(Get-ChildItem 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Uninstall' -ErrorAction SilentlyContinue |
      Where-Object { (Get-ItemProperty -LiteralPath $_.PSPath -ErrorAction SilentlyContinue).DisplayName -like "$AppName*" })
  $registered = $keys.Count -gt 0
  foreach ($key in $keys) {
    $props = Get-ItemProperty -LiteralPath $key.PSPath
    $command = $props.QuietUninstallString
    if (-not $command) { $command = $props.UninstallString }
    if ($command) {
      $p = Start-Process -FilePath 'cmd.exe' -ArgumentList @('/d', '/c', $command) -PassThru -WindowStyle Hidden
      $null = $p.WaitForExit($TimeoutSeconds * 1000)
      $removed += "uninstaller:$($key.PSChildName)"
      # The uninstaller hands its own deletion to a detached cleanup; wait for it to finish.
      $deadline = (Get-Date).AddSeconds($TimeoutSeconds)
      while ((Get-Date) -lt $deadline -and ((Test-Path -LiteralPath $installRoot) -or (Test-Path -LiteralPath $key.PSPath))) {
        Start-Sleep -Seconds 1
      }
    }
  }
  $leftByUninstaller = @()
  if (Test-Path -LiteralPath $installRoot) { $leftByUninstaller += '%LOCALAPPDATA%\' + $Identifier }
  foreach ($key in $keys) { if (Test-Path -LiteralPath $key.PSPath) { $leftByUninstaller += "HKCU uninstall key $($key.PSChildName)" } }
  Stop-Cortana
  foreach ($path in @(
      $installRoot,
      (Join-Path $env:APPDATA "Microsoft\Windows\Start Menu\Programs\$AppName.lnk"),
      (Join-Path ([Environment]::GetFolderPath('Desktop')) "$AppName.lnk"))) {
    if (Test-Path -LiteralPath $path) {
      Remove-Item -LiteralPath $path -Recurse -Force
      $removed += $path.Replace($env:LOCALAPPDATA, '%LOCALAPPDATA%').Replace($env:APPDATA, '%APPDATA%')
    }
  }
  foreach ($key in $keys) {
    if (Test-Path -LiteralPath $key.PSPath) { Remove-Item -LiteralPath $key.PSPath -Recurse -Force; $removed += "HKCU uninstall key $($key.PSChildName)" }
  }
  $left = @(Get-CimInstance Win32_Process | Where-Object {
      $_.ExecutablePath -and $_.ExecutablePath.ToLowerInvariant().StartsWith($installRoot.ToLowerInvariant()) })
  $ok = -not (Test-Path -LiteralPath $installRoot) -and $left.Count -eq 0
  $keysLeft = @($keys | Where-Object { Test-Path -LiteralPath $_.PSPath }).Count
  $ok = $ok -and $keysLeft -eq 0
  return @{ ok = [bool]$ok; registeredUninstaller = $registered; leftByUninstaller = $leftByUninstaller
    removedByCheck = $removed; processesLeft = $left.Count }
}

function Run([string]$Name, [scriptblock]$Body) {
  try {
    # A step returns one hashtable; anything else its commands emit is ignored.
    $detail = @(& $Body | Where-Object { $_ -is [hashtable] }) | Select-Object -Last 1
    if (-not $detail) { throw 'The step returned no result.' }
    Write-Evidence $Name ([bool]$detail.ok) $detail
    return [bool]$detail.ok
  } catch {
    Write-Evidence $Name $false @{ ok = $false; error = $_.Exception.Message }
    return $false
  }
}

$pass = $true
switch ($Step) {
  'install' {
    if (Test-Path -LiteralPath $installRoot) { throw "Cortana is already installed at %LOCALAPPDATA%\$Identifier; uninstall first." }
    $pass = Run 'install' { $s = Invoke-Setup $SetupZip 'install'; $t = Test-Tree $ExpectVersion; $t.setup = $s
      $t.ok = $t.ok -and $s.exitCode -eq 0; $t }
  }
  'launch' {
    $pass = Run 'launch' {
      $l = Invoke-Launch $ExpectVersion
      if ($SeedData -and $l.ok) {
        $data = Get-DataDirectory
        if (-not $data) { $l.ok = $false; $l.seed = 'no data directory' }
        else {
          $token = [Guid]::NewGuid().ToString('N')
          [IO.File]::WriteAllText((Join-Path $data $marker), $token, [Text.UTF8Encoding]::new($false))
          $l.seed = @{ dataDirectory = $data.Replace($env:LOCALAPPDATA, '%LOCALAPPDATA%'); token = $token }
        }
      }
      $l
    }
  }
  'upgrade' {
    $pass = Run 'upgrade' { $before = Get-InstalledVersion; $s = Invoke-Setup $SetupZip 'upgrade'
      $t = Test-Tree $ExpectVersion; $t.setup = $s; $t.fromVersion = $before; $t.ok = $t.ok -and $s.exitCode -eq 0; $t }
  }
  'verify-data' {
    $pass = Run 'verify-data' {
      $data = Get-DataDirectory
      $file = $null
      if ($data) { $file = Join-Path $data $marker }
      $token = $null
      if ($file -and (Test-Path -LiteralPath $file)) { $token = [IO.File]::ReadAllText($file).Trim() }
      $seeded = $null
      if (Test-Path -LiteralPath $Evidence) {
        foreach ($line in Get-Content -LiteralPath $Evidence) {
          $entry = $line | ConvertFrom-Json
          if ($entry.step -ceq 'launch' -and $entry.detail.PSObject.Properties.Name -contains 'seed' -and
              $entry.detail.seed.PSObject.Properties.Name -contains 'token') { $seeded = [string]$entry.detail.seed.token }
        }
      }
      @{ ok = [bool]($token -and $seeded -and $token -ceq $seeded); seeded = $seeded; found = $token }
    }
  }
  'uninstall' { $pass = Run 'uninstall' { Invoke-Uninstall } }
  'all' {
    $self = $PSCommandPath
    foreach ($args2 in @(
        @('-Step', 'install', '-SetupZip', $SetupZip, '-ExpectVersion', $ExpectVersion),
        @('-Step', 'launch', '-ExpectVersion', $ExpectVersion, '-SeedData'),
        @('-Step', 'upgrade', '-SetupZip', $UpgradeZip, '-ExpectVersion', $UpgradeVersion),
        @('-Step', 'launch', '-ExpectVersion', $UpgradeVersion),
        @('-Step', 'verify-data'),
        @('-Step', 'uninstall'))) {
      & powershell.exe -NoProfile -ExecutionPolicy Bypass -File $self @args2 -Evidence $Evidence -TimeoutSeconds $TimeoutSeconds
      if ($LASTEXITCODE -ne 0) { $pass = $false }
    }
  }
}
if (-not $pass) { exit 1 }
