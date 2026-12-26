# Cortana Windows x64 install / upgrade / uninstall check (cortana#216). No GUI interaction: it runs
# an installer unattended, checks the installed tree, launches the installed app in its smoke mode
# (the bridge must answer desktop_info), upgrades with a newer installer, checks the version and that
# user data survived, and uninstalls. See packaging/windows/README.md.
#
# -Installer takes either published Windows installer: the standalone Cortana-<tag>-windows-x64-Setup.exe
# (run as is, with no arguments) or the Cortana-<tag>-windows-x64-Setup.zip (its Cortana-Setup.exe is
# run from the expanded ZIP). -SetupZip and -UpgradeZip are the older names of -Installer and
# -UpgradeInstaller.
#
#   windows-install-check.ps1 -Step install   -Installer <Setup.exe or Setup.zip> -ExpectVersion X
#   windows-install-check.ps1 -Step launch    -ExpectVersion X [-SeedData]
#   windows-install-check.ps1 -Step upgrade   -Installer <newer Setup.exe or Setup.zip> -ExpectVersion Y
#   windows-install-check.ps1 -Step verify-data
#   windows-install-check.ps1 -Step uninstall [-Via UninstallString] [-AllowDataKept]
#   windows-install-check.ps1 -Step all -Installer <old> -ExpectVersion X [-UpgradeInstaller <new> -UpgradeVersion Y]
#
# Without -UpgradeInstaller, `all` runs install, launch and uninstall only.
#
# uninstall runs the registered uninstall command exactly as Windows runs it: QuietUninstallString by
# default, or with -Via UninstallString the command Settings > Apps > Uninstall runs (with the
# installer UI's auto-close set). Cortana registers both as
# `uninstall.exe --uninstall --quiet --delete-data`, so the uninstall removes the app and the user's
# data: afterwards nothing may remain under %LOCALAPPDATA%\<identifier>, nor the uninstall key, the
# shortcuts or a Cortana process. To show the deletion stays inside the app's own install root, the
# step first plants markers beside it (%LOCALAPPDATA%\<identifier>-uninstall-check and, when no
# canary channel is installed, %LOCALAPPDATA%\<identifier>\canary); both must survive. -AllowDataKept
# checks an older build that registers Electrobun's keep-data uninstall instead: it records the data
# kept rather than failing on it. Either way the check then removes what is left.
#
# Every step appends one JSON line to -Evidence (default .\windows-install-check.jsonl) and exits
# non-zero on failure. Run `launch` from an interactive desktop session: Windows gives a session-0
# (service or SSH) process no usable window station for the renderer.
[CmdletBinding()]
param(
  [Parameter(Mandatory = $true)]
  [ValidateSet('install', 'launch', 'upgrade', 'verify-data', 'uninstall', 'all')]
  [string]$Step,
  [Alias('SetupZip')]
  [string]$Installer,
  [string]$ExpectVersion,
  [Alias('UpgradeZip')]
  [string]$UpgradeInstaller,
  [string]$UpgradeVersion,
  [switch]$SeedData,
  [switch]$HostedNativePreview,
  [ValidateSet('QuietUninstallString', 'UninstallString')]
  [string]$Via = 'QuietUninstallString',
  [switch]$AllowDataKept,
  [int]$TimeoutSeconds = 240,
  [string]$Evidence = (Join-Path (Get-Location).Path 'windows-install-check.jsonl'),
  [string]$Identifier = 'ai.cortana.desktop.electrobun',
  [string]$AppName = 'Cortana'
)
$ErrorActionPreference = 'Stop'
Set-StrictMode -Version 3.0

$installRoot = Join-Path $env:LOCALAPPDATA $Identifier
$channelRoot = Join-Path $installRoot 'stable'
$shortcutPaths = @(
  (Join-Path $env:APPDATA "Microsoft\Windows\Start Menu\Programs\$AppName.lnk"),
  (Join-Path ([Environment]::GetFolderPath('Desktop')) "$AppName.lnk"))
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

