# Input is restricted to a window of the expected installed binary. Keep the
# uninstall registry and the NSIS install directory on the disposable account.
param([Parameter(Mandatory = $true)][string]$Executable,
      [Parameter(ValueFromRemainingArguments = $true)][string[]]$Keys)
$ErrorActionPreference = 'Stop'
if ($env:RUNNER_ENVIRONMENT -ne 'github-hosted' -or $env:RUNNER_OS -ne 'Windows' -or
    $env:EVB_RELEASE_DESKTOP -ne 'rehearsal' -or $env:EVB_RELEASE_DRY_RUN -ne 'true') {
    throw 'Expected a disposable Windows rehearsal runner'
}
$reader = @(Get-Process -Name 'evb-viewer-next' -ErrorAction SilentlyContinue |
    Where-Object { $_.Path -eq $Executable -and $_.MainWindowHandle -ne 0 })
if ($reader.Count -gt 1) { throw 'Multiple installed reader windows' }
if (!$reader.Count) { Write-Output 0; exit 0 }
$process = $reader[0]
if ($Keys.Count -ne 0) {
    # Hosted runners can paint in a non-interactive session without a foreground
    # window. Post only to this reader's queue. GPUI translates queued keydown
    # messages and reads shortcuts with GetKeyState on the window thread.
    Add-Type -TypeDefinition @'
using System;
using System.Runtime.InteropServices;
using System.Threading;
public static class ReaderInput {
    [StructLayout(LayoutKind.Sequential)] struct Rect { public int Left, Top, Right, Bottom; }
    [DllImport("user32.dll")] static extern bool GetClientRect(IntPtr hwnd, out Rect r);
    [DllImport("user32.dll")] static extern uint GetWindowThreadProcessId(IntPtr hwnd, out int pid);
    [DllImport("kernel32.dll")] static extern uint GetCurrentThreadId();
    [DllImport("user32.dll")] static extern uint GetQueueStatus(uint flags);
    [DllImport("user32.dll")] static extern bool AttachThreadInput(uint from, uint to, bool attach);
    [DllImport("user32.dll")] static extern bool GetKeyboardState([Out] byte[] state);
    [DllImport("user32.dll")] static extern bool SetKeyboardState(byte[] state);
    [DllImport("user32.dll")] static extern uint MapVirtualKey(uint key, uint mode);
    [DllImport("user32.dll")] static extern bool PostMessage(IntPtr h, uint msg, IntPtr w, IntPtr l);
    static uint Owner(IntPtr hwnd, int pid) {
        int owner;
        uint thread = GetWindowThreadProcessId(hwnd, out owner);
        if (thread == 0 || owner != pid) throw new InvalidOperationException("Reader window changed");
        return thread;
    }
    static void Post(IntPtr hwnd, int pid, uint message, int key, int data) {
        Owner(hwnd, pid);
        if (!PostMessage(hwnd, message, (IntPtr)key, (IntPtr)data)) throw new InvalidOperationException("Reader input failed");
    }
    public static void Place(IntPtr hwnd, int pid) {
        Rect r;
        Owner(hwnd, pid);
        if (!GetClientRect(hwnd, out r) || r.Right < 400 || r.Bottom < 300) throw new InvalidOperationException("Reader bounds");
        int point = (r.Bottom * 3 / 5 << 16) | (r.Right / 2);
        Post(hwnd, pid, 0x200, 0, point);
        Post(hwnd, pid, 0x201, 1, point);
        Post(hwnd, pid, 0x202, 0, point);
        Thread.Sleep(300);
    }
    public static void Key(IntPtr hwnd, int pid, int key, bool control, bool shift) {
        uint target = Owner(hwnd, pid), current = GetCurrentThreadId();
        GetQueueStatus(0x1FF);
        if (!AttachThreadInput(current, target, true)) throw new InvalidOperationException("Cannot join reader input queue");
        try {
            byte[] saved = new byte[256];
            if (!GetKeyboardState(saved)) throw new InvalidOperationException("Cannot read key state");
            byte[] state = new byte[256];
            if (control) state[0x11] = state[0xa2] = 128;
            if (shift) state[0x10] = state[0xa0] = 128;
            if (!SetKeyboardState(state)) throw new InvalidOperationException("Cannot set key state");
            try {
                int bits = 1 | ((int)MapVirtualKey((uint)key, 0) << 16);
                if (key == 0x23 || key == 0x26 || key == 0x28) bits |= 1 << 24;
                Post(hwnd, pid, 0x100, key, bits);
                Post(hwnd, pid, 0x101, key, bits | (3 << 30));
                Thread.Sleep(150);
            } finally {
                if (!SetKeyboardState(saved)) throw new InvalidOperationException("Cannot restore key state");
            }
        } finally {
            AttachThreadInput(current, target, false);
        }
    }
}
'@
    $window = $process.MainWindowHandle
    $bindings = @{
        settings = 0xbc; 'select-all' = 0x41; save = 0x53; close = 0x57; quit = 0x51; commit = 0x0d
        up = 0x26; down = 0x28; tab = 0x09; enter = 0x0d; escape = 0x1b; end = 0x23
        space = 0x20; '2' = 0x32; '3' = 0x33; '4' = 0x34; note = 0x4e
        u = 0x55; p = 0x50; d = 0x44; a = 0x41; t = 0x54; e = 0x45; s = 0x53
    }
    foreach ($key in $Keys) {
        if ($process.HasExited) { throw 'Reader exited during input' }
        if ($key -eq 'place') {
            [ReaderInput]::Place($window, $process.Id)
        } elseif ($bindings.ContainsKey($key)) {
            $control = $key -in @('settings', 'select-all', 'save', 'close', 'quit', 'commit', 'note')
            [ReaderInput]::Key($window, $process.Id, $bindings[$key], $control, $key -eq 'note')
        } else { throw "Unknown reader key $key" }
    }
}
Write-Output $process.Id
