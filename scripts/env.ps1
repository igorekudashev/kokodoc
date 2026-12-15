# Activates the Rust toolchain for the current PowerShell session.
# Usage:  . .\scripts\env.ps1
#
# The toolchain is looked up in this order:
#   1. $env:KOKO_RUST_BIN        - explicit path to a folder with cargo.exe and rustc.exe
#   2. .tools\rustup             - private copy inside the project
#   3. C:\dev\cell-evolution     - toolchain of the neighbouring project (only read, never changed)
# Crates are always cached inside this project, in .tools\cargo.
$ProjectRoot = Split-Path -Parent $PSScriptRoot
$toolchain = "toolchains\stable-x86_64-pc-windows-msvc\bin"
$candidates = @(
    $env:KOKO_RUST_BIN,
    (Join-Path $ProjectRoot ".tools\rustup\$toolchain"),
    "C:\dev\cell-evolution\.tools\rustup\$toolchain"
) | Where-Object { $_ }
$rustBin = $candidates | Where-Object { Test-Path (Join-Path $_ "cargo.exe") } | Select-Object -First 1
if (-not $rustBin) { throw "Rust toolchain not found. Install Rust (rustup.rs) and set KOKO_RUST_BIN to the folder with cargo.exe." }

$env:CARGO_HOME = Join-Path $ProjectRoot ".tools\cargo"
if (-not ($env:PATH -split ';' | Where-Object { $_ -eq $rustBin })) {
    $env:PATH = "$rustBin;$env:PATH"
}
