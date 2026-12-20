<#
.SYNOPSIS
    Downloads and SHA-256 verifies PhoneCam's optional 100% local offline AI vision models
    and (optionally) the Windows x64 ONNX Runtime DirectML dynamic library.

.DESCRIPTION
    Stages open-source ONNX models locally so PhoneCam can run YuNet face detection,
    MediaPipe Selfie Segmentation portrait bokeh, and MediaPipe Palm + HandPose gesture
    recognition 100% offline with zero telemetry:

    1. OpenCV Zoo YuNet Face Detection (`yunet.onnx`)
       - Source:  https://github.com/opencv/opencv_zoo/raw/main/models/face_detection_yunet/face_detection_yunet_2023mar.onnx
       - License: MIT License (OpenCV Zoo / YuNet)
       - SHA-256: 8F2383E4DD3CFBB4553EA8718107FC0423210DC964F9F4280604804ED2552FA4

    2. MediaPipe Selfie Segmentation Landscape (`selfie_segmenter.onnx`, 256x144)
       - Source:  https://huggingface.co/webml/models-moved/resolve/main/selfie-segmentation-landscape.onnx
       - License: Apache License 2.0 (Google MediaPipe Selfie Segmenter)
       - SHA-256: 83F25AE6E3A0555E3E64A20D0650C5D96E7C9F0666226724E6B9AC65D6C960FE

    3. OpenCV Zoo MediaPipe Palm Detection (`palm_detection_mediapipe_2023feb.onnx`, ~3.9 MB)
       - Source:  https://huggingface.co/opencv/palm_detection_mediapipe/resolve/main/palm_detection_mediapipe_2023feb.onnx
       - License: Apache License 2.0 (Google MediaPipe / OpenCV Zoo)
       - SHA-256: 78FF51C38496B7FC8B8EBDB6CC8C1ABB02FA6C38427C6848254CDABA57FCCE7C

    4. OpenCV Zoo MediaPipe HandPose Estimation (`handpose_estimation_mediapipe_2023feb.onnx`, ~4.1 MB)
       - Source:  https://huggingface.co/opencv/handpose_estimation_mediapipe/resolve/main/handpose_estimation_mediapipe_2023feb.onnx
       - License: Apache License 2.0 (Google MediaPipe / OpenCV Zoo)
       - SHA-256: DB0898AE717B76B075D9BF563AF315B29562E11F8DF5027A1EF07B02BEF6D81C

    5. ONNX Runtime DirectML Runtime (`onnxruntime.dll`, Windows x64, optional via -SkipOnnxRuntime)
       - Source:  https://www.nuget.org/api/v2/package/Microsoft.ML.OnnxRuntime.DirectML/1.20.1
       - Entry:   runtimes/win-x64/native/onnxruntime.dll
       - License: MIT License (Microsoft ONNX Runtime)
       - Package SHA-256: 6763468507B7CFC777B1334B3E174C11A540DDACB7BD4354BC2E0EC89E56EEC2

    Without these files staged, PhoneCam automatically runs in "Fast CPU Fallback" mode with
    zero crashes or startup errors.

.PARAMETER OutputDir
    Target directory for staged `.onnx` models (and `onnxruntime.dll` unless staged alongside
    `phonecam.exe`). Defaults to `<repo>/dist/unpacked/models`.

.PARAMETER SkipOnnxRuntime
    Downloads only the `.onnx` models and skips downloading `Microsoft.ML.OnnxRuntime.DirectML`.

.PARAMETER ForceDownload
    Re-downloads and re-verifies files even if already present and matching SHA-256.

.EXAMPLE
    .\scripts\fetch-ml-models.ps1

.EXAMPLE
    .\scripts\fetch-ml-models.ps1 -OutputDir "C:\ProgramData\PhoneCam\models"
#>
[CmdletBinding()]
param(
    [string]$OutputDir,
    [switch]$SkipOnnxRuntime,
    [switch]$ForceDownload
)

$ErrorActionPreference = "Stop"

