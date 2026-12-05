# Glyph Pool miner installer for Windows (PowerShell 5.1+ / PowerShell 7+).
#
#   irm https://miner.glyphq.org/install.ps1 | iex
#   .\install.ps1 -Channel beta -Variant cuda -Device gpu
#
# Checksums are always verified. There is deliberately no switch to skip
# verification.
#
# Test hook: GLYPH_POOL_DOWNLOAD_BASE may point at a mock server.

[CmdletBinding()]
param(
    [ValidateSet('stable', 'beta', 'nightly')]
    [string]$Channel = 'stable',

    [ValidateSet('cpu', 'cuda', 'auto')]
    [string]$Variant = 'auto',

    [string]$Version,

    [ValidateSet('auto', 'cpu', 'gpu', 'both')]
    [string]$Device,

    [string]$Prefix,

    [switch]$Update
)

$ErrorActionPreference = 'Stop'
Set-StrictMode -Version Latest

if ($PSVersionTable.PSVersion.Major -lt 6) {
    [Net.ServicePointManager]::SecurityProtocol = [Net.SecurityProtocolType]::Tls12
}

$Base = if ($env:GLYPH_POOL_DOWNLOAD_BASE) { $env:GLYPH_POOL_DOWNLOAD_BASE.TrimEnd('/') } else { 'https://miner.glyphq.org' }
$Headers = @{ 'User-Agent' = 'glyph-pool-miner-installer' }
$script:Explicit = @{
    Channel = $PSBoundParameters.ContainsKey('Channel')
    Variant = $PSBoundParameters.ContainsKey('Variant')
    Device  = $PSBoundParameters.ContainsKey('Device')
    Prefix  = $PSBoundParameters.ContainsKey('Prefix')
}

function Fail([string]$Message) {
    throw "glyph-pool-miner installer: $Message"
}

function Write-Note([string]$Message) {
    Write-Host $Message
}

function Get-Platform {
    if ($env:OS -eq 'Windows_NT' -or $PSVersionTable.PSEdition -eq 'Desktop') {
        $arch = $env:PROCESSOR_ARCHITECTURE
        if ($arch -notin @('AMD64', 'x86_64')) {
            Fail "unsupported architecture '$arch': releases exist for x86_64 only"
        }
        return 'windows-x86_64'
    }
    $uname = (& uname -sm) -join ' '
    if ($uname -notmatch 'Linux') {
        Fail "unsupported operating system '$uname': releases exist for Linux and Windows only"
    }
    if ($uname -notmatch 'x86_64|amd64') {
        Fail "unsupported architecture '$uname': releases exist for x86_64 only"
    }
    return 'linux-x86_64'
}

function Get-ExecutableExtension([string]$Platform) {
    if ($Platform.StartsWith('windows')) { return '.exe' }
    return ''
}

function Get-InstallRoot([string]$Platform) {
    if ($Prefix) { return $Prefix }
    if ($Platform.StartsWith('windows')) {
        return (Join-Path $env:LOCALAPPDATA 'glyph-pool\bin')
    }
    if ((& id -u) -eq '0') { return '/usr/local/bin' }
    if ($env:XDG_BIN_HOME) { return $env:XDG_BIN_HOME }
    return (Join-Path $HOME '.local/bin')
}

function Get-ConfigDirectory([string]$Platform) {
    if ($env:GLYPH_POOL_STATE_DIR) { return $env:GLYPH_POOL_STATE_DIR }
    if ($Platform.StartsWith('windows')) {
        return (Join-Path $env:APPDATA 'glyph-pool')
    }
    if ($env:XDG_CONFIG_HOME) { return (Join-Path $env:XDG_CONFIG_HOME 'glyph-pool') }
    return (Join-Path $HOME '.config/glyph-pool')
}

function Test-Nvidia {
    $smi = Get-Command nvidia-smi -ErrorAction SilentlyContinue
    if (-not $smi) { return $false }
    try {
        $null = & $smi.Source -L 2>$null
        return ($LASTEXITCODE -eq 0)
    } catch {
        return $false
    }
}

function Get-Manifest([string]$Url) {
    try {
        return Invoke-RestMethod -Uri $Url -Headers $Headers -TimeoutSec 60
    } catch {
        Fail "cannot fetch $Url : $($_.Exception.Message)"
    }
}

