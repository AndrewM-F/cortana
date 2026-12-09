param(
  [string] $RepositoryRoot = (Split-Path -Parent (Split-Path -Parent $PSScriptRoot))
)

$ErrorActionPreference = 'Stop'
Set-StrictMode -Version Latest
$scriptPath = Join-Path $RepositoryRoot 'scripts/desktop/restore-windows-source.ps1'
$tokens = $null
$parseErrors = $null
$ast = [System.Management.Automation.Language.Parser]::ParseFile($scriptPath, [ref]$tokens, [ref]$parseErrors)
if ($parseErrors.Count -gt 0) { throw ($parseErrors.Message -join '; ') }

foreach ($name in @('Assert-PlainFile', 'Get-VerifiedSourceReceipt', 'Restore-SourceCheckout')) {
  $definition = $ast.Find({ param($node)
    $node -is [System.Management.Automation.Language.FunctionDefinitionAst] -and $node.Name -ceq $name
  }, $true)
  if (-not $definition) { throw "Missing restore helper function: $name" }
  . ([scriptblock]::Create($definition.Extent.Text))
}

function Assert-Rejected([scriptblock] $Action, [string] $Message) {
  try { & $Action } catch {
    if ($_.Exception.Message -notlike "*$Message*") { throw }
    return
  }
  throw "Expected restore helper to reject: $Message"
}

function New-SourceFixture([string] $Root, [string] $Sha) {
  $source = Join-Path $Root 'source'
  New-Item -ItemType Directory -Path $source | Out-Null
  $bundle = Join-Path $source 'source.bundle'
  $restore = Join-Path $source 'restore-windows-source.ps1'
  $bundleBytes = [Text.Encoding]::UTF8.GetBytes('synthetic complete Git bundle')
  $restoreBytes = [Text.Encoding]::UTF8.GetBytes('synthetic restore script')
  [IO.File]::WriteAllBytes($bundle, $bundleBytes)
  [IO.File]::WriteAllBytes($restore, $restoreBytes)
  $bundleHash = (Get-FileHash -LiteralPath $bundle -Algorithm SHA256).Hash.ToLowerInvariant()
  $restoreHash = (Get-FileHash -LiteralPath $restore -Algorithm SHA256).Hash.ToLowerInvariant()
  $receipt = [ordered]@{
    contract = 'cortana.ci-source.v1'
    source_sha = $Sha
    archive_sha256 = $bundleHash
    archive_bytes = $bundleBytes.Length
    restore_sha256 = $restoreHash
  }
  [IO.File]::WriteAllText((Join-Path $source 'receipt.json'), ($receipt | ConvertTo-Json -Depth 4))
  return @{ Source = $source; Bundle = $bundle; Restore = $restore }
}