$RepoRoot = Split-Path -Parent $PSScriptRoot
if (-not $OutputDir) {
    $OutputDir = Join-Path $RepoRoot "dist\unpacked\models"
}

$Artifacts = @(
    @{
        Name    = "YuNet Face Detection (MIT)"
        File    = "yunet.onnx"
        Url     = "https://github.com/opencv/opencv_zoo/raw/main/models/face_detection_yunet/face_detection_yunet_2023mar.onnx"
        Sha256  = "8F2383E4DD3CFBB4553EA8718107FC0423210DC964F9F4280604804ED2552FA4"
        License = "MIT"
    },
    @{
        Name    = "MediaPipe Selfie Segmentation Landscape (Apache-2.0)"
        File    = "selfie_segmenter.onnx"
        Url     = "https://huggingface.co/webml/models-moved/resolve/main/selfie-segmentation-landscape.onnx"
        Sha256  = "83F25AE6E3A0555E3E64A20D0650C5D96E7C9F0666226724E6B9AC65D6C960FE"
        License = "Apache-2.0"
    },
    @{
        Name    = "MediaPipe Palm Detection (Apache-2.0)"
        File    = "palm_detection_mediapipe_2023feb.onnx"
        Url     = "https://huggingface.co/opencv/palm_detection_mediapipe/resolve/main/palm_detection_mediapipe_2023feb.onnx"
        Sha256  = "78FF51C38496B7FC8B8EBDB6CC8C1ABB02FA6C38427C6848254CDABA57FCCE7C"
        License = "Apache-2.0"
    },
    @{
        Name    = "MediaPipe HandPose 21-Keypoint Estimation (Apache-2.0)"
        File    = "handpose_estimation_mediapipe_2023feb.onnx"
        Url     = "https://huggingface.co/opencv/handpose_estimation_mediapipe/resolve/main/handpose_estimation_mediapipe_2023feb.onnx"
        Sha256  = "DB0898AE717B76B075D9BF563AF315B29562E11F8DF5027A1EF07B02BEF6D81C"
        License = "Apache-2.0"
    }
)

$OrtPackage = @{
    Name       = "Microsoft.ML.OnnxRuntime.DirectML 1.20.1 (MIT)"
    Url        = "https://www.nuget.org/api/v2/package/Microsoft.ML.OnnxRuntime.DirectML/1.20.1"
    Sha256     = "6763468507B7CFC777B1334B3E174C11A540DDACB7BD4354BC2E0EC89E56EEC2"
    ZipEntry   = "runtimes/win-x64/native/onnxruntime.dll"
    OutputFile = "onnxruntime.dll"
    License    = "MIT"
}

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

New-Item -ItemType Directory -Force -Path $OutputDir | Out-Null
$ResolvedOut = (Resolve-Path $OutputDir).Path
Write-Host "==> Staging local offline ML vision assets into $ResolvedOut"

foreach ($item in $Artifacts) {
    $dest = Join-Path $ResolvedOut $item.File
    $needsDownload = $ForceDownload -or (-not (Test-Path $dest -PathType Leaf))

    if (-not $needsDownload) {
        $existingHash = (Get-FileHash -Path $dest -Algorithm SHA256).Hash.ToUpperInvariant()
        if ($existingHash -eq $item.Sha256.ToUpperInvariant()) {
            $size = (Get-Item $dest).Length
            Write-Host "    [OK] $($item.File) already verified ($size bytes, SHA-256 match)"
            continue
        }
        Write-Host "    [WARN] Existing $($item.File) hash mismatch; re-downloading..."
        $needsDownload = $true
    }

    Write-Host "==> Downloading $($item.Name)..."
    Write-Host "    URL: $($item.Url)"
    $tmpFile = "$dest.download"
    try {
        Invoke-WebRequest -Uri $item.Url -OutFile $tmpFile -UseBasicParsing
        Assert-FileSha256 -Path $tmpFile -ExpectedSha256 $item.Sha256 -Label $item.File
        Move-Item -Path $tmpFile -Destination $dest -Force
        Set-Content -Path "$dest.sha256" -Value ("{0}  {1}" -f $item.Sha256.ToLowerInvariant(), $item.File) -NoNewline
        $size = (Get-Item $dest).Length
        Write-Host "    [OK] Staged $($item.File) ($size bytes, SHA-256 verified + .sha256 manifest)"
    }
    catch {
        Remove-Item -Path $tmpFile -Force -ErrorAction SilentlyContinue
        throw
    }
}

