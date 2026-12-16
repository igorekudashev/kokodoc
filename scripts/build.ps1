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
    # Ask Windows for the file icon, independent of the PNG used by the window.
    if (-not ('Kokodoc.BuildIcons' -as [type])) {
        Add-Type -AssemblyName System.Drawing
        Add-Type -TypeDefinition @'
using System;
using System.Runtime.InteropServices;
namespace Kokodoc {
    public static class BuildIcons {
        [DllImport("shell32.dll", CharSet = CharSet.Unicode)]
        public static extern uint ExtractIconEx(string path, int index, out IntPtr large, out IntPtr small, uint count);
        [DllImport("user32.dll")] public static extern bool DestroyIcon(IntPtr icon);
        [DllImport("shell32.dll", CharSet = CharSet.Unicode, ExactSpelling = true)]
        public static extern void SHChangeNotify(int what, uint flags, string item, IntPtr unused);
    }
}
'@
    }
    function Get-KokodocFileIconHash([string]$Path) {
        $large = $small = [IntPtr]::Zero
        $data = [IO.MemoryStream]::new()
        try {
            [void][Kokodoc.BuildIcons]::ExtractIconEx($Path, 0, [ref]$large, [ref]$small, 1)
            foreach ($handle in @($large, $small)) {
                if ($handle -eq [IntPtr]::Zero) { throw "Missing icon in $Path" }
                $bitmap = [Drawing.Icon]::FromHandle($handle).ToBitmap()
                try { $bitmap.Save($data, [Drawing.Imaging.ImageFormat]::Png) }
                finally { $bitmap.Dispose() }
            }
            $data.Position = 0
            return (Get-FileHash -InputStream $data -Algorithm SHA256).Hash
        } finally {
            $data.Dispose()
            foreach ($handle in @($large, $small)) {
                if ($handle -ne [IntPtr]::Zero) { [void][Kokodoc.BuildIcons]::DestroyIcon($handle) }
            }
        }
    }
    $binary = Join-Path $target "release\kokodoc.exe"
    $icon = Join-Path $ProjectRoot "crates\app\assets\kokodoc.ico"
    if ((Get-KokodocFileIconHash $binary) -ne (Get-KokodocFileIconHash $icon)) {
        throw 'The EXE icon does not match the source ICO.'
    }
    Copy-Item -LiteralPath $binary -Destination $dist -Force
    $exe = Get-Item (Join-Path $dist "kokodoc.exe")
    # SHCNE_UPDATEITEM for the published file only.
    [Kokodoc.BuildIcons]::SHChangeNotify(0x2000, 0x2005, $exe.FullName, [IntPtr]::Zero)
    Write-Host ("{0}  {1:N1} MB" -f $exe.FullName, ($exe.Length / 1MB))
} finally {
    Pop-Location
}
