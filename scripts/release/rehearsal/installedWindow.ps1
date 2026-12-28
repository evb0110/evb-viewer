# Input is restricted to a window of the expected installed binary. Keep the
# uninstall registry and the NSIS install directory on the disposable account.
param([Parameter(Mandatory = $true)][string]$Executable,
      [Parameter(ValueFromRemainingArguments = $true)][string[]]$Keys)
$ErrorActionPreference = 'Stop'
$stable = $env:EVB_INSTALLED_UPDATE_CHECK -eq 'true'
if ($env:RUNNER_ENVIRONMENT -ne 'github-hosted' -or $env:RUNNER_OS -ne 'Windows' -or
    (!$stable -and ($env:EVB_RELEASE_DESKTOP -ne 'rehearsal' -or $env:EVB_RELEASE_DRY_RUN -ne 'true'))) {
    throw 'Expected a disposable Windows rehearsal runner'
}
$name = if ($stable) { 'EVB Viewer' } else { 'evb-viewer-next' }
$reader = @(Get-Process -Name $name -ErrorAction SilentlyContinue |
    Where-Object { $_.Path -eq $Executable -and $_.MainWindowHandle -ne 0 })
if ($reader.Count -gt 1) { throw 'Multiple installed reader windows' }
if (!$reader.Count) { Write-Output 0; exit 0 }
$process = $reader[0]
if ($process.SessionId -ne (Get-Process -Id $PID).SessionId) { throw 'Wrong reader session' }
$click = $null
if ($stable -and $Keys.Count -eq 1 -and $Keys[0].Contains(':')) {
    Add-Type -AssemblyName UIAutomationClient
    Add-Type -AssemblyName UIAutomationTypes
    $verb, $label = $Keys[0] -split ':', 2
    $root = [System.Windows.Automation.AutomationElement]::FromHandle($process.MainWindowHandle)
    # One request brings the whole tree. Asking each element by itself takes many seconds on Windows on ARM.
    $cache = New-Object System.Windows.Automation.CacheRequest
    foreach ($property in 'NameProperty', 'ControlTypeProperty', 'BoundingRectangleProperty') {
        $cache.Add([System.Windows.Automation.AutomationElement]::$property)
    }
    $active = $cache.Activate()
    try {
        $nodes = $root.FindAll([System.Windows.Automation.TreeScope]::Descendants, [System.Windows.Automation.Condition]::TrueCondition)
    } finally { $active.Dispose() }
    if ($verb -eq 'names') {
        foreach ($element in $nodes) { Write-Output ($element.Cached.ControlType.ProgrammaticName + ' ' + $element.Cached.Name) }
        exit 0
    }
    $target = $null
    foreach ($element in $nodes) {
        $text = [string]$element.Cached.Name
        $role = $element.Cached.ControlType.ProgrammaticName
        if ($verb -eq 'see' -and $text.Contains($label)) { $target = $element; break }
        if ($verb -eq 'press' -and $role -eq 'ControlType.Button' -and $text -eq $label) { $target = $element }
        if ($verb -eq 'tab' -and $role -eq 'ControlType.TabItem' -and ($text -eq $label -or $text.StartsWith("$label,"))) { $target = $element }
    }
    if (!$target) { Write-Output 0; exit 0 }
    if ($verb -eq 'see') { Write-Output $process.Id; exit 0 }
    # Tab headers and buttons expose geometry even without a selection pattern.
    $click = $target.Current.BoundingRectangle
    if ($click.IsEmpty -or $click.Width -le 0 -or $click.Height -le 0) { throw 'Empty reader control' }
}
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
    [StructLayout(LayoutKind.Sequential)] struct Point { public int X, Y; }
    [DllImport("user32.dll")] static extern bool ScreenToClient(IntPtr hwnd, ref Point p);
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
        Click(hwnd, pid, r.Right / 2, r.Bottom * 3 / 5, false);
    }
    public static void Click(IntPtr hwnd, int pid, int x, int y, bool screen) {
        Owner(hwnd, pid);
        Point p = new Point { X = x, Y = y };
        Rect r;
        if ((screen && !ScreenToClient(hwnd, ref p)) || !GetClientRect(hwnd, out r) ||
            p.X < 0 || p.Y < 0 || p.X >= r.Right || p.Y >= r.Bottom) throw new InvalidOperationException("Outside reader");
        int point = (p.Y << 16) | p.X;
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
    if ($null -ne $click) {
        $dx = if ($verb -eq 'tab') { [Math]::Min(30.0, $click.Width / 2) } else { $click.Width / 2 }
        [ReaderInput]::Click($window, $process.Id, ($click.Left + $dx), ($click.Top + $click.Height / 2), $true)
        Write-Output $process.Id
        exit 0
    }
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
