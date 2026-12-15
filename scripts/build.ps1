# Builds the release version and puts it into dist\kokodoc.exe.
# Usage:  powershell -ExecutionPolicy Bypass -File scripts\build.ps1
$ErrorActionPreference = "Stop"
$ProjectRoot = Split-Path -Parent $PSScriptRoot
& (Join-Path $PSScriptRoot "fetch-mupdf.ps1")
. (Join-Path $PSScriptRoot "env.ps1")
Push-Location $ProjectRoot
try {
    & cargo build --release --package kokodoc --bin kokodoc
    if ($LASTEXITCODE -ne 0) { throw "The build failed ($LASTEXITCODE)" }
    $dist = Join-Path $ProjectRoot "dist"
    New-Item -ItemType Directory -Force $dist | Out-Null
    Copy-Item (Join-Path $ProjectRoot "target\release\kokodoc.exe") $dist -Force
    $exe = Get-Item (Join-Path $dist "kokodoc.exe")
    Write-Host ("{0}  {1:N1} MB" -f $exe.FullName, ($exe.Length / 1MB))
} finally {
    Pop-Location
}
