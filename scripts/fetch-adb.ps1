<#
.SYNOPSIS
    Locates adb.exe, AdbWinApi.dll, and AdbWinUsbApi.dll from local Android SDK
    platform-tools or downloads a pinned official Google Windows platform-tools zip
    with SHA-256 verification, then stages those 3 files into dist/unpacked/.
#>
[CmdletBinding()]
param(
    [switch]$ForceDownload
)

$ErrorActionPreference = "Stop"

$RepoRoot = Split-Path -Parent $PSScriptRoot
$RequiredFiles = @("adb.exe", "AdbWinApi.dll", "AdbWinUsbApi.dll")
$PlatformToolsVersion = "r36.0.1"
$PlatformToolsZipName = "platform-tools_$PlatformToolsVersion-win.zip"
$PlatformToolsUrl = "https://dl.google.com/android/repository/$PlatformToolsZipName"
$PlatformToolsSha256 = "CC9A43FEDA8D5758D94041BFD4623E5D1681BE414DF08988880731BAFC46ABEB"

function Assert-FileSha256 {
    param(
        [Parameter(Mandatory = $true)][string]$Path,
        [Parameter(Mandatory = $true)][string]$ExpectedSha256,
        [Parameter(Mandatory = $true)][string]$Label
    )
    $actual = (Get-FileHash -Path $Path -Algorithm SHA256).Hash.ToUpperInvariant()
    $expected = $ExpectedSha256.ToUpperInvariant()
    if ($actual -ne $expected) {
        Remove-Item -Path $Path -Force -ErrorAction SilentlyContinue
        throw "SHA-256 mismatch for $Label! Expected $expected, got $actual."
    }
}

function Test-PlatformToolsDir {
    param([string]$Dir)
    if (-not $Dir -or -not (Test-Path $Dir -PathType Container)) {
        return $false
    }
    foreach ($file in $RequiredFiles) {
        if (-not (Test-Path (Join-Path $Dir $file) -PathType Leaf)) {
            return $false
        }
    }
    return $true
}

Push-Location $RepoRoot
try {
    $sourceDir = $null

    if (-not $ForceDownload) {
        $candidateDirs = @(
            $(if ($env:ANDROID_HOME) { Join-Path $env:ANDROID_HOME "platform-tools" }),
            $(if ($env:ANDROID_SDK_ROOT) { Join-Path $env:ANDROID_SDK_ROOT "platform-tools" }),
            $(if ($env:LOCALAPPDATA) { Join-Path $env:LOCALAPPDATA "Android\Sdk\platform-tools" }),
            (Join-Path $RepoRoot "target\platform-tools\platform-tools")
        ) | Where-Object { $_ }

        foreach ($dir in $candidateDirs) {
            if (Test-PlatformToolsDir -Dir $dir) {
                $sourceDir = $dir
                Write-Host "==> Found Android platform-tools at $sourceDir"
                break
            }
        }
    }

    if (-not $sourceDir) {
        $downloadRoot = Join-Path $RepoRoot "target\platform-tools"
        $zipPath = Join-Path $downloadRoot $PlatformToolsZipName
        New-Item -ItemType Directory -Force -Path $downloadRoot | Out-Null

        $needDownload = $ForceDownload -or (-not (Test-Path $zipPath -PathType Leaf))
        if (-not $needDownload) {
            $cachedHash = (Get-FileHash -Path $zipPath -Algorithm SHA256).Hash.ToUpperInvariant()
            if ($cachedHash -ne $PlatformToolsSha256.ToUpperInvariant()) {
                Write-Host "==> Cached $PlatformToolsZipName failed SHA-256 verification; re-downloading..."
                Remove-Item -Path $zipPath -Force -ErrorAction SilentlyContinue
                $needDownload = $true
            } else {
                Write-Host "==> Verified cached $PlatformToolsZipName (SHA-256 match)"
            }
        }

        if ($needDownload) {
            $tmpZipPath = "$zipPath.download"
            Remove-Item -Path $tmpZipPath -Force -ErrorAction SilentlyContinue
            Write-Host "==> Downloading pinned Android platform-tools ($PlatformToolsVersion) from $PlatformToolsUrl..."
            try {
                Invoke-WebRequest -Uri $PlatformToolsUrl -OutFile $tmpZipPath -UseBasicParsing
                Assert-FileSha256 -Path $tmpZipPath -ExpectedSha256 $PlatformToolsSha256 -Label $PlatformToolsZipName
                Move-Item -Path $tmpZipPath -Destination $zipPath -Force
                Write-Host "==> Verified $PlatformToolsZipName (SHA-256: $PlatformToolsSha256)"
            }
            catch {
                Remove-Item -Path $tmpZipPath -Force -ErrorAction SilentlyContinue
                throw
            }
        }

        Write-Host "==> Extracting platform-tools into $downloadRoot..."
        Expand-Archive -Path $zipPath -DestinationPath $downloadRoot -Force

        $extractedDir = Join-Path $downloadRoot "platform-tools"
        if (-not (Test-PlatformToolsDir -Dir $extractedDir)) {
            throw "Downloaded archive did not contain required files ($($RequiredFiles -join ', ')) in $extractedDir"
        }
        $sourceDir = $extractedDir
    }

    $stageDir = Join-Path $RepoRoot "dist\unpacked"
    New-Item -ItemType Directory -Force -Path $stageDir | Out-Null

    foreach ($file in $RequiredFiles) {
        $src = Join-Path $sourceDir $file
        $dest = Join-Path $stageDir $file
        Copy-Item -Path $src -Destination $dest -Force
        $item = Get-Item $dest
        Write-Host "    Staged $($item.FullName) ($($item.Length) bytes)"
    }
}
finally {
    Pop-Location
}