function Get-AssetProperty($Manifest, [string]$Key) {
    $assetsProperty = $Manifest.PSObject.Properties['assets']
    if (-not $assetsProperty -or -not $assetsProperty.Value) { return $null }
    $property = $assetsProperty.Value.PSObject.Properties[$Key]
    if (-not $property) { return $null }
    return $property.Value
}

function Get-Sha256([string]$Path) {
    return (Get-FileHash -Path $Path -Algorithm SHA256).Hash.ToLowerInvariant()
}

function Install-Binary([string]$Source, [string]$Destination) {
    $tmp = Join-Path (Split-Path -Parent $Destination) (".glyph-pool-miner.tmp.{0}" -f $PID)
    Copy-Item -LiteralPath $Source -Destination $tmp -Force
    if ($Destination.StartsWith('/')) {
        & chmod 0755 $tmp
    }
    if (Test-Path -LiteralPath $Destination) {
        try {
            [System.IO.File]::Replace($tmp, $Destination, $null)
        } catch {
            Move-Item -LiteralPath $tmp -Destination $Destination -Force
        }
    } else {
        Move-Item -LiteralPath $tmp -Destination $Destination
    }
}

function Write-InstallState([string]$Path, [hashtable]$State) {
    $directory = Split-Path -Parent $Path
    New-Item -ItemType Directory -Path $directory -Force | Out-Null
    $tmp = "$Path.tmp.$PID"
    ($State | ConvertTo-Json -Depth 3) | Set-Content -LiteralPath $tmp -Encoding UTF8
    Move-Item -LiteralPath $tmp -Destination $Path -Force
}

if ($Version -and $Version -notmatch '^v\d+\.\d+\.\d+') {
    Fail "-Version must be a release tag such as v1.2.3 (got '$Version')"
}

$platform = Get-Platform
$installRoot = Get-InstallRoot $platform
$configDir = Get-ConfigDirectory $platform
$installJson = Join-Path $configDir 'install.json'

if ($Update) {
    if (-not (Test-Path -LiteralPath $installJson)) {
        Fail "-Update needs $installJson; run the installer normally first"
    }
    $previous = Get-Content -LiteralPath $installJson -Raw | ConvertFrom-Json
    if (-not $script:Explicit.Channel) { $Channel = $previous.channel }
    if (-not $script:Explicit.Variant) { $Variant = $previous.variant }
    if (-not $script:Explicit.Device) { $Device = $previous.device }
    if (-not $script:Explicit.Prefix) { $Prefix = $previous.prefix; $installRoot = Get-InstallRoot $platform }
    if (-not $Channel) { Fail 'install.json has no channel; pass -Channel' }
    if (-not $Variant) { Fail 'install.json has no variant; pass -Variant' }
}

if (-not $Variant -or $Variant -eq 'auto') {
    if (Test-Nvidia) {
        $Variant = 'cuda'
    } else {
        $Variant = 'cpu'
    }
    Write-Note "variant: $Variant (auto-detected)"
}

if ($Version) {
    $tag = $Version
    $releaseVersion = $tag.TrimStart('v')
    $extension = Get-ExecutableExtension $platform
    $assetName = "glyph-pool-miner-$tag-$platform-$Variant$extension"
    $downloadUrl = "$Base/$tag/$platform/$Variant"
    $expectedSha = $null
    $expectedSize = $null
    try {
        $sums = (Invoke-WebRequest -Uri "$Base/$tag/SHA256SUMS" -Headers $Headers -TimeoutSec 60).Content
    } catch {
        Fail "cannot fetch $Base/$tag/SHA256SUMS : $($_.Exception.Message)"
    }
    foreach ($line in ($sums -split "`n")) {
        $trimmed = $line.Trim()
        if ($trimmed -match '^([0-9a-fA-F]{64})\s+\*?(.+)$') {
            if ($Matches[2].Trim() -eq $assetName) {
                $expectedSha = $Matches[1].ToLowerInvariant()
                break
            }
        }
    }
    if (-not $expectedSha) { Fail "$tag/SHA256SUMS has no entry for $assetName" }
} else {
    $manifest = Get-Manifest "$Base/channels/$Channel.json"
    $tag = $manifest.tag
    $releaseVersion = $manifest.version
    if (-not $tag) { Fail "channel $Channel has no published release yet" }
    $key = "$platform-$Variant"
    $asset = Get-AssetProperty $manifest $key
    if (-not $asset) {
        if ($Variant -eq 'cuda') {
            Fail "release $tag has no $key asset (CUDA builds may not have shipped yet); rerun with -Variant cpu"
        }
        Fail "release $tag has no $key asset"
    }
    $assetName = $asset.filename
    $downloadUrl = $asset.url
    $expectedSha = $asset.sha256
    $expectedSize = $asset.size
    if (-not $assetName -or -not $downloadUrl -or -not $expectedSha) {
        Fail "malformed manifest for $key"
    }
}

