param(
  [Parameter(Mandatory = $true)][string] $SourceDirectory,
  [Parameter(Mandatory = $true)][string] $Destination,
  [Parameter(Mandatory = $true)][string] $ExpectedSha,
  [string] $RestoreScriptPath = $PSCommandPath
)

$ErrorActionPreference = 'Stop'
Set-StrictMode -Version Latest

function Assert-PlainFile {
  param([Parameter(Mandatory = $true)][string] $Path, [Parameter(Mandatory = $true)][long] $MaximumBytes)
  $item = Get-Item -LiteralPath $Path -ErrorAction Stop
  if ($item.PSIsContainer -or ($item.Attributes -band [IO.FileAttributes]::ReparsePoint)) {
    throw 'A Windows source transport entry is not a plain file.'
  }
  if ($item.Length -lt 1 -or $item.Length -gt $MaximumBytes) {
    throw 'A Windows source transport file exceeds its byte bound.'
  }
  return $item
}

function Get-VerifiedSourceReceipt {
  param(
    [Parameter(Mandatory = $true)][string] $SourceDirectory,
    [Parameter(Mandatory = $true)][string] $ExpectedSha,
    [Parameter(Mandatory = $true)][string] $RestoreScriptPath
  )

  if ($ExpectedSha -cnotmatch '^[0-9a-f]{40}$') {
    throw 'Expected source revision must be a lowercase 40-character SHA-1.'
  }
  $source = Get-Item -LiteralPath $SourceDirectory -ErrorAction Stop
  if (-not $source.PSIsContainer -or ($source.Attributes -band [IO.FileAttributes]::ReparsePoint)) {
    throw 'Windows source transport directory must be a plain directory.'
  }

  $receiptPath = Join-Path $source.FullName 'receipt.json'
  $bundlePath = Join-Path $source.FullName 'source.bundle'
  $receiptFile = Assert-PlainFile -Path $receiptPath -MaximumBytes 4096
  $bundleFile = Assert-PlainFile -Path $bundlePath -MaximumBytes 536870912
  $restoreFile = Assert-PlainFile -Path $RestoreScriptPath -MaximumBytes 131072

  try {
    $receipt = Get-Content -LiteralPath $receiptPath -Raw -ErrorAction Stop | ConvertFrom-Json -ErrorAction Stop
  } catch {
    throw 'Windows source receipt is invalid JSON.'
  }
  $required = @('contract', 'source_sha', 'archive_sha256', 'archive_bytes', 'restore_sha256')
  foreach ($field in $required) {
    if ($receipt.PSObject.Properties.Name -cnotcontains $field) {
      throw 'Windows source receipt is missing a required field.'
    }
  }
  if ($receipt.contract -cne 'cortana.ci-source.v1') {
    throw 'Windows source receipt contract is unsupported.'
  }
  if ($receipt.source_sha -cne $ExpectedSha) {
    throw 'Windows source receipt revision does not match the requested revision.'
  }
  if ($receipt.archive_sha256 -cnotmatch '^[0-9a-f]{64}$' -or $receipt.restore_sha256 -cnotmatch '^[0-9a-f]{64}$') {
    throw 'Windows source receipt hashes are malformed.'
  }
  try {
    $declaredBytes = [long] $receipt.archive_bytes
  } catch {
    throw 'Windows source receipt bundle size is invalid.'
  }
  if ($declaredBytes -lt 1 -or $declaredBytes -gt 536870912 -or $declaredBytes -ne $bundleFile.Length) {
    throw 'Windows source receipt bundle size does not match the bounded bundle.'
  }

  $bundleHash = (Get-FileHash -LiteralPath $bundlePath -Algorithm SHA256).Hash.ToLowerInvariant()
  if ($bundleHash -cne $receipt.archive_sha256) {
    throw 'Windows source bundle SHA-256 does not match its receipt.'
  }
  $restoreHash = (Get-FileHash -LiteralPath $RestoreScriptPath -Algorithm SHA256).Hash.ToLowerInvariant()
  if ($restoreHash -cne $receipt.restore_sha256) {
    throw 'Windows source restore helper SHA-256 does not match its receipt.'
  }

  return [pscustomobject]@{
    BundlePath = $bundlePath
    SourceSha = $receipt.source_sha
    BundleBytes = $declaredBytes
    BundleSha256 = $bundleHash
    RestoreSha256 = $restoreHash
    ReceiptBytes = $receiptFile.Length
    RestoreBytes = $restoreFile.Length
  }
}

function Restore-SourceCheckout {
  param(
    [Parameter(Mandatory = $true)][string] $SourceDirectory,
    [Parameter(Mandatory = $true)][string] $Destination,
    [Parameter(Mandatory = $true)][string] $ExpectedSha,
    [Parameter(Mandatory = $true)][string] $RestoreScriptPath,
    [scriptblock] $GitRunner
  )

  $receipt = Get-VerifiedSourceReceipt -SourceDirectory $SourceDirectory -ExpectedSha $ExpectedSha -RestoreScriptPath $RestoreScriptPath
  $destinationPath = [IO.Path]::GetFullPath($Destination)
  if (Test-Path -LiteralPath $destinationPath) {
    $destinationItem = Get-Item -LiteralPath $destinationPath -ErrorAction Stop
    if (-not $destinationItem.PSIsContainer -or ($destinationItem.Attributes -band [IO.FileAttributes]::ReparsePoint)) {
      throw 'Windows source destination must be absent or an empty plain directory.'
    }
    if (Get-ChildItem -LiteralPath $destinationPath -Force | Select-Object -First 1) {
      throw 'Windows source destination must not contain files.'
    }
  }

  if ($null -eq $GitRunner) {
    $GitRunner = {
      param([string[]] $GitArgs)
      $previousPreference = $ErrorActionPreference
      try {
        $ErrorActionPreference = 'Continue'
        $output = & git.exe @GitArgs 2>&1
        $exitCode = $LASTEXITCODE
      } finally {
        $ErrorActionPreference = $previousPreference
      }
      if ($exitCode -ne 0) {
        throw "Local Git source restore command failed: $($GitArgs[0])."
      }
      return ($output -join "`n").Trim()
    }
  }

  $cloneArgs = @('clone', '--template=', '--no-checkout', $receipt.BundlePath, $destinationPath)
  $null = & $GitRunner -GitArgs $cloneArgs
  $checkoutArgs = @('-C', $destinationPath, 'checkout', '--detach', $ExpectedSha)
  $null = & $GitRunner -GitArgs $checkoutArgs
  $headArgs = @('-C', $destinationPath, 'rev-parse', 'HEAD')
  $restoredHead = (& $GitRunner -GitArgs $headArgs).Trim()
  if ($restoredHead -cne $ExpectedSha) {
    throw 'Restored HEAD does not match the requested source revision.'
  }
  $evidenceDirectory = Join-Path $destinationPath 'artifacts/windows-ci'
  New-Item -ItemType Directory -Path $evidenceDirectory -Force | Out-Null
  Copy-Item -LiteralPath (Join-Path $SourceDirectory 'receipt.json') -Destination (Join-Path $evidenceDirectory 'source-receipt.json')

  Write-Output "Restored Cortana source revision $ExpectedSha."
}

Restore-SourceCheckout -SourceDirectory $SourceDirectory -Destination $Destination -ExpectedSha $ExpectedSha -RestoreScriptPath $RestoreScriptPath