$scratch = Join-Path ([IO.Path]::GetTempPath()) ('cortana-windows-source-tests-' + [guid]::NewGuid().ToString('N'))
New-Item -ItemType Directory -Path $scratch | Out-Null
try {
  $sha = 'a' * 40
  $fixture = New-SourceFixture -Root $scratch -Sha $sha
  $destination = Join-Path $scratch 'restored-source'
  $script:GitCalls = @()
  $script:ExpectedSourceSha = $sha
  $gitRunner = {
    param([string[]] $GitArgs)
    $script:GitCalls += ,$GitArgs
    if ($GitArgs[0] -ceq 'clone') {
      New-Item -ItemType Directory -Path $GitArgs[-1] | Out-Null
      return ''
    }
    if ($GitArgs[-2] -ceq 'rev-parse' -and $GitArgs[-1] -ceq 'HEAD') {
      return $script:ExpectedSourceSha
    }
    return ''
  }

  Restore-SourceCheckout -SourceDirectory $fixture.Source -Destination $destination -ExpectedSha $sha -RestoreScriptPath $fixture.Restore -GitRunner $gitRunner
  if ($script:GitCalls.Count -ne 3) { throw 'Restore should clone the bundle, detach at the expected commit, and verify HEAD.' }
  if ($script:GitCalls[0][0] -cne 'clone' -or $script:GitCalls[0][-2] -cne $fixture.Bundle) {
    throw 'Restore did not clone from the local bundle path.'
  }
  if ($script:GitCalls[1][-3] -cne 'checkout' -or $script:GitCalls[1][-2] -cne '--detach' -or $script:GitCalls[1][-1] -cne $sha) {
    throw 'Restore did not check out the expected SHA detached.'
  }
  $retainedReceipt = Join-Path $destination 'artifacts/windows-ci/source-receipt.json'
  if (-not (Test-Path -LiteralPath $retainedReceipt -PathType Leaf)) {
    throw 'Source evidence must be retained before Windows tool bootstrap.'
  }

  function git.exe {
    if ($args[0] -ceq 'clone') {
      New-Item -ItemType Directory -Path $args[-1] | Out-Null
      Write-Error 'synthetic normal Git clone progress on stderr'
    }
    $global:LASTEXITCODE = 0
    if ($args[-1] -ceq 'HEAD') { return $script:ExpectedSourceSha }
  }
  Restore-SourceCheckout -SourceDirectory $fixture.Source -Destination (Join-Path $scratch 'native-stderr') -ExpectedSha $sha -RestoreScriptPath $fixture.Restore
  Remove-Item Function:git.exe

  $wrongDestination = Join-Path $scratch 'wrong-sha'
  $script:ExpectedSourceSha = 'b' * 40
  $script:GitCalls = @()
  Assert-Rejected {
    Restore-SourceCheckout -SourceDirectory $fixture.Source -Destination $wrongDestination -ExpectedSha $sha -RestoreScriptPath $fixture.Restore -GitRunner $gitRunner
  } 'restored HEAD does not match'
  if ($script:GitCalls.Count -ne 3) { throw 'The wrong restored HEAD should be detected after local clone and checkout.' }

  $badBundleFixture = New-SourceFixture -Root (Join-Path $scratch 'bad-bundle') -Sha $sha
  [IO.File]::WriteAllBytes($badBundleFixture.Bundle, [Text.Encoding]::UTF8.GetBytes('synthetic complete Git bundlz'))
  $script:GitCalls = @()
  Assert-Rejected {
    Restore-SourceCheckout -SourceDirectory $badBundleFixture.Source -Destination (Join-Path $scratch 'bad-bundle-target') -ExpectedSha $sha -RestoreScriptPath $badBundleFixture.Restore -GitRunner $gitRunner
  } 'bundle SHA-256'
  if ($script:GitCalls.Count -ne 0) { throw 'Invalid transport files must be rejected before invoking Git.' }

  $badScriptFixture = New-SourceFixture -Root (Join-Path $scratch 'bad-script') -Sha $sha
  [IO.File]::AppendAllText($badScriptFixture.Restore, 'tamper')
  Assert-Rejected {
    Restore-SourceCheckout -SourceDirectory $badScriptFixture.Source -Destination (Join-Path $scratch 'bad-script-target') -ExpectedSha $sha -RestoreScriptPath $badScriptFixture.Restore -GitRunner $gitRunner
  } 'restore helper SHA-256'

  $nonempty = Join-Path $scratch 'nonempty-target'
  New-Item -ItemType Directory -Path $nonempty | Out-Null
  [IO.File]::WriteAllText((Join-Path $nonempty 'keep.txt'), 'preserve')
  Assert-Rejected {
    Restore-SourceCheckout -SourceDirectory $fixture.Source -Destination $nonempty -ExpectedSha $sha -RestoreScriptPath $fixture.Restore -GitRunner $gitRunner
  } 'destination must not contain files'
  if ([IO.File]::ReadAllText((Join-Path $nonempty 'keep.txt')) -cne 'preserve') {
    throw 'Restore changed a pre-existing destination file.'
  }

  Write-Output 'Windows source restore helper tests passed (synthetic bundle, receipt, and injected Git runner).'
} finally {
  Remove-Item -LiteralPath $scratch -Recurse -Force
}