function Invoke-Setup([string]$Path, [string]$Name) {
  if (-not $Path -or -not (Test-Path -LiteralPath $Path -PathType Leaf)) { throw "$Name needs -Installer" }
  $kind = [IO.Path]::GetExtension($Path).ToLowerInvariant()
  if ($kind -cne '.exe' -and $kind -cne '.zip') { throw "$Name needs a Setup.exe or a Setup.zip" }
  $staging = Join-Path ([IO.Path]::GetTempPath()) ('cortana-setup-' + [Guid]::NewGuid().ToString('N'))
  New-Item -ItemType Directory -Path $staging | Out-Null
  try {
    $hash = (Get-FileHash -LiteralPath $Path -Algorithm SHA256).Hash.ToLowerInvariant()
    $payload = @()
    if ($kind -ceq '.zip') {
      $saved = $global:ProgressPreference
      try { $global:ProgressPreference = 'SilentlyContinue'; Expand-Archive -LiteralPath $Path -DestinationPath $staging -Force }
      finally { $global:ProgressPreference = $saved }
      $setup = Get-ChildItem -LiteralPath $staging -Filter '*Setup*.exe' -File | Select-Object -First 1
      if (-not $setup) { throw 'The Setup ZIP has no installer EXE.' }
      $payload = @(Get-ChildItem -LiteralPath (Join-Path $staging '.installer') -Filter '*.tar.zst' -File -ErrorAction SilentlyContinue)
    } else {
      # The standalone EXE carries its Setup and payload; run a private copy, with no arguments.
      $copy = Join-Path $staging (Split-Path -Leaf $Path)
      Copy-Item -LiteralPath $Path -Destination $copy
      $setup = Get-Item -LiteralPath $copy
    }
    $signature = (Get-AuthenticodeSignature -LiteralPath $setup.FullName).Status.ToString()
    if ($HostedNativePreview -and $signature -cnotin @('NotSigned', 'Valid')) {
      throw "The preview installer has an invalid Authenticode status: $signature"
    }
    Stop-Cortana
    $savedAutoclose = $env:ELECTROBUN_INSTALLER_UI_AUTOCLOSE
    try {
      # Closes the installer's "Installation complete" dialog, which otherwise waits for a click.
      # The standalone EXE starts its embedded Setup with this environment.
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
    $leftover = @()
    if ($kind -ceq '.exe') {
      # The standalone EXE unpacks into a private %TEMP%\af-* folder and must remove it.
      $leftover = @(Get-ChildItem -LiteralPath ([IO.Path]::GetTempPath()) -Directory -Filter 'af-*' -ErrorAction SilentlyContinue |
          Where-Object { $_.CreationTime -ge $started.AddSeconds(-1) } | ForEach-Object { $_.Name })
    }
    return @{ installerFile = (Split-Path -Leaf $Path); kind = $kind.TrimStart('.'); sha256 = $hash; installer = $setup.Name
      installerPayload = $payload.Count; authenticode = $signature; exitCode = $process.ExitCode; seconds = $seconds
      unpackedLeftover = $leftover }
  } finally {
    Remove-Item -LiteralPath $staging -Recurse -Force -ErrorAction SilentlyContinue
  }
}

function Test-Tree([string]$Version) {
  $launcher = Find-One $installRoot 'launcher.exe'
  $found = @{}
  $required = if ($HostedNativePreview) { $sidecars } else { $sidecars + $cefFiles }
  foreach ($name in $required) { $found[$name] = [bool](Find-One $installRoot $name) }
  $installedVersion = Get-InstalledVersion
  $shortcuts = @(
    (Join-Path $env:APPDATA "Microsoft\Windows\Start Menu\Programs\$AppName.lnk"),
    (Join-Path ([Environment]::GetFolderPath('Desktop')) "$AppName.lnk")
  ) | Where-Object { Test-Path -LiteralPath $_ } | ForEach-Object { $_.Replace($env:APPDATA, '%APPDATA%').Replace($env:USERPROFILE, '%USERPROFILE%') }
  $missing = @($found.Keys | Where-Object { -not $found[$_] })
  $ok = (Test-Path -LiteralPath $installRoot) -and $launcher -and $missing.Count -eq 0 -and
    ((-not $Version) -or $installedVersion -ceq $Version)
  $launcherPath = $null
  if ($launcher) { $launcherPath = $launcher.FullName.Replace($env:LOCALAPPDATA, '%LOCALAPPDATA%') }
  return @{ ok = [bool]$ok; installRoot = "%LOCALAPPDATA%\$Identifier"; launcher = $launcherPath
    version = $installedVersion; expectVersion = $Version; missing = $missing; files = $found; shortcuts = @($shortcuts) }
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
  $ok = $verdict -ceq 'pass' -and ((-not $Version) -or $reported -ceq $Version) -and
    ((-not $HostedNativePreview) -or $lines -ccontains 'CORTANA_DESKTOP_SMOKE_RENDERER=loaded')
  return @{ ok = [bool]$ok; verdict = $verdict; desktopVersion = $reported; seconds = $seconds; report = $lines }
}

function Get-AppOwnedLeft([object[]]$Keys) {
  # What the registered uninstaller owns: the app, its manager and manifest, the self-extraction
  # cache, the uninstall key and the shortcuts. Anything else under the channel root is user data.
  $left = @()
  foreach ($name in @('app', 'uninstall.exe', '.electrobun-uninstall.json', 'self-extraction')) {
    if (Test-Path -LiteralPath (Join-Path $channelRoot $name)) { $left += "%LOCALAPPDATA%\$Identifier\stable\$name" }
  }
  foreach ($key in $Keys) { if (Test-Path -LiteralPath $key.PSPath) { $left += "HKCU uninstall key $($key.PSChildName)" } }
  foreach ($path in $shortcutPaths) {
    if (Test-Path -LiteralPath $path) { $left += $path.Replace($env:APPDATA, '%APPDATA%').Replace($env:USERPROFILE, '%USERPROFILE%') }
  }
  return , $left
}

function Show-Path([string]$Path) {
  return $Path.Replace($env:LOCALAPPDATA, '%LOCALAPPDATA%').Replace($env:APPDATA, '%APPDATA%').Replace($env:USERPROFILE, '%USERPROFILE%')
}

function Invoke-Uninstall {
  Stop-Cortana
  $removed = @()
  $keys = @(Get-ChildItem 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Uninstall' -ErrorAction SilentlyContinue |
      Where-Object { (Get-ItemProperty -LiteralPath $_.PSPath -ErrorAction SilentlyContinue).DisplayName -like "$AppName*" })
  $registered = $keys.Count -gt 0
  # Markers outside the channel root the uninstall may delete: a sibling of the install root with the
  # same prefix, and a coexisting channel's directory inside it.
  $sentinels = @((Join-Path "$installRoot-uninstall-check" $marker))
  if (-not (Test-Path -LiteralPath (Join-Path $installRoot 'canary'))) { $sentinels += (Join-Path $installRoot "canary\$marker") }
  foreach ($path in $sentinels) {
    New-Item -ItemType Directory -Force -Path (Split-Path -Parent $path) | Out-Null
    [IO.File]::WriteAllText($path, 'outside the stable channel root', [Text.UTF8Encoding]::new($false))
  }
  $commands = @()
  $policy = @()
  foreach ($key in $keys) {
    $props = Get-ItemProperty -LiteralPath $key.PSPath
    foreach ($name in @('UninstallString', 'QuietUninstallString')) {
      $value = $null
      if ($props.PSObject.Properties.Name -contains $name) { $value = [string]$props.$name }
      $commands += "${name}: $(Show-Path $value)"
      # Cortana's uninstall removes the user's data: both commands must carry --delete-data.
      if (-not $AllowDataKept -and -not ($value -match '^"[^"]+\\uninstall\.exe" --uninstall --quiet --delete-data$')) {
        $policy += "$name does not delete user data"
      }
    }
    $command = $null
    if ($props.PSObject.Properties.Name -contains $Via) { $command = [string]$props.$Via }
    if ($command) {
      $savedAutoclose = $env:ELECTROBUN_INSTALLER_UI_AUTOCLOSE
      try {
        if ($Via -ceq 'UninstallString') { $env:ELECTROBUN_INSTALLER_UI_AUTOCLOSE = '1' }
        # Exactly the registered command line, as Windows starts it.
        $p = Start-Process -FilePath 'cmd.exe' -ArgumentList @('/d', '/c', $command) -PassThru -WindowStyle Hidden
      } finally { $env:ELECTROBUN_INSTALLER_UI_AUTOCLOSE = $savedAutoclose }
      $null = $p.WaitForExit($TimeoutSeconds * 1000)
      $removed += "uninstaller:$($key.PSChildName)"
      # The uninstaller hands its own deletion to a detached cleanup; wait for it to finish.
      $deadline = (Get-Date).AddSeconds($TimeoutSeconds)
      while ((Get-Date) -lt $deadline) {
        $pending = (Get-AppOwnedLeft $keys).Count -gt 0
        if (-not $AllowDataKept) { $pending = $pending -or (Test-Path -LiteralPath $channelRoot) }
        if (-not $pending) { break }
        Start-Sleep -Seconds 1
      }
    }
  }
  $leftByUninstaller = Get-AppOwnedLeft $keys
  $dataKept = @()
  if (Test-Path -LiteralPath $channelRoot) {
    $dataKept = @(Get-ChildItem -LiteralPath $channelRoot -Force | ForEach-Object { $_.Name })
  }
  # What is still under the install root (two levels deep), apart from the canary marker planted above.
  $underRoot = @()
  if (Test-Path -LiteralPath $installRoot) {
    $underRoot = @(Get-ChildItem -LiteralPath $installRoot -Recurse -Depth 1 -Force | Where-Object {
        $_.FullName -cne (Join-Path $installRoot 'canary') -and $sentinels -notcontains $_.FullName } |
        ForEach-Object { Show-Path $_.FullName })
  }
  if (-not $AllowDataKept) { $leftByUninstaller += $underRoot }
  $sentinelsLost = @($sentinels | Where-Object { -not (Test-Path -LiteralPath $_) } | ForEach-Object { Show-Path $_ })
  $otherShortcuts = @(Get-ChildItem -LiteralPath (Join-Path $env:APPDATA 'Microsoft\Windows\Start Menu\Programs') -Recurse -Filter '*.lnk' -ErrorAction SilentlyContinue |
      Where-Object { $_.Name -like "*$AppName*" } | ForEach-Object { Show-Path $_.FullName })
  $leftByUninstaller += $otherShortcuts
  Stop-Cortana
  # Leave the machine clean for the next run, whatever the uninstaller kept.
  foreach ($path in $sentinels) {
    Remove-Item -LiteralPath $path -Force -ErrorAction SilentlyContinue
    Remove-Item -LiteralPath (Split-Path -Parent $path) -ErrorAction SilentlyContinue
  }
  foreach ($path in @($installRoot) + $shortcutPaths) {
    if (Test-Path -LiteralPath $path) {
      Remove-Item -LiteralPath $path -Recurse -Force
      $removed += Show-Path $path
    }
  }
  foreach ($key in $keys) {
    if (Test-Path -LiteralPath $key.PSPath) { Remove-Item -LiteralPath $key.PSPath -Recurse -Force; $removed += "HKCU uninstall key $($key.PSChildName)" }
  }
  $left = @(Get-CimInstance Win32_Process | Where-Object {
      $_.ExecutablePath -and $_.ExecutablePath.ToLowerInvariant().StartsWith($installRoot.ToLowerInvariant()) })
  $ok = $registered -and $policy.Count -eq 0 -and $leftByUninstaller.Count -eq 0 -and $sentinelsLost.Count -eq 0 -and $left.Count -eq 0
  return @{ ok = [bool]$ok; registeredUninstaller = $registered; via = $Via; commands = $commands; policy = $policy
    allowDataKept = [bool]$AllowDataKept; leftByUninstaller = $leftByUninstaller; dataKept = $dataKept
    sentinelsLost = $sentinelsLost; removedByCheck = $removed; processesLeft = $left.Count }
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
    $pass = Run 'install' { $s = Invoke-Setup $Installer 'install'; $t = Test-Tree $ExpectVersion; $t.setup = $s
      $t.ok = $t.ok -and $s.exitCode -eq 0 -and $s.unpackedLeftover.Count -eq 0; $t }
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
    $pass = Run 'upgrade' { $before = Get-InstalledVersion; $s = Invoke-Setup $Installer 'upgrade'
      $t = Test-Tree $ExpectVersion; $t.setup = $s; $t.fromVersion = $before
      $t.ok = $t.ok -and $s.exitCode -eq 0 -and $s.unpackedLeftover.Count -eq 0; $t }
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
    $launch = @('-Step', 'launch', '-ExpectVersion', $ExpectVersion)
    if (-not $HostedNativePreview -or $UpgradeInstaller) { $launch += '-SeedData' }
    $steps = @(
      @('-Step', 'install', '-Installer', $Installer, '-ExpectVersion', $ExpectVersion),
      $launch)
    if ($UpgradeInstaller) {
      $steps += , @('-Step', 'upgrade', '-Installer', $UpgradeInstaller, '-ExpectVersion', $UpgradeVersion)
      $steps += , @('-Step', 'launch', '-ExpectVersion', $UpgradeVersion)
      $steps += , @('-Step', 'verify-data')
    }
    $uninstall = @('-Step', 'uninstall', '-Via', $Via)
    if ($AllowDataKept) { $uninstall += '-AllowDataKept' }
    $steps += , $uninstall
    foreach ($args2 in $steps) {
      if ($HostedNativePreview) { $args2 += '-HostedNativePreview' }
      & powershell.exe -NoProfile -ExecutionPolicy Bypass -File $self @args2 -Evidence $Evidence -TimeoutSeconds $TimeoutSeconds
      if ($LASTEXITCODE -ne 0) { $pass = $false }
    }
  }
}
if (-not $pass) { exit 1 }
