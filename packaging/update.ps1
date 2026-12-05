# Update an existing Glyph Pool miner installation on Windows.
#
#   irm https://miner.glyphq.org/update.ps1 | iex
#   .\update.ps1 -Channel beta
#
# Fetches the current installer and runs it with -Update, which reads
# %APPDATA%\glyph-pool\install.json and only replaces the binary after the
# release checksum matches.

[CmdletBinding()]
param(
    [ValidateSet('stable', 'beta', 'nightly')]
    [string]$Channel,

    [ValidateSet('cpu', 'cuda', 'auto')]
    [string]$Variant,

    [string]$Version,

    [ValidateSet('auto', 'cpu', 'gpu', 'both')]
    [string]$Device,

    [string]$Prefix
)

$ErrorActionPreference = 'Stop'
Set-StrictMode -Version Latest

if ($PSVersionTable.PSVersion.Major -lt 6) {
    [Net.ServicePointManager]::SecurityProtocol = [Net.SecurityProtocolType]::Tls12
}

$Base = if ($env:GLYPH_POOL_DOWNLOAD_BASE) { $env:GLYPH_POOL_DOWNLOAD_BASE.TrimEnd('/') } else { 'https://miner.glyphq.org' }
$tmp = Join-Path ([System.IO.Path]::GetTempPath()) ("glyph-pool-install-{0}.ps1" -f $PID)

Invoke-WebRequest -Uri "$Base/install.ps1" -OutFile $tmp -TimeoutSec 60

try {
    $forward = @{ Update = $true }
    foreach ($name in @('Channel', 'Variant', 'Version', 'Device', 'Prefix')) {
        if ($PSBoundParameters.ContainsKey($name)) {
            $forward[$name] = $PSBoundParameters[$name]
        }
    }
    & $tmp @forward
} finally {
    Remove-Item -LiteralPath $tmp -Force -ErrorAction SilentlyContinue
}
