# Builds the release version and puts it into dist\kokodoc.exe.
# Usage:  powershell -ExecutionPolicy Bypass -File scripts\build.ps1
$ErrorActionPreference = "Stop"
$ProjectRoot = Split-Path -Parent $PSScriptRoot
& (Join-Path $PSScriptRoot "fetch-mupdf.ps1")
. (Join-Path $PSScriptRoot "env.ps1")
Push-Location $ProjectRoot
try {
    # Rust embeds the source locations of panics, including paths in our local crate cache.
    # Keep release builds independent of the name and location of the checkout.
    $target = Join-Path $ProjectRoot "target"
    $mapping = "target.x86_64-pc-windows-msvc.rustflags=['''--remap-path-prefix=$ProjectRoot=kokodoc''']"
    & cargo build --locked --release --package kokodoc --bin kokodoc --target-dir $target --config $mapping
    if ($LASTEXITCODE -ne 0) { throw "The build failed ($LASTEXITCODE)" }
    $dist = Join-Path $ProjectRoot "dist"
    New-Item -ItemType Directory -Force $dist | Out-Null
    Copy-Item -LiteralPath (Join-Path $target "release\kokodoc.exe") -Destination $dist -Force
    $exe = Get-Item (Join-Path $dist "kokodoc.exe")
    Write-Host ("{0}  {1:N1} MB" -f $exe.FullName, ($exe.Length / 1MB))
} finally {
    Pop-Location
}
