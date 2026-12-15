# Git Bash version of env.ps1.  Usage:  source scripts/env.sh
# Lookup order: $KOKO_RUST_BIN, .tools/rustup, the neighbouring cell-evolution project.
_koko_root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
_koko_tc="toolchains/stable-x86_64-pc-windows-msvc/bin"
for _koko_dir in "$KOKO_RUST_BIN" "$_koko_root/.tools/rustup/$_koko_tc" "/c/dev/cell-evolution/.tools/rustup/$_koko_tc"; do
    if [ -n "$_koko_dir" ] && [ -x "$_koko_dir/cargo.exe" ]; then
        export CARGO_HOME="$(cygpath -w "$_koko_root/.tools/cargo")"
        export PATH="$_koko_dir:$PATH"
        break
    fi
done
command -v cargo >/dev/null || echo "Rust toolchain not found: install Rust (rustup.rs) and set KOKO_RUST_BIN to the folder with cargo.exe" >&2
unset _koko_root _koko_tc _koko_dir
