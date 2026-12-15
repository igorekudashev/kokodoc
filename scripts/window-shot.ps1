# Starts the program, saves a picture of its window and closes it again.
# Usage: scripts\window-shot.ps1 -Out shot.png [-File some.pdf] [-Seconds 3]
param([string]$Out, [string]$File = "", [double]$Seconds = 3, [string]$Exe = "")
Add-Type -AssemblyName System.Drawing
Add-Type @"
using System; using System.Runtime.InteropServices;
public static class Win {
  [DllImport("user32.dll")] public static extern bool PrintWindow(IntPtr h, IntPtr dc, uint flags);
  [DllImport("user32.dll")] public static extern bool GetWindowRect(IntPtr h, out RECT r);
  [StructLayout(LayoutKind.Sequential)] public struct RECT { public int L, T, R, B; }
}
"@
$root = Split-Path -Parent $PSScriptRoot
if (-not $Exe) { $Exe = Join-Path $root "target\release\koko-pdf.exe" }
$watch = [Diagnostics.Stopwatch]::StartNew()
$p = if ($File) { Start-Process $Exe -ArgumentList "`"$File`"" -PassThru } else { Start-Process $Exe -PassThru }
while (-not $p.HasExited -and $p.MainWindowHandle -eq 0 -and $watch.Elapsed.TotalSeconds -lt 20) { Start-Sleep -Milliseconds 10; $p.Refresh() }
"window after $([int]$watch.ElapsedMilliseconds) ms"
Start-Sleep -Seconds $Seconds
$p.Refresh()
if ($p.HasExited) { "the program exited with code $($p.ExitCode)"; exit 1 }
$r = New-Object Win+RECT
[void][Win]::GetWindowRect($p.MainWindowHandle, [ref]$r)
$bmp = New-Object Drawing.Bitmap ($r.R - $r.L), ($r.B - $r.T)
$g = [Drawing.Graphics]::FromImage($bmp)
$dc = $g.GetHdc()
[void][Win]::PrintWindow($p.MainWindowHandle, $dc, 2)
$g.ReleaseHdc($dc)
$bmp.Save($Out)
"memory {0:N0} MB, title '{1}', responding {2}" -f ($p.WorkingSet64 / 1MB), $p.MainWindowTitle, $p.Responding
[void]$p.CloseMainWindow()
if (-not $p.WaitForExit(3000)) { $p.Kill(); "had to be killed" } else { "closed normally, exit code $($p.ExitCode)" }
