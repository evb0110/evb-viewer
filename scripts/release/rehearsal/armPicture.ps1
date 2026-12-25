# The window of the app itself, also when a first-run screen of Windows covers it.
param([string]$Executable, [string]$File)
Add-Type -AssemblyName System.Drawing
Add-Type 'using System; using System.Runtime.InteropServices; public static class P { [StructLayout(LayoutKind.Sequential)] public struct R { public int L, T, Rt, B; } [DllImport("user32.dll")] public static extern bool GetWindowRect(IntPtr h, out R r); [DllImport("user32.dll")] public static extern bool PrintWindow(IntPtr h, IntPtr dc, uint flags); }'
$p = Get-Process 'EVB Viewer' -ErrorAction SilentlyContinue | Where-Object { $_.Path -eq $Executable -and $_.MainWindowHandle -ne 0 } | Select-Object -First 1
if (-not $p) { 'no window'; exit 0 }
$r = New-Object P+R; $null = [P]::GetWindowRect($p.MainWindowHandle, [ref]$r)
$i = New-Object Drawing.Bitmap ($r.Rt - $r.L), ($r.B - $r.T); $g = [Drawing.Graphics]::FromImage($i); $dc = $g.GetHdc()
"title '$($p.MainWindowTitle)', size $($i.Width)x$($i.Height), printed $([P]::PrintWindow($p.MainWindowHandle, $dc, 2))"
$g.ReleaseHdc($dc); $i.Save($File)
