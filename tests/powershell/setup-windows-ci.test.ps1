param(
  [string] $RepositoryRoot = (Split-Path -Parent (Split-Path -Parent $PSScriptRoot))
)

$ErrorActionPreference = 'Stop'
Set-StrictMode -Version Latest
$scriptPath = Join-Path $RepositoryRoot 'scripts/ci/setup-windows-ci.ps1'
$tokens = $null
$parseErrors = $null
$ast = [System.Management.Automation.Language.Parser]::ParseFile($scriptPath, [ref]$tokens, [ref]$parseErrors)
if ($parseErrors.Count -gt 0) { throw ($parseErrors.Message -join '; ') }

foreach ($name in @('Assert-PlainFile', 'Copy-VerifiedArchiveEntry')) {
  $definition = $ast.Find({ param($node)
    $node -is [System.Management.Automation.Language.FunctionDefinitionAst] -and $node.Name -ceq $name
  }, $true)
  if (-not $definition) { throw "Missing bootstrap helper: $name" }
  . ([scriptblock]::Create($definition.Extent.Text))
}

function Assert-Rejected([scriptblock] $Action, [string] $Message) {
  try { & $Action } catch {
    if ($_.Exception.Message -notlike "*$Message*") { throw }
    return
  }
  throw "Expected bootstrap helper to reject: $Message"
}

$scratch = Join-Path ([IO.Path]::GetTempPath()) ('cortana-bootstrap-tests-' + [guid]::NewGuid().ToString('N'))
New-Item -ItemType Directory -Path $scratch | Out-Null
try {
  $bytes = [Text.Encoding]::UTF8.GetBytes('synthetic executable bytes')
  $sha = [Security.Cryptography.SHA256]::Create()
  try { $hash = ([BitConverter]::ToString($sha.ComputeHash($bytes))).Replace('-', '').ToLowerInvariant() }
  finally { $sha.Dispose() }
  $file = Join-Path $scratch 'fixture.exe'
  [IO.File]::WriteAllBytes($file, $bytes)
  Assert-PlainFile -Path $file -ExpectedSize $bytes.Length -ExpectedSha256 $hash
  Assert-Rejected { Assert-PlainFile -Path $scratch -ExpectedSize 0 -ExpectedSha256 $hash } 'regular file'
  Assert-Rejected { Assert-PlainFile -Path $file -ExpectedSize ($bytes.Length + 1) -ExpectedSha256 $hash } 'size'
  Assert-Rejected { Assert-PlainFile -Path $file -ExpectedSize $bytes.Length -ExpectedSha256 ('0' * 64) } 'SHA-256'

  Add-Type -AssemblyName System.IO.Compression
  $memory = [IO.MemoryStream]::new()
  $zip = [IO.Compression.ZipArchive]::new($memory, [IO.Compression.ZipArchiveMode]::Create, $true)
  try {
    $stream = $zip.CreateEntry('mise/bin/mise.exe').Open()
    try { $stream.Write($bytes, 0, $bytes.Length) } finally { $stream.Dispose() }
  } finally { $zip.Dispose() }
  $memory.Position = 0
  $zip = [IO.Compression.ZipArchive]::new($memory, [IO.Compression.ZipArchiveMode]::Read)
  try {
    $entry = $zip.GetEntry('mise/bin/mise.exe')
    $copied = Join-Path $scratch 'copied.exe'
    Copy-VerifiedArchiveEntry -Entry $entry -Destination $copied -ExpectedSize $bytes.Length -ExpectedSha256 $hash
    Assert-PlainFile -Path $copied -ExpectedSize $bytes.Length -ExpectedSha256 $hash
    $bad = Join-Path $scratch 'bad.exe'
    Assert-Rejected { Copy-VerifiedArchiveEntry -Entry $entry -Destination $bad -ExpectedSize ($bytes.Length + 1) -ExpectedSha256 $hash } 'size'
    if (Test-Path -LiteralPath $bad) { throw 'An invalid archive entry was written.' }
  } finally { $zip.Dispose(); $memory.Dispose() }

  $miseDirectory = Join-Path $scratch 'mise-cache'
  New-Item -ItemType Directory -Path (Join-Path $miseDirectory 'bin') -Force | Out-Null
  [IO.File]::WriteAllBytes((Join-Path $miseDirectory 'bin/mise.exe'), $bytes)
  $assignment = $ast.Find({ param($node)
    $node -is [System.Management.Automation.Language.AssignmentStatementAst] -and
    $node.Left -is [System.Management.Automation.Language.VariableExpressionAst] -and
    $node.Left.VariablePath.UserPath -ceq 'miseExe'
  }, $true)
  if (-not $assignment) { throw 'Missing mise executable path assignment.' }
  . ([scriptblock]::Create($assignment.Extent.Text))
  if (-not (Test-Path -LiteralPath $miseExe -PathType Leaf)) {
    throw 'The bootstrap mise executable path does not match its extracted layout.'
  }
  Write-Output 'Windows bootstrap helper tests passed (portable helpers and syntax only).'
} finally {
  Remove-Item -LiteralPath $scratch -Recurse -Force
}