if ($Update) {
    if (-not $Version -and $previous.version -eq $releaseVersion -and
        $previous.variant -eq $Variant -and
        (Test-Path -LiteralPath (Join-Path $installRoot ("glyph-pool-miner{0}" -f (Get-ExecutableExtension $platform))))) {
        Write-Note "glyph-pool-miner $releaseVersion ($Variant) is already installed in $installRoot"
        return
    }
}

New-Item -ItemType Directory -Path $installRoot -Force | Out-Null
$downloadPath = Join-Path $installRoot ".glyph-pool-miner.download.$PID"
try {
    Write-Note "downloading $tag $platform-$Variant"
    Invoke-WebRequest -Uri $downloadUrl -OutFile $downloadPath -Headers $Headers -TimeoutSec 300
} catch {
    Fail "download failed: $downloadUrl : $($_.Exception.Message)"
}

try {
    $actualSha = Get-Sha256 $downloadPath
} catch {
    Remove-Item -LiteralPath $downloadPath -Force -ErrorAction SilentlyContinue
    Fail "cannot hash $downloadPath : $($_.Exception.Message)"
}
if ($actualSha -ne $expectedSha.ToLowerInvariant()) {
    Remove-Item -LiteralPath $downloadPath -Force -ErrorAction SilentlyContinue
    Fail "checksum mismatch for $assetName`: expected $expectedSha, got $actualSha"
}
if ($expectedSize -and [int64]$expectedSize -gt 0) {
    $actualSize = (Get-Item -LiteralPath $downloadPath).Length
    if ([int64]$actualSize -ne [int64]$expectedSize) {
        Remove-Item -LiteralPath $downloadPath -Force -ErrorAction SilentlyContinue
        Fail "size mismatch for $assetName`: expected $expectedSize, got $actualSize"
    }
}
Write-Note "checksum verified: $actualSha"

$destination = Join-Path $installRoot ("glyph-pool-miner{0}" -f (Get-ExecutableExtension $platform))
Install-Binary $downloadPath $destination
Remove-Item -LiteralPath $downloadPath -Force -ErrorAction SilentlyContinue
Write-Note "installed $destination"

Write-InstallState $installJson @{
    channel      = $Channel
    version      = $releaseVersion
    tag          = $tag
    variant      = $Variant
    device       = $Device
    platform     = $platform
    prefix       = $installRoot
    filename     = $assetName
    sha256       = $actualSha
    installed_at = (Get-Date).ToUniversalTime().ToString('yyyy-MM-ddTHH:mm:ssZ')
}

$pathSeparator = if ($platform.StartsWith('windows')) { ';' } else { ':' }
$inPath = ($env:Path -split [regex]::Escape($pathSeparator)) -contains $installRoot
if (-not $inPath) {
    if ($platform.StartsWith('windows')) {
        Write-Note "add to PATH for this user: [Environment]::SetEnvironmentVariable('Path', [Environment]::GetEnvironmentVariable('Path','User') + ';$installRoot', 'User')"
    } else {
        Write-Note "add to PATH: export PATH=`"$installRoot`:`$PATH`""
    }
}

Write-Note ''
Write-Note "glyph-pool-miner $releaseVersion ($platform-$Variant) installed to $destination"
Write-Note "channel: $Channel; update with: .\install.ps1 -Update"
if ($Device) {
    Write-Note "next: & '$destination' --gateway https://pool.glyphq.org/api --device $Device"
} else {
    Write-Note "next: & '$destination' --gateway https://pool.glyphq.org/api"
}
Write-Note 'To run at logon (no admin required for the current user):'
Write-Note ('  schtasks /Create /SC ONLOGON /TN "Glyph Pool Miner" /TR "\"' + $destination + '\" --gateway https://pool.glyphq.org/api" /F')
Write-Note 'For a Windows service, run the miner under NSSM or a Task Scheduler task with your token in the environment.'
