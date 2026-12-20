# Input is restricted to a window of the expected installed binary. Keep the
# uninstall registry and the NSIS install directory on the disposable account.
param([Parameter(Mandatory = $true)][string]$Executable,
      [Parameter(ValueFromRemainingArguments = $true)][string[]]$Keys)
$ErrorActionPreference = 'Stop'
if ($env:RUNNER_ENVIRONMENT -ne 'github-hosted' -or $env:RUNNER_OS -ne 'Windows' -or
    $env:EVB_RELEASE_DESKTOP -ne 'rehearsal' -or $env:EVB_RELEASE_DRY_RUN -ne 'true') {
    throw 'Expected a disposable Windows rehearsal runner'
}
$reader = @(Get-Process -Name 'EVB Viewer' -ErrorAction SilentlyContinue |
    Where-Object { $_.Path -eq $Executable -and $_.MainWindowHandle -ne 0 })
if ($reader.Count -gt 1) { throw 'Multiple installed reader windows' }
if (!$reader.Count) { Write-Output 0; exit 0 }
$process = $reader[0]
if ($Keys.Count -ne 0) {
    Add-Type -AssemblyName System.Windows.Forms
    Add-Type -TypeDefinition @'
using System;
using System.Runtime.InteropServices;
public static class RehearsalFocus {
    [StructLayout(LayoutKind.Sequential)] public struct Rect { public int Left, Top, Right, Bottom; }
    [DllImport("user32.dll")] public static extern bool GetWindowRect(IntPtr hwnd, out Rect bounds);
    [DllImport("user32.dll")] public static extern bool SetCursorPos(int x, int y);
    [DllImport("user32.dll")] public static extern void mouse_event(uint flags, uint x, uint y, uint data, UIntPtr extra);
    [DllImport("user32.dll")] public static extern IntPtr GetForegroundWindow();
    [DllImport("user32.dll")] public static extern bool SetForegroundWindow(IntPtr window);
}
'@
    $window = $process.MainWindowHandle
    if ([RehearsalFocus]::GetForegroundWindow() -ne $window) {
        [void][RehearsalFocus]::SetForegroundWindow($window)
        Start-Sleep -Milliseconds 300
    }
    $bindings = @{
        settings = '^,'; save = '^s'; close = '^w'; quit = '^q'; commit = '^{ENTER}'
        up = '{UP}'; down = '{DOWN}'; enter = '{ENTER}'; escape = '{ESC}'; end = '{END}'
        space = ' '; '2' = '2'; '3' = '3'; '4' = '4'; note = '^+n'; place = 'pointer'
    }
    foreach ($key in $Keys) {
        if (!$bindings.ContainsKey($key) -or $process.HasExited -or [RehearsalFocus]::GetForegroundWindow() -ne $window) {
            throw 'Reader input target changed or unknown key'
        }
        if ($key -eq 'place') {
            $r = New-Object RehearsalFocus+Rect
            if (![RehearsalFocus]::GetWindowRect($window, [ref]$r)) { throw 'Reader bounds' }
            if (![RehearsalFocus]::SetCursorPos(($r.Left + $r.Right) / 2, $r.Top + ($r.Bottom - $r.Top) * 0.6)) { throw 'Pointer' }
            Start-Sleep -Milliseconds 100
            [RehearsalFocus]::mouse_event(2, 0, 0, 0, [UIntPtr]::Zero)
            [RehearsalFocus]::mouse_event(4, 0, 0, 0, [UIntPtr]::Zero)
            Start-Sleep -Milliseconds 300
        } else {
            [System.Windows.Forms.SendKeys]::SendWait($bindings[$key])
        }
        Start-Sleep -Milliseconds 150
    }
}
Write-Output $process.Id
