# Activates the Rust toolchain for the current PowerShell session.
# Usage:  . .\scripts\env.ps1
#
# The toolchain is looked up in this order:
#   1. $env:KOKODOC_RUST_BIN     - explicit path to a folder with cargo.exe and rustc.exe
#   2. .tools\rustup             - private copy inside the project
#   3. C:\dev\cell-evolution     - toolchain of the neighbouring project (only read, never changed)
#   4. PATH                      - an ordinary installation from https://rustup.rs
# Crates are always cached inside this project, in .tools\cargo.
$ProjectRoot = Split-Path -Parent $PSScriptRoot
$toolchain = "toolchains\stable-x86_64-pc-windows-msvc\bin"
$candidates = @(
    $env:KOKODOC_RUST_BIN,
    (Join-Path $ProjectRoot ".tools\rustup\$toolchain"),
    "C:\dev\cell-evolution\.tools\rustup\$toolchain"
) | Where-Object { $_ }
$rustBin = $candidates | Where-Object { Test-Path (Join-Path $_ "cargo.exe") } | Select-Object -First 1
$env:CARGO_HOME = Join-Path $ProjectRoot ".tools\cargo"
if ($rustBin) {
    if (-not ($env:PATH -split ';' | Where-Object { $_ -eq $rustBin })) { $env:PATH = "$rustBin;$env:PATH" }
} elseif (-not (Get-Command cargo -ErrorAction SilentlyContinue)) {
    throw "Rust toolchain not found. Install Rust from https://rustup.rs or set KOKODOC_RUST_BIN to the folder with cargo.exe."
}
