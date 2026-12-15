# Downloads the pinned MuPDF sources, checks the SHA-256 and unpacks them to third_party\mupdf.
# Usage:  powershell -ExecutionPolicy Bypass -File scripts\fetch-mupdf.ps1
# The checksum was cross-checked with the Homebrew formula for the same URL.
$ErrorActionPreference = "Stop"
$ProgressPreference = "SilentlyContinue"

$Version = "1.28.7"
$Sha256 = "4052527c5064dc15033f8c2d842665afd409be520c9f52945ef703e5dec9d3ea"
$Url = "https://mupdf.com/downloads/archive/mupdf-$Version-source.tar.gz"

$ProjectRoot = Split-Path -Parent $PSScriptRoot
$Downloads = Join-Path $ProjectRoot ".tools\downloads"
$Archive = Join-Path $Downloads "mupdf-$Version-source.tar.gz"
$Target = Join-Path $ProjectRoot "third_party\mupdf"
$Stamp = Join-Path $Target ".kokodoc-version"

if ((Test-Path $Stamp) -and ((Get-Content $Stamp -Raw).Trim() -eq $Version)) {
    Write-Host "MuPDF $Version is already in place: $Target"
    exit 0
}

New-Item -ItemType Directory -Force $Downloads | Out-Null
if (-not (Test-Path $Archive)) {
    Write-Host "Downloading $Url"
    & curl.exe --fail --location --silent --show-error --output "$Archive.part" $Url
    if ($LASTEXITCODE -ne 0) { throw "Download failed ($LASTEXITCODE)" }
    Move-Item -Force "$Archive.part" $Archive
}

$Actual = (Get-FileHash -Algorithm SHA256 $Archive).Hash.ToLowerInvariant()
if ($Actual -ne $Sha256) { throw "SHA-256 mismatch for ${Archive}: expected $Sha256, got $Actual" }
Write-Host "SHA-256 is correct"

if (Test-Path $Target) { Remove-Item -Recurse -Force $Target }
New-Item -ItemType Directory -Force $Target | Out-Null
# Unused parts are skipped: they are large, and some contain symlinks that need admin rights on Windows.
$Skip = "freeglut", "zxing-cpp", "tesseract", "leptonica", "curl"
$Excludes = $Skip | ForEach-Object { "--exclude=*/thirdparty/$_/*" }
& "$env:SystemRoot\System32\tar.exe" -xf $Archive -C $Target --strip-components=1 @Excludes
if ($LASTEXITCODE -ne 0) { throw "Unpacking failed ($LASTEXITCODE)" }
Set-Content -Encoding ascii $Stamp $Version
Write-Host "MuPDF $Version unpacked to $Target"
