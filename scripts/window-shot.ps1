# Starts the program, saves a picture of its window and closes it again.
# Usage: scripts\window-shot.ps1 -Out shot.png [-File some.pdf] [-Seconds 3] [-Do "press 34; wait 500; shot second.png"]
# -Do: what happens before the picture is taken: press CODE (a virtual key, for example 34 for Page Down);
# wait MILLISECONDS; shot FILE. The keys go to this window alone. The mouse cannot be imitated in this way; use the
# example `ui` for it.
param([string]$Out, [string]$File = "", [double]$Seconds = 3, [string]$Exe = "", [string]$Do = "")
Add-Type -AssemblyName System.Drawing
Add-Type @"
using System; using System.Runtime.InteropServices;
public static class Win {
  [DllImport("user32.dll")] public static extern bool PrintWindow(IntPtr h, IntPtr dc, uint flags);
  [DllImport("user32.dll")] public static extern bool GetWindowRect(IntPtr h, out RECT r);
  [DllImport("user32.dll")] public static extern bool PostMessageW(IntPtr h, uint message, IntPtr w, IntPtr l);
  [StructLayout(LayoutKind.Sequential)] public struct RECT { public int L, T, R, B; }
}
"@
$root = Split-Path -Parent $PSScriptRoot
if (-not $Exe) { $Exe = Join-Path $root "target\release\kokodoc.exe" }
# The settings of the user stay as they are.
$env:KOKODOC_HOME = Join-Path $root "testdata\generated\home"
$watch = [Diagnostics.Stopwatch]::StartNew()
$p = if ($File) { Start-Process $Exe -ArgumentList "`"$File`"" -PassThru } else { Start-Process $Exe -PassThru }
while (-not $p.HasExited -and $p.MainWindowHandle -eq 0 -and $watch.Elapsed.TotalSeconds -lt 20) { Start-Sleep -Milliseconds 10; $p.Refresh() }
"window after $([int]$watch.ElapsedMilliseconds) ms"
Start-Sleep -Seconds $Seconds
$p.Refresh()
if ($p.HasExited) { "the program exited with code $($p.ExitCode)"; exit 1 }
function Save-Picture([string]$Target) {
    $r = New-Object Win+RECT
    [void][Win]::GetWindowRect($p.MainWindowHandle, [ref]$r)
    $bmp = New-Object Drawing.Bitmap ($r.R - $r.L), ($r.B - $r.T)
    $g = [Drawing.Graphics]::FromImage($bmp)
    $dc = $g.GetHdc()
    [void][Win]::PrintWindow($p.MainWindowHandle, $dc, 2)
    $g.ReleaseHdc($dc)
    $bmp.Save($Target)
}
$window = $p.MainWindowHandle
foreach ($step in $Do -split ";" | Where-Object { $_.Trim() }) {
    $what, $value = $step.Trim() -split "\s+", 2
    switch ($what) {
        "press" {
            [void][Win]::PostMessageW($window, 0x100, [IntPtr][int]$value, [IntPtr]1)
            [void][Win]::PostMessageW($window, 0x101, [IntPtr][int]$value, [IntPtr]0xC0000001)
        }
        "wait" { Start-Sleep -Milliseconds ([int]$value) }
        "shot" { Save-Picture $value }
        default { "unknown step: $step" }
    }
}
Save-Picture $Out
$p.Refresh()
"memory {0:N0} MB, title '{1}', responding {2}" -f ($p.WorkingSet64 / 1MB), $p.MainWindowTitle, $p.Responding
[void]$p.CloseMainWindow()
if (-not $p.WaitForExit(3000)) { $p.Kill(); "had to be killed" } else { "closed normally, exit code $($p.ExitCode)" }
