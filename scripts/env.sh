# Git Bash version of env.ps1.  Usage:  source scripts/env.sh
# Lookup order: $KOKODOC_RUST_BIN, .tools/rustup, the neighbouring cell-evolution project, PATH.
_kokodoc_root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
_kokodoc_tc="toolchains/stable-x86_64-pc-windows-msvc/bin"
for _kokodoc_dir in "$KOKODOC_RUST_BIN" "$_kokodoc_root/.tools/rustup/$_kokodoc_tc" "/c/dev/cell-evolution/.tools/rustup/$_kokodoc_tc"; do
    if [ -n "$_kokodoc_dir" ] && [ -x "$_kokodoc_dir/cargo.exe" ]; then
        export PATH="$_kokodoc_dir:$PATH"
        break
    fi
done
export CARGO_HOME="$(cygpath -w "$_kokodoc_root/.tools/cargo")"
command -v cargo >/dev/null || echo "Rust toolchain not found: install Rust from https://rustup.rs or set KOKODOC_RUST_BIN to the folder with cargo.exe" >&2
unset _kokodoc_root _kokodoc_tc _kokodoc_dir
