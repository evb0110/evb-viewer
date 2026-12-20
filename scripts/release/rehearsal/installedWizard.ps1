# The packaged Electron updater runs the assisted installer. Follow the same
# current-user choice and Run checkbox a user sees. Never search by window title.
param([Parameter(Mandatory = $true)][string]$Executable,
      [Parameter(Mandatory = $true)][string]$Version,
      [Parameter(Mandatory = $true)][string]$Sha256)
$ErrorActionPreference = 'Stop'
if ($env:RUNNER_ENVIRONMENT -ne 'github-hosted' -or $env:RUNNER_OS -ne 'Windows' -or
    $env:EVB_RELEASE_DESKTOP -ne 'rehearsal' -or $env:EVB_RELEASE_DRY_RUN -ne 'true') {
    throw 'Requires a disposable Windows rehearsal account'
}
Add-Type -TypeDefinition @'
using System;
using System.Runtime.InteropServices;
using System.Text;
public static class AssistedUpdate {
    [DllImport("kernel32.dll", SetLastError=true)] static extern bool GetExitCodeProcess(SafeHandle process, out uint result);
    public static uint Status(SafeHandle process) {
        uint code;
        if (!GetExitCodeProcess(process, out code)) throw new System.ComponentModel.Win32Exception(Marshal.GetLastWin32Error());
        return code;
    }
    delegate bool Visit(IntPtr window, IntPtr state);
    [DllImport("user32.dll")] static extern bool EnumChildWindows(IntPtr parent, Visit callback, IntPtr state);
    [DllImport("user32.dll")] static extern uint GetWindowThreadProcessId(IntPtr window, out uint pid);
    [DllImport("user32.dll")] static extern bool IsWindowEnabled(IntPtr window);
    [DllImport("user32.dll")] static extern bool IsWindowVisible(IntPtr window);
    [DllImport("user32.dll")] static extern IntPtr GetDlgItem(IntPtr window, int id);
    [DllImport("user32.dll", CharSet=CharSet.Unicode)] static extern IntPtr SendMessageTimeout(IntPtr window, uint message, IntPtr size, StringBuilder text, uint flags, uint ms, out IntPtr reply);
    [DllImport("user32.dll")] static extern bool PostMessage(IntPtr window, uint message, IntPtr wparam, IntPtr lparam);
    static bool Owned(IntPtr window, int pid) {
        uint owner;
        GetWindowThreadProcessId(window, out owner);
        return owner == pid && IsWindowVisible(window) && IsWindowEnabled(window);
    }
    static string Label(IntPtr window) {
        var text = new StringBuilder(200);
        IntPtr reply;
        if (SendMessageTimeout(window, 13, (IntPtr)text.Capacity, text, 2, 1500, out reply) == IntPtr.Zero) return "";
        return text.ToString().Replace("&", "");
    }
    public static bool Click(IntPtr window, int pid, string action, string choice) {
        var button = GetDlgItem(window, 1);
        if (!Owned(button, pid) || Label(button) != action) return false;
        bool selected = false;
        EnumChildWindows(window, (control, state) => {
            IntPtr reply;
            if (Owned(control, pid) && Label(control) == choice &&
                SendMessageTimeout(control, 240, IntPtr.Zero, null, 2, 1500, out reply) != IntPtr.Zero &&
                reply == (IntPtr)1) selected = true;
            return true;
        }, IntPtr.Zero);
        if (!selected) return false;
        if (!Owned(button, pid) || Label(button) != action ||
            !PostMessage(button, 245, IntPtr.Zero, IntPtr.Zero)) throw new Exception("Installer page changed");
        return true;
    }
}
'@
$id = 'b68c769c-a90b-5bb3-99a0-27aba9c7c4f1'
$install = "HKCU:\Software\$id"
$remove = "HKCU:\Software\Microsoft\Windows\CurrentVersion\Uninstall\$id"
$root = Split-Path -Parent $Executable
$deadline = [DateTime]::UtcNow.AddSeconds(150)
$installer = $null
$advanced = $false
while ([DateTime]::UtcNow -lt $deadline) {
    if (!$installer) {
        $images = Get-CimInstance Win32_Process -Filter "Name LIKE '%setup%.exe' OR Name = 'installer.exe' OR Name LIKE '%evb%.exe'"
        foreach ($image in $images) {
            if (!$image.ExecutablePath -or $image.CommandLine -notmatch '(^|\s)--updated(\s|$)' -or
                $image.CommandLine -notmatch '(^|\s)--force-run(\s|$)') { continue }
            $candidate = Get-Process -Id $image.ProcessId -ErrorAction SilentlyContinue
            if (!$candidate -or $candidate.Path -ne $image.ExecutablePath) { continue }
            if ((Get-FileHash -LiteralPath $candidate.Path -Algorithm SHA256).Hash -ne $Sha256) { continue }
            if ($installer) { throw 'Two matching NSIS updates' }
            $installer = $candidate
            # Keep a handle while the process is alive. Get-Process can no
            # longer open it to retrieve the exit code once NSIS retires.
            $handle = $candidate.SafeHandle
            Write-Output "Verified assisted NSIS update $Sha256"
        }
    }
    if ($installer) {
        $installer.Refresh()
        if ($installer.HasExited) { throw "Installer exited before Finish ($($installer.ExitCode))" }
        $window = $installer.MainWindowHandle
        $actual = (Get-ItemProperty -LiteralPath $install -ErrorAction SilentlyContinue).InstallLocation
        if (!$advanced -and $actual -eq $root -and
            [AssistedUpdate]::Click($window, $installer.Id, 'Next >', "Only for me ($env:USERNAME)")) {
            $advanced = $true
            Write-Output 'Selected Next for the existing per-user installation'
        }
        $display = (Get-ItemProperty -LiteralPath $remove -ErrorAction SilentlyContinue).DisplayVersion
        if ($advanced -and $display -eq $Version -and $actual -eq $root -and
            [AssistedUpdate]::Click($window, $installer.Id, 'Finish', 'Run EVB Viewer')) {
            if (!$installer.WaitForExit(30000)) { throw 'NSIS did not exit' }
            $result = [AssistedUpdate]::Status($handle)
            if ($result -ne 0) { throw "NSIS exited $result" }
            Write-Output "Finished assisted NSIS update $Version"
            exit 0
        }
    }
    Start-Sleep -Milliseconds 250
}
throw "NSIS update timed out (verified=$($null -ne $installer), advanced=$advanced, version=$display)"
