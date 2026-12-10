<#
.SYNOPSIS
  Install or update the Glyph Pool miner on Windows x64.

.DESCRIPTION
  Downloads a signed release from GitHub, verifies the SHA-256 checksums, and
  installs glyph-miner.exe plus libglyph_scorer.dll into a per-user directory.
  Re-running the same command upgrades in place.

.PARAMETER Version
  Pin a release version, for example 0.2.1. Defaults to the selected channel.

.PARAMETER Channel
  stable, beta, or nightly. Ignored when -Version is set.

.PARAMETER Prefix
  Install directory. Defaults to %LOCALAPPDATA%\GlyphPool.

.PARAMETER NoPath
  Do not add the install directory to the user PATH.
#>
[CmdletBinding()]
param(
  [string]$Version = "",
  [ValidateSet("stable", "beta", "nightly")]
  [string]$Channel = "stable",
  [string]$Prefix = (Join-Path $env:LOCALAPPDATA "GlyphPool"),
  [switch]$NoPath
)

$ErrorActionPreference = "Stop"
$repo = "glyph-pool/miner"
$base = "https://github.com/$repo/releases"

if ($Version) {
  $Version = $Version -replace "^v", ""
  if ($Version -notmatch '^\d+\.\d+\.\d+([-.+][0-9A-Za-z.+-]+)?$') {
    throw "invalid version: $Version"
  }
  $releaseBase = "$base/download/v$Version"
} elseif ($Channel -eq "stable") {
  $releaseBase = "$base/latest/download"
} else {
  $releaseBase = "$base/download/$Channel"
}

$binaryAsset = "glyph-miner-windows-x64.exe"
$libraryAsset = "libglyph_scorer-windows-x64.dll"
$sumsAsset = "SHA256SUMS"

$tmp = Join-Path ([System.IO.Path]::GetTempPath()) ("glyph-pool-" + [guid]::NewGuid().ToString("N"))
New-Item -ItemType Directory -Path $tmp | Out-Null
try {
  Write-Host "Downloading $binaryAsset..."
  Invoke-WebRequest -UseBasicParsing -Uri "$releaseBase/$binaryAsset" -OutFile (Join-Path $tmp $binaryAsset)
  Invoke-WebRequest -UseBasicParsing -Uri "$releaseBase/$libraryAsset" -OutFile (Join-Path $tmp $libraryAsset)
  Invoke-WebRequest -UseBasicParsing -Uri "$releaseBase/$sumsAsset" -OutFile (Join-Path $tmp $sumsAsset)

  $sums = @{}
  foreach ($line in Get-Content (Join-Path $tmp $sumsAsset)) {
    if ($line -match '^([0-9a-fA-F]{64})\s+\*?(.+)$') {
      $sums[$Matches[2]] = $Matches[1].ToLowerInvariant()
    }
  }

  foreach ($asset in @($binaryAsset, $libraryAsset)) {
    $expected = $sums[$asset]
    if (-not $expected) { throw "SHA256SUMS has no entry for $asset" }
    $actual = (Get-FileHash -Algorithm SHA256 (Join-Path $tmp $asset)).Hash.ToLowerInvariant()
    if ($actual -ne $expected) { throw "checksum mismatch for $asset" }
  }

  New-Item -ItemType Directory -Force -Path $Prefix | Out-Null
  $targetBinary = Join-Path $Prefix "glyph-miner.exe"
  $targetLibrary = Join-Path $Prefix "libglyph_scorer.dll"

  if (Test-Path $targetBinary) { Copy-Item $targetBinary "$targetBinary.rollback" -Force }
  if (Test-Path $targetLibrary) { Copy-Item $targetLibrary "$targetLibrary.rollback" -Force }

  Copy-Item (Join-Path $tmp $binaryAsset) $targetBinary -Force
  Copy-Item (Join-Path $tmp $libraryAsset) $targetLibrary -Force

  Write-Host "Installed glyph-miner to $targetBinary"

  if (-not $NoPath) {
    $userPath = [Environment]::GetEnvironmentVariable("Path", "User")
    $parts = @($userPath -split ';' | Where-Object { $_ -and $_ -ne $Prefix })
    [Environment]::SetEnvironmentVariable("Path", (($parts + $Prefix) -join ';'), "User")
    Write-Host "Added $Prefix to the user PATH (open a new terminal to use it)."
  }

  & $targetBinary --version
} finally {
  Remove-Item -Recurse -Force $tmp -ErrorAction SilentlyContinue
}