if (-not $SkipOnnxRuntime) {
    $ortDest = Join-Path $ResolvedOut $OrtPackage.OutputFile
    $ortManifest = "$ortDest.sha256"
    $ortNeedsDownload = $ForceDownload -or (-not (Test-Path $ortDest -PathType Leaf))

    if (-not $ortNeedsDownload) {
        if (Test-Path $ortManifest -PathType Leaf) {
            $manifestContent = (Get-Content -Path $ortManifest -Raw).Trim()
            $expectedOrtHash = ($manifestContent -split '\s+')[0].ToUpperInvariant()
            $actualOrtHash = (Get-FileHash -Path $ortDest -Algorithm SHA256).Hash.ToUpperInvariant()
            if ($expectedOrtHash -and ($actualOrtHash -eq $expectedOrtHash)) {
                $size = (Get-Item $ortDest).Length
                Write-Host "    [OK] $($OrtPackage.OutputFile) already verified ($size bytes, SHA-256 manifest match)"
            }
            else {
                Write-Host "    [WARN] Existing $($OrtPackage.OutputFile) SHA-256 mismatch; re-downloading..."
                $ortNeedsDownload = $true
            }
        }
        else {
            Write-Host "    [WARN] Missing SHA-256 manifest for $($OrtPackage.OutputFile); re-downloading and verifying..."
            $ortNeedsDownload = $true
        }
    }

    if ($ortNeedsDownload) {
        $tempDir = Join-Path ([System.IO.Path]::GetTempPath()) ("phonecam-ort-" + [System.Guid]::NewGuid().ToString("N"))
        New-Item -ItemType Directory -Force -Path $tempDir | Out-Null
        $nupkgPath = Join-Path $tempDir "Microsoft.ML.OnnxRuntime.DirectML.nupkg"
        try {
            Write-Host "==> Downloading $($OrtPackage.Name)..."
            Write-Host "    URL: $($OrtPackage.Url)"
            Invoke-WebRequest -Uri $OrtPackage.Url -OutFile $nupkgPath -UseBasicParsing
            Assert-FileSha256 -Path $nupkgPath -ExpectedSha256 $OrtPackage.Sha256 -Label $OrtPackage.Name

            Add-Type -AssemblyName System.IO.Compression.FileSystem
            $zip = [System.IO.Compression.ZipFile]::OpenRead($nupkgPath)
            try {
                $entry = $zip.GetEntry($OrtPackage.ZipEntry)
                if (-not $entry) {
                    throw "Expected entry '$($OrtPackage.ZipEntry)' not found inside ONNX Runtime NuGet package."
                }
                [System.IO.Compression.ZipFileExtensions]::ExtractToFile($entry, $ortDest, $true)
            }
            finally {
                $zip.Dispose()
            }

            $ortHash = (Get-FileHash -Path $ortDest -Algorithm SHA256).Hash.ToLowerInvariant()
            Set-Content -Path "$ortDest.sha256" -Value ("{0}  {1}" -f $ortHash, $OrtPackage.OutputFile) -NoNewline
            $size = (Get-Item $ortDest).Length
            Write-Host "    [OK] Extracted $($OrtPackage.OutputFile) ($size bytes, NuGet SHA-256 verified + .sha256 manifest)"
        }
        finally {
            Remove-Item -Path $tempDir -Recurse -Force -ErrorAction SilentlyContinue
        }
    }
}
else {
    Write-Host "==> Skipping ONNX Runtime download (-SkipOnnxRuntime specified)."
}

Write-Host "==> Done! PhoneCam will automatically detect models in $ResolvedOut (or via PHONECAM_MODEL_DIR / PHONECAM_ORT_PATH)."
