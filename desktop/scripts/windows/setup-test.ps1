# Runs real setups on a disposable Windows computer and checks that the files a
# user keeps in the app folder survive: an update, a setup that is killed or cannot
# rename, a new app folder and the removal. Also checks that nothing starts by itself
# for all users, that a setup started by hand is enough after a cut, and that a second
# administrator leaves the version of the first user alone.
# Each part needs a fresh computer, so a fault in one does not hide the others.
param(
    [Parameter(Mandatory)][string]$Setup,
    [Parameter(Mandatory)][string]$Version,
    [Parameter(Mandatory)]
    [ValidateSet('update', 'blocked', 'redirect', 'another-folder', 'failing-uninstaller',
        'second-administrator', 'one-to-all', 'repair-again', 'damaged', 'last-page', 'mcp-proxy', 'second-try', 'all-cut', 'all-open-folder', 'both-scopes', 'records')]
    [string]$Part)
$ErrorActionPreference = 'Stop'
if ($env:RUNNER_ENVIRONMENT -ne 'github-hosted' -or $env:RUNNER_OS -ne 'Windows') { throw 'Expected a disposable Windows runner' }

# As Windows spells it: the path can come with other slashes.
$Setup = (Get-Item -LiteralPath $Setup).FullName
$oldVersion = '0.1.637'
$oldHash = '6b96bb11eb4cb6fbbac4f0c7fb973913916f466e44cba2edcc96e12edf64ffc5'
$id = 'b68c769c-a90b-5bb3-99a0-27aba9c7c4f1'
$uninstall = "Software\Microsoft\Windows\CurrentVersion\Uninstall\$id"
$record = "Software\$id-setup"
$runOnce = 'HKCU:\Software\Microsoft\Windows\CurrentVersion\RunOnce'
$combine = 'HKCU:\Software\Classes\SystemFileAssociations\image\shell\EVBViewer.CombineToPdf\command'
$root = Join-Path $env:RUNNER_TEMP 'evb setup test'
$log = Join-Path $env:TEMP 'EVB Viewer-setup.log'
$app = Join-Path $root 'app'
$first = Join-Path $root 'first'
$second = Join-Path $root 'second'
$third = Join-Path $env:ProgramFiles 'evb setup test\third'
$settings = "HKCU:\Software\$id"
$machine = "HKLM:\$record"
$elsewhere = '"C:\Elsewhere\EVB Viewer.exe" %*'
New-Item -ItemType Directory -Force $root | Out-Null
trap {
    if (Test-Path -LiteralPath $log) { Get-Content -LiteralPath $log -Tail 40 | ForEach-Object { Write-Host "log: $_" } }
    break
}

function Assert($condition, $text) { if (-not $condition) { throw "Failed: $text" } }
function Value($key, $name) { if (Test-Path -LiteralPath $key) { (Get-Item -LiteralPath $key).GetValue($name) } }

# /D must come last and takes no quotes.
function Start-Setup($file, $arguments) { Start-Process -FilePath $file -ArgumentList $arguments -PassThru }
# The launcher starts setup without the shell, by a path as Windows itself resolves it.
# It names the program apart from the command line, which .NET does not.
Add-Type -TypeDefinition @'
using System;
using System.ComponentModel;
using System.Diagnostics;
using System.Runtime.InteropServices;
using System.Text;
public static class Launcher {
    [StructLayout(LayoutKind.Sequential)]
    struct Startup { public int Size; public IntPtr A, B, C; public int D, E, F, G, H, I, J, K; public short L, M; public IntPtr N, O, P, Q; }
    [StructLayout(LayoutKind.Sequential)]
    struct Started { public IntPtr Process, Thread; public int ProcessId, ThreadId; }
    [DllImport("kernel32.dll", CharSet = CharSet.Unicode, SetLastError = true)]
    static extern bool CreateProcessW(string file, StringBuilder line, IntPtr a, IntPtr b, bool inherit, uint flags, IntPtr environment, string folder, ref Startup startup, out Started started);
    [DllImport("kernel32.dll")] static extern bool CloseHandle(IntPtr handle);
    public static Process Start(string file, string arguments) {
        var startup = new Startup { Size = Marshal.SizeOf<Startup>() };
        if (!CreateProcessW(file, new StringBuilder("\"" + file + "\" " + arguments), IntPtr.Zero, IntPtr.Zero, false, 0, IntPtr.Zero, null, ref startup, out var started))
            throw new Win32Exception(Marshal.GetLastWin32Error(), "Windows did not start " + file);
        try {
            var process = Process.GetProcessById(started.ProcessId);
            // Holds the process, so its exit code can be read later.
            _ = process.Handle;
            return process;
        } finally {
            CloseHandle(started.Thread);
            CloseHandle(started.Process);
        }
    }
}
'@
function Start-Launched($file, $arguments) {
    if (-not $file.StartsWith('\\?\')) { $file = $file -match '^\\\\' ? "\\?\UNC$($file.Substring(1))" : "\\?\$file" }
    [Launcher]::Start($file, $arguments)
}
function Invoke-Setup($file, $arguments, $expected = 0) {
    $process = Start-Setup $file $arguments
    $null = $process.Handle
    if (-not $process.WaitForExit(180000)) { $process.Kill($true); throw "Setup did not end: $arguments" }
    Assert ($process.ExitCode -eq $expected) "setup ended with $($process.ExitCode): $arguments"
}

# One file at the top, one in resources, one deeper than the new version has
# folders, and a folder of the user.
$userFiles = 'My notes.txt', 'resources\My scan.pdf', 'resources\evb-engine\win32-x64\mine.txt', 'My folder\resources.pak'
function Add-UserFiles($folder) {
    foreach ($name in $userFiles) {
        $file = Join-Path $folder $name
        New-Item -ItemType Directory -Force (Split-Path $file) | Out-Null
        Set-Content -LiteralPath $file -Value "$name of the user" -Encoding utf8
    }
}
function Assert-UserFiles($folder, $when) {
    foreach ($name in $userFiles) {
        $file = Join-Path $folder $name
        Assert (Test-Path -LiteralPath $file) "$when lost $file"
        Assert ((Get-Content -LiteralPath $file -Raw).Trim() -eq "$name of the user") "$when changed $file"
    }
}
# Every file of the version in a folder with its hash, without those of the user.
function Get-Whole($folder) {
    $files = @{}
    Get-ChildItem -LiteralPath $folder -Recurse -File | ForEach-Object {
        $name = $_.FullName.Substring($folder.Length + 1)
        if ($name -notin $userFiles) { $files[$name] = (Get-FileHash -LiteralPath $_.FullName -Algorithm SHA256).Hash }
    }
    # The old version has 58 files, the new one 7.
    Assert ($files.ContainsKey('EVB Viewer.exe') -and $files.ContainsKey('Uninstall EVB Viewer.exe')) "$folder holds no version"
    $files
}
# After a cut this version is whole, in its place or in a folder set aside.
function Assert-OneWhole($files, $folder, $when) {
    $missing = @()
    foreach ($place in @($folder) + @(Get-Leftovers $folder | Where-Object Name -Match '\.old-' | ForEach-Object FullName)) {
        $lost = @($files.Keys | Where-Object {
                $file = Join-Path $place $_
                -not (Test-Path -LiteralPath $file) -or (Get-FileHash -LiteralPath $file -Algorithm SHA256).Hash -ne $files[$_]
            })
        if ($lost.Count -eq 0) {
            Write-Host "whole ($($files.Count) files) in $(Split-Path $place -Leaf): $when"
            return
        }
        $missing += "$(Split-Path $place -Leaf) lacks $($lost.Count), such as $($lost[0])"
    }
    throw "Failed: $when left no whole app: $($missing -join '; ')"
}
function Get-Leftovers($folder) {
    @(Get-ChildItem -LiteralPath (Split-Path $folder) -Directory |
        Where-Object { $_.Name -match ('^' + [regex]::Escape((Split-Path $folder -Leaf)) + '\.(new|old)-') })
}
function Assert-NoEntry($when) {
    foreach ($key in $runOnce, $runOnce.Replace('HKCU:', 'HKLM:')) {
        foreach ($name in "!$id-setup", "!$id-setup-again", "!$id-setup-all") {
            Assert ($null -eq (Value $key $name)) "$when left $name in $key"
        }
    }
}
# Windows itself runs the entries, as in a session without Explorer. It treats their
# paths as Explorer does at a sign-in: with \\?\ in front the entry goes and nothing starts.
function Invoke-Entry($entry) {
    Start-Process -FilePath "$env:SystemRoot\System32\runonce.exe" -ArgumentList '/AlternateShellStartup'
    $repair = $null
    $watch = [Diagnostics.Stopwatch]::StartNew()
    while (-not $repair -and $watch.Elapsed.TotalSeconds -lt 30) {
        $found = Get-CimInstance Win32_Process -Filter "CommandLine LIKE '%--evb-repair%'" | Select-Object -First 1
        if ($found) { $repair = Get-Process -Id $found.ProcessId -ErrorAction SilentlyContinue }
    }
    Assert $repair "Windows did not start $entry"
    $null = $repair.Handle
    if (-not $repair.WaitForExit(180000)) { $repair.Kill($true); throw "The repair did not end: $entry" }
    Assert ($repair.ExitCode -eq 0) "the repair ended with $($repair.ExitCode): $entry"
}
function Assert-Installed($folder, $when, $hive = 'HKCU:') {
    foreach ($name in 'EVB Viewer.exe', 'evb-engine.exe', 'vcruntime140.dll', 'Uninstall EVB Viewer.exe', 'resources\THIRD-PARTY-NOTICES.txt') {
        Assert (Test-Path -LiteralPath (Join-Path $folder $name)) "$when has no $name"
    }
    foreach ($name in 'ffmpeg.dll', 'locales', 'resources\app.asar') {
        Assert (-not (Test-Path -LiteralPath (Join-Path $folder $name))) "$when kept $name of the old version"
    }
    Assert ((Value "$hive\$uninstall" DisplayVersion) -eq $Version) "$when is not registered as $Version"
    Assert ((Value "$hive\Software\$id" InstallLocation) -eq $folder) "$when is registered in another folder"
    Assert ((Get-Leftovers $folder).Count -eq 0) "$when left a folder behind"
    Assert (-not (Test-Path -LiteralPath "$hive\$record")) "$when left its record"
    Assert-NoEntry $when
}

$old = Join-Path $root 'old-setup.exe'
curl.exe -sSfL --retry 3 -o $old "https://github.com/evb0110/evb-viewer/releases/download/v$oldVersion/EVB-Viewer-$oldVersion-x64-setup.exe"
Assert ($LASTEXITCODE -eq 0) 'download of the old setup'
Assert ((Get-FileHash -LiteralPath $old -Algorithm SHA256).Hash -eq $oldHash) 'the old setup has another hash'

Add-Type -TypeDefinition @'
using System.Runtime.InteropServices;
using System.Threading;
public static class NameTaker {
    [DllImport("kernel32.dll", CharSet = CharSet.Unicode)] static extern bool CreateDirectoryW(string path, System.IntPtr security);
    public static volatile bool Stop, Taken;
    public static void Start(string path) {
        Stop = Taken = false;
        var thread = new Thread(() => {
            while (!Stop) if (CreateDirectoryW(path, System.IntPtr.Zero)) {
                System.IO.File.WriteAllText(path + "\\intruder.txt", "not ours");
                Taken = true;
                return;
            }
        });
        thread.IsBackground = true;
        thread.Start();
    }
}
'@

Add-Type -TypeDefinition @'
using System;
using System.Runtime.InteropServices;
public static class ShellRights {
    [DllImport("user32.dll")] static extern IntPtr GetShellWindow();
    [DllImport("user32.dll")] static extern uint GetWindowThreadProcessId(IntPtr window, out uint process);
    [DllImport("kernel32.dll")] static extern IntPtr OpenProcess(uint access, bool inherit, uint process);
    [DllImport("advapi32.dll")] static extern bool OpenProcessToken(IntPtr process, uint access, out IntPtr token);
    [DllImport("advapi32.dll")] static extern bool GetTokenInformation(IntPtr token, int kind, out int value, int size, out int needed);
    // The handles stay open until this process ends.
    public static string Read() {
        uint id; IntPtr token; int elevated, needed;
        if (GetWindowThreadProcessId(GetShellWindow(), out id) == 0) return "no desktop";
        if (!OpenProcessToken(OpenProcess(0x1000, false, id), 8, out token)) return "unknown";
        if (!GetTokenInformation(token, 20, out elevated, 4, out needed)) return "unknown";
        return elevated == 0 ? "user" : "administrator";
    }
}
'@

Add-Type -TypeDefinition @'
using System.IO;
using System.Threading;
// A virus scanner that takes a file as soon as it is there. It can hold another
// file beside it, so that the folder cannot be renamed.
public static class Scanner {
    public static volatile bool Stop, Taken, Held;
    static Thread thread;
    // Waits until this version is registered for the user, if a key is given.
    // PowerShell passes $null as "".
    public static void Start(string file, string hold, string key, string version) {
        Stop = Taken = Held = false;
        thread = new Thread(() => {
            FileStream held = null;
            while (!Stop && key != "" &&
                Microsoft.Win32.Registry.GetValue("HKEY_CURRENT_USER\\" + key, "DisplayVersion", null) as string != version) { }
            while (!Stop) {
                if (!File.Exists(file)) continue;
                try {
                    if (hold != "" && held == null) {
                        held = File.Open(hold, FileMode.Open, FileAccess.Read, FileShare.ReadWrite);
                        Held = true;
                    }
                    File.Delete(file);
                    Taken = true;
                } catch (IOException) { } catch (System.UnauthorizedAccessException) { }
            }
            if (held != null) held.Dispose();
        });
        thread.IsBackground = true;
        thread.Start();
    }
    public static void End() { Stop = true; thread.Join(); }
}
'@

Add-Type -TypeDefinition @'
using System;
using System.Diagnostics;
using System.Threading;
// Another program that keeps a proxy running, and starts it again after a pause in
// milliseconds, or at once.
// While setup replaces the app, there is nothing to start.
public static class Client {
    // Beside: a proxy ran from the new version before setup cleared the old one.
    public static volatile bool Stop, Running, Beside;
    public static volatile int Starts;
    static Process proxy;
    static Thread thread;
    public static void Start(string file, string argument, int pause) {
        Stop = Running = Beside = false;
        Starts = 0;
        var folder = System.IO.Path.GetDirectoryName(file);
        thread = new Thread(() => {
            while (!Stop) try {
                if (Starts > 0) Thread.Sleep(pause);
                var start = new ProcessStartInfo(file, argument) { UseShellExecute = false, RedirectStandardInput = true };
                start.Environment["ELECTRON_RUN_AS_NODE"] = "1";
                start.Environment["EVB_MCP_URL"] = "http://127.0.0.1:9/mcp";
                start.Environment["EVB_MCP_TOKEN"] = "none";
                proxy = Process.Start(start);
                Starts++;
                Running = true;
                if (System.IO.Directory.GetDirectories(System.IO.Path.GetDirectoryName(folder),
                    System.IO.Path.GetFileName(folder) + ".old-*").Length > 0) Beside = true;
                proxy.WaitForExit();
                Running = false;
            } catch (System.ComponentModel.Win32Exception) { }
        });
        thread.IsBackground = true;
        thread.Start();
    }
    public static void End() {
        Stop = true;
        while (!thread.Join(100)) try { proxy.Kill(); } catch (InvalidOperationException) { }
    }
}
'@

Add-Type -TypeDefinition @'
using System.Diagnostics;
using System.Threading;
using Microsoft.Win32;
// Looks at setup as the app does. The app that setup starts must not find the record,
// and one that is opened earlier must see by the name of the mutex that setup runs.
public static class Watcher {
    public static volatile bool Stop, Recorded, Unnamed, Started, Early;
    static Thread thread;
    static bool Folder(string root, string record) { return Registry.GetValue(root + "\\" + record, "Folder", null) != null; }
    public static void Start(string root, string id) {
        Stop = Recorded = Unnamed = Started = Early = false;
        var record = "Software\\" + id + "-setup";
        thread = new Thread(() => {
            while (!Stop) {
                var apps = Process.GetProcessesByName("EVB Viewer");
                var there = Folder(root, record);
                if (apps.Length > 0) { Started = true; if (there) Early = true; }
                foreach (var app in apps) app.Dispose();
                if (!there) continue;
                Recorded = true;
                Mutex mutex;
                if (Mutex.TryOpenExisting(id, out mutex)) mutex.Dispose();
                // It can have ended meanwhile.
                else if (Folder(root, record)) Unnamed = true;
            }
        });
        thread.IsBackground = true;
        thread.Start();
    }
    public static void End() { Stop = true; thread.Join(); }
}
'@

# A silent setup that starts the app when it has finished.
function Invoke-StartingSetup($scope, $root, $when) {
    [Watcher]::Start($root, $id)
    Invoke-Setup $Setup "--updated --force-run /S $scope"
    $watch = [Diagnostics.Stopwatch]::StartNew()
    while (-not [Watcher]::Started -and $watch.Elapsed.TotalSeconds -lt 60) { Start-Sleep -Milliseconds 100 }
    [Watcher]::End()
    Get-Process -Name 'EVB Viewer', 'evb-engine' -ErrorAction SilentlyContinue | ForEach-Object { $_.Kill(); $_.WaitForExit() }
    Assert ([Watcher]::Recorded) "$when was not seen at work"
    Assert (-not [Watcher]::Unnamed) "$when worked without its name"
    Assert ([Watcher]::Started) "$when did not start the app"
    Assert (-not [Watcher]::Early) "$when started the app before it had finished"
    Write-Host "ok: $when starts the app last"
}

$person = [Security.Principal.WindowsIdentity]::GetCurrent().User.Value

# Only from the new version: the old uninstaller deletes the files of the user.
function Reset-Old {
    Assert (Test-Path -LiteralPath (Join-Path $app 'evb-engine.exe')) 'the new version is not in place before the next step'
    Invoke-Setup (Join-Path $app 'Uninstall EVB Viewer.exe') "/S /currentuser _?=$app"
    Assert-UserFiles $app 'The removal before the next step'
    # Windows can hold a program for a moment after it has ended.
    for ($try = 1; Test-Path -LiteralPath $app; $try++) {
        Remove-Item -LiteralPath $app -Recurse -Force -ErrorAction ($try -lt 10 ? 'SilentlyContinue' : 'Stop')
        if (Test-Path -LiteralPath $app) { Start-Sleep -Seconds 1 }
    }
    Invoke-Setup $old "/S /currentuser /D=$app"
    Add-UserFiles $app
}

# Kills a setup once a folder of this kind is there. The version that was installed
# before, in this or another folder, must still be whole.
function Stop-Setup($arguments, $folder, $kind, $installed = $folder) {
    $whole = Get-Whole $installed
    $process = Start-Launched $Setup $arguments
    $parent, $filter = (Split-Path $folder), "$(Split-Path $folder -Leaf).$kind-*"
    $watch = [Diagnostics.Stopwatch]::StartNew()
    $seen = $false
    while (-not $seen -and -not $process.HasExited -and $watch.Elapsed.TotalSeconds -lt 120) {
        $seen = [IO.Directory]::Exists($parent) -and [IO.Directory]::GetDirectories($parent, $filter).Length -gt 0
    }
    $process.Kill($true)
    $process.WaitForExit()
    Assert $seen "setup never made $filter"
    Assert-OneWhole $whole $installed "a cut when $filter appeared"
}

# Holds a program as Windows does while it runs: it can be read, not deleted, and
# its folder cannot be renamed.
function Lock-Program($folder) { [IO.File]::Open((Join-Path $folder 'EVB Viewer.exe'), 'Open', 'Read', 'Read') }
Add-Type -TypeDefinition @'
using System;
using System.Collections.Generic;
using System.Runtime.InteropServices;
using System.Text;
public static class Windows {
    public delegate bool Each(IntPtr window, IntPtr data);
    public struct Rect { public int Left, Top, Right, Bottom; }
    [DllImport("user32.dll")] static extern bool EnumChildWindows(IntPtr parent, Each each, IntPtr data);
    [DllImport("user32.dll", CharSet = CharSet.Unicode)] static extern IntPtr SendMessageW(IntPtr window, uint message, IntPtr size, StringBuilder text);
    [DllImport("user32.dll")] static extern bool IsWindowVisible(IntPtr window);
    [DllImport("user32.dll")] public static extern IntPtr GetDlgItem(IntPtr dialog, int id);
    [DllImport("user32.dll")] public static extern bool IsWindowEnabled(IntPtr window);
    [DllImport("user32.dll")] public static extern bool PostMessageW(IntPtr window, uint message, IntPtr first, IntPtr second);
    [DllImport("user32.dll")] public static extern bool GetWindowRect(IntPtr window, out Rect rect);
    [DllImport("user32.dll")] public static extern bool PrintWindow(IntPtr window, IntPtr canvas, uint flags);
    // The visible texts of a window with their handles.
    public static Dictionary<IntPtr, string> Texts(IntPtr parent) {
        var texts = new Dictionary<IntPtr, string>();
        EnumChildWindows(parent, (window, data) => {
            var text = new StringBuilder(1024);
            SendMessageW(window, 13, (IntPtr)text.Capacity, text);
            if (IsWindowVisible(window) && text.Length > 0) texts[window] = text.ToString();
            return true;
        }, IntPtr.Zero);
        return texts;
    }
}
'@

# The workflow keeps these pictures.
function Save-Window($window, $name) {
    Add-Type -AssemblyName System.Drawing
    $rect = [Windows+Rect]::new()
    Assert ([Windows]::GetWindowRect($window, [ref]$rect)) "the window for $name is gone"
    $bitmap = [Drawing.Bitmap]::new($rect.Right - $rect.Left, $rect.Bottom - $rect.Top)
    $graphics = [Drawing.Graphics]::FromImage($bitmap)
    $canvas = $graphics.GetHdc()
    $null = [Windows]::PrintWindow($window, $canvas, 2)
    $graphics.ReleaseHdc($canvas)
    $folder = Join-Path $env:RUNNER_TEMP 'setup-pictures'
    New-Item -ItemType Directory -Force $folder | Out-Null
    $bitmap.Save((Join-Path $folder "$name.png"))
    $graphics.Dispose()
    $bitmap.Dispose()
}

# Clicks through a visible setup up to the page with this text, and ends it there.
function Invoke-VisibleSetup($arguments, $text, $picture, $button = 1, $expected = 0) {
    $process = Start-Setup $Setup $arguments
    $null = $process.Handle
    $watch = [Diagnostics.Stopwatch]::StartNew()
    $found = $null
    $before = ''
    while (-not $found -and -not $process.HasExited -and $watch.Elapsed.TotalSeconds -lt 180) {
        Start-Sleep -Milliseconds 500
        $process.Refresh()
        $window = $process.MainWindowHandle
        if ($window -eq 0) { continue }
        $texts = [Windows]::Texts($window)
        $found = $texts.Values | Where-Object { $_.Contains($text) } | Select-Object -First 1
        # A page can still be without its texts, while the button already works.
        $now = $texts.Values -join ' | '
        if (-not $found -and $now -ne $before) { $before = $now; continue }
        # The last page has a checkbox to start the app. Its button would end setup.
        $last = $texts.Values | Where-Object { $_ -match '^&?Run EVB Viewer' }
        if ($last -and -not $found) { break }
        $next = [Windows]::GetDlgItem($window, 1)
        if (-not $found -and $next -ne 0 -and [Windows]::IsWindowEnabled($next)) {
            $null = [Windows]::PostMessageW($window, 0x111, [IntPtr]1, $next)
        }
    }
    if (-not $process.HasExited) {
        Start-Sleep -Seconds 1
        Save-Window $process.MainWindowHandle $picture
    }
    if (-not $found) {
        if (-not $process.HasExited) { $process.Kill($true) }
        throw "setup never showed: $text. It showed: $($texts.Values -join ' | ')"
    }
    foreach ($entry in $texts.GetEnumerator()) {
        if ($entry.Value -match '^&?Run EVB Viewer') { $null = [Windows]::PostMessageW($entry.Key, 0xF1, [IntPtr]0, [IntPtr]0) }
    }
    $null = [Windows]::PostMessageW($window, 0x111, [IntPtr]$button, [Windows]::GetDlgItem($window, $button))
    if (-not $process.WaitForExit(30000)) { $process.Kill($true); throw 'the last page did not close' }
    Assert ($process.ExitCode -eq $expected) "the visible setup ended with $($process.ExitCode)"
    $found
}

# A silent repair that no other follows must say so. Closes its window.
function Invoke-LastRepair($file, $arguments, $expected = 32) {
    $process = Start-Setup $file $arguments
    $null = $process.Handle
    $watch = [Diagnostics.Stopwatch]::StartNew()
    $seen = $false
    while (-not $process.HasExited -and $watch.Elapsed.TotalSeconds -lt 120) {
        $process.Refresh()
        if ($process.MainWindowHandle -ne 0) {
            if (-not $seen) {
                $texts = [Windows]::Texts($process.MainWindowHandle).Values -join ' | '
                Write-Host "window of the last repair: $texts"
                Assert ($texts.Contains($file)) 'the last repair does not name its setup'
                Save-Window $process.MainWindowHandle 'last-repair'
            }
            $seen = $true
            $null = $process.CloseMainWindow()
        }
        Start-Sleep -Milliseconds 500
    }
    if (-not $process.HasExited) { $process.Kill($true); throw 'the last repair did not end' }
    Assert $seen 'the last repair said nothing'
    Assert ($process.ExitCode -eq $expected) "the last repair ended with $($process.ExitCode)"
}

# A silent setup that leaves no proven version has ended, and its notice is a process
# of its own. Closes it.
function Close-Notice($when, $picture) {
    $watch = [Diagnostics.Stopwatch]::StartNew()
    $notice = $null
    while (-not $notice -and $watch.Elapsed.TotalSeconds -lt 30) {
        Start-Sleep -Milliseconds 500
        $notice = Get-Process | Where-Object { $_.Path -eq $Setup -and $_.MainWindowHandle -ne 0 } | Select-Object -First 1
    }
    if (-not $notice) {
        Get-Process | Where-Object { $_.MainWindowHandle -ne 0 -or $_.Path -like '*setup*' } |
            ForEach-Object { Write-Host "process: $($_.Path) window: $($_.MainWindowHandle) $($_.MainWindowTitle)" }
    }
    Assert $notice "$when gave no notice"
    $texts = [Windows]::Texts($notice.MainWindowHandle).Values -join ' | '
    Assert ($texts.Contains('could not be completed') -and $texts.Contains($Setup)) "$when says: $texts"
    Save-Window $notice.MainWindowHandle $picture
    $null = $notice.CloseMainWindow()
    if (-not $notice.WaitForExit(10000)) { $notice.Kill(); throw "the notice of $when did not close" }
}

# On the hosted computer Set-Acl reports that such a key does not exist.
function Edit-Rights($path, $change, $hive = 'CurrentUser') {
    $deny = [Security.AccessControl.RegistryAccessRule]::new(
        [Security.Principal.WindowsIdentity]::GetCurrent().User, 'SetValue', 'Deny')
    $key = [Microsoft.Win32.Registry]::$hive.OpenSubKey($path,
        [Microsoft.Win32.RegistryKeyPermissionCheck]::ReadWriteSubTree,
        [Security.AccessControl.RegistryRights]'ReadPermissions, ChangePermissions')
    Assert $key "there is no key $path"
    $acl = $key.GetAccessControl('Access')
    $null = $acl.$change($deny)
    $key.SetAccessControl($acl)
    $key.Close()
}
function Get-Names($folder) { @(Get-ChildItem -LiteralPath $folder -Recurse -File | ForEach-Object FullName) }

# Another folder: the uninstaller of the old version must not reach these files.
function Test-AnotherFolder {
    Invoke-Setup $Setup "/S /currentuser /D=$second"
    Assert-Installed $second 'Setup in another folder'
    Assert-UserFiles $first 'Setup in another folder'
    Assert ((Get-Leftovers $first).Count -eq 0) 'setup in another folder left a folder behind'
    $left = @(Get-ChildItem -LiteralPath $first -Recurse -File | ForEach-Object { $_.FullName.Substring($first.Length + 1) })
    Assert (-not (Compare-Object $left $userFiles)) "setup in another folder left: $($left -join ', ')"
    # The new version is registered once, and nothing leads to the old one.
    $roots = 'HKCU:\Software', 'HKLM:\Software', 'HKLM:\Software\WOW6432Node'
    $entries = @($roots | ForEach-Object { Get-ChildItem "$_\Microsoft\Windows\CurrentVersion\Uninstall" -ErrorAction SilentlyContinue } |
        Where-Object { "$($_.GetValue('DisplayName'))" -like 'EVB Viewer*' })
    Assert ($entries.Count -eq 1) "setup in another folder left $($entries.Count) entries"
    foreach ($name in $entries[0].GetValueNames()) {
        Assert (-not "$($entries[0].GetValue($name))".Contains("$first\")) "setup in another folder left the old folder in $name"
    }
    Assert ($entries[0].GetValue('UninstallString').Contains("$second\Uninstall EVB Viewer.exe")) 'setup in another folder registered no uninstaller'
    Assert ((Value $combine '').Contains("$second\EVB Viewer.exe")) 'setup in another folder left the old Combine command'
    foreach ($menu in 'Desktop', 'Programs') {
        $link = Join-Path ([Environment]::GetFolderPath($menu)) 'EVB Viewer.lnk'
        Assert (Test-Path -LiteralPath $link) "setup in another folder left no shortcut: $menu"
        $target = (New-Object -ComObject WScript.Shell).CreateShortcut($link).TargetPath
        Assert ($target -eq (Join-Path $second 'EVB Viewer.exe')) "setup in another folder left a shortcut to $target"
    }
    Write-Host 'ok: another folder'
}

# The old version is back in $app, where $whole and $oldSize were taken from it.
function Assert-Old($when) {
    foreach ($name in 'EVB Viewer.exe', 'ffmpeg.dll', 'resources\app.asar', 'Uninstall EVB Viewer.exe') {
        Assert (Test-Path -LiteralPath (Join-Path $app $name)) "$when has no $name of the old version"
    }
    Assert (-not (Test-Path -LiteralPath (Join-Path $app 'evb-engine.exe'))) "$when kept the new version"
    Assert-OneWhole $whole $app $when
    Assert-UserFiles $app $when
    Assert ((Value "HKCU:\$uninstall" DisplayVersion) -eq $oldVersion) "$when is not registered as $oldVersion"
    Assert ((Value "HKCU:\$uninstall" DisplayName) -eq "EVB Viewer $oldVersion") "$when is not named as $oldVersion"
    Assert ((Value "HKCU:\$uninstall" EstimatedSize) -eq $oldSize) "$when has the size of another version"
    Assert ((Value "HKCU:\Software\$id" InstallLocation) -eq $app) "$when is registered in another folder"
    $link = Join-Path ([Environment]::GetFolderPath('Desktop')) 'EVB Viewer.lnk'
    $target = (New-Object -ComObject WScript.Shell).CreateShortcut($link).TargetPath
    Assert ($target -eq (Join-Path $app 'EVB Viewer.exe')) "$when has a shortcut to $target"
    Assert ((Get-Leftovers $app).Count -eq 0) "$when left a folder behind"
    Assert (-not (Test-Path -LiteralPath "HKCU:\$record")) "$when left its record"
    Assert-NoEntry $when
}
function Start-Other {
    $other = Join-Path $root 'other'
    New-Item -ItemType Directory -Force $other | Out-Null
    Copy-Item -Force -LiteralPath (Get-Command node.exe).Source (Join-Path $other 'EVB Viewer.exe')
    Start-Process -FilePath (Join-Path $other 'EVB Viewer.exe') -ArgumentList '-e "setTimeout(()=>{},170000)"' -PassThru
}

# Explorer starts the part that removes the version of the user. With the rights of
# an administrator, as on a computer without UAC, that version must stay whole.
function Test-OneToAll($arguments) {
    $shell = [ShellRights]::Read()
    Write-Host "rights of the desktop: $shell"
    Assert ($shell -ne 'unknown') 'the rights of the desktop could not be read'
    Invoke-Setup $Setup $arguments
    Assert-UserFiles $second 'Setup for all users'
    if ($shell -ne 'user') {
        foreach ($name in 'EVB Viewer.exe', 'evb-engine.exe', 'Uninstall EVB Viewer.exe') {
            Assert (Test-Path -LiteralPath (Join-Path $second $name)) "setup with the rights of an administrator removed $name of the user"
        }
        Assert ((Value "HKCU:\Software\$id" InstallLocation) -eq $second) 'setup with the rights of an administrator changed the entries of the user'
        Assert ((Value $machine User) -eq $person) 'setup for all users forgot the version that stays'
        Write-Host 'ok: the version of the user stays without the rights of an ordinary user'
        # The user removes it, and the next setup for all users has nothing left to do.
        Invoke-Setup (Join-Path $second 'Uninstall EVB Viewer.exe') "/S /currentuser _?=$second"
        Invoke-Setup $Setup '--updated /S /allusers'
        Assert-UserFiles $second 'The removal by the user'
    }
    Assert (-not (Test-Path -LiteralPath "HKCU:\$uninstall")) 'the version of the user is still registered'
    Assert (-not (Test-Path -LiteralPath (Join-Path $second 'EVB Viewer.exe'))) 'the version of the user is still there'
    Assert (-not (Test-Path -LiteralPath $combine)) 'the Combine command of the removed version is still there'
    Assert-Installed $third 'Setup for all users' 'HKLM:'
    Write-Host 'ok: one user to all users'
}

switch ($Part) {
    'update' {
        Invoke-Setup $old "/S /currentuser /D=$app"
        Assert (Test-Path -LiteralPath (Join-Path $app 'ffmpeg.dll')) 'the old version is not in place'
        Add-UserFiles $app
        Invoke-StartingSetup '/currentuser' 'HKEY_CURRENT_USER' 'the update'
        Assert-Installed $app 'The update'
        Assert-UserFiles $app 'The update'
        Write-Host "ok: update from $oldVersion"

        # Killed when the new folder, the repair entry and the moved old folder appear.
        # The first and the last start from the old version. The setup lies on a drive, in
        # a share, or so deep that Windows can start it at a sign-in only by its short name:
        # the path has 240 characters, and the entry with its arguments has no room for it.
        # Any deeper, a setup ends at once on Windows Server, whatever it is asked to do.
        fsutil.exe 8dot3name set $root.Substring(0, 2) 0 | Out-Null
        $deep = "$root\$('deep' * 25)\"
        $deep += "$('d' * (240 - $deep.Length - '\setup.exe'.Length))\setup.exe"
        Assert ($deep.Length -eq 240) "the deep path has $($deep.Length) characters"
        New-Item -ItemType Directory -Force (Split-Path $deep) | Out-Null
        Copy-Item -LiteralPath $Setup $deep
        $share = "\\localhost\$($Setup.Replace(':', '$'))"
        foreach ($case in ('new folder', $Setup), ('entry', $share), ('entry', $deep), ('old folder', $Setup)) {
            $moment, $path = $case
            if ($moment -ne 'entry') {
                Reset-Old
            }
            $whole = Get-Whole $app
            $process = Start-Launched $path '--updated /S /currentuser'
            $watch = [Diagnostics.Stopwatch]::StartNew()
            $seen = $false
            while (-not $seen -and -not $process.HasExited -and $watch.Elapsed.TotalSeconds -lt 120) {
                $seen = switch ($moment) {
                    'new folder' { [IO.Directory]::GetDirectories($root, 'app.new-*').Length -gt 0 }
                    'entry' { $null -ne [Microsoft.Win32.Registry]::GetValue('HKEY_CURRENT_USER\Software\Microsoft\Windows\CurrentVersion\RunOnce', "!$id-setup", $null) }
                    'old folder' { [IO.Directory]::GetDirectories($root, 'app.old-*').Length -gt 0 }
                }
            }
            Assert $seen "setup never reached: $moment"
            $process.Kill($true)
            $process.WaitForExit()

            Assert-OneWhole $whole $app "a kill at '$moment'"
            $aside = @(Get-Leftovers $app | Where-Object Name -Match '\.old-')
            foreach ($name in $userFiles) {
                $kept = @($app) + @($aside.FullName) | Where-Object { $_ -and (Test-Path -LiteralPath (Join-Path $_ $name)) }
                Assert ($kept.Count -gt 0) "a kill at '$moment' lost $name"
            }
            Write-Host "killed at '$moment': $((Get-ChildItem -LiteralPath $root -Directory).Name -join ', ')"

            # What Windows does at the next sign-in. Without the entry the user updates again.
            $entry = Value $runOnce "!$id-setup"
            if ($entry) {
                Write-Host "entry: $entry"
                Assert ($entry.Length -lt 260 -and $entry -match '^"([A-Z]:|\\\\localhost)\\[^?"]+" --evb-repair ') "unexpected repair entry $entry"
                Assert ($path -ne $deep -or $entry -match '~\d') "the entry for a deep setup has no short name: $entry"
                Invoke-Entry $entry
            } else {
                Assert ($moment -eq 'new folder') "no repair entry at '$moment'"
                Invoke-Setup $Setup '--updated /S /currentuser'
            }
            Assert-Installed $app "The setup after a kill at '$moment'"
            Assert-UserFiles $app "The setup after a kill at '$moment'"
            Write-Host "ok: killed at '$moment'"
        }
    }

    'blocked' {
        # Neither the new nor the old folder can take the place of the app: a file of the
        # new one is held open, and somebody else takes the name at the moment it is free.
        Invoke-Setup $old "/S /currentuser /D=$app"
        Add-UserFiles $app
        $whole = Get-Whole $app
        $process = Start-Setup $Setup '--updated /S /currentuser'
        $null = $process.Handle
        $held = $null
        $watch = [Diagnostics.Stopwatch]::StartNew()
        while (-not $held -and -not $process.HasExited -and $watch.Elapsed.TotalSeconds -lt 120) {
            foreach ($stage in [IO.Directory]::GetDirectories($root, 'app.new-*')) {
                try { $held = [IO.File]::Open("$stage\evb-engine.exe", 'Open', 'Read', 'ReadWrite') } catch { }
            }
        }
        Assert $held 'no file of the new folder could be held'
        [NameTaker]::Start($app)
        if (-not $process.WaitForExit(120000)) { $process.Kill($true); throw 'setup with a blocked folder did not end' }
        [NameTaker]::Stop = $true
        $held.Dispose()
        Assert ([NameTaker]::Taken) 'the name of the app was never free'
        Assert ($process.ExitCode -eq 32) "setup with a blocked folder ended with $($process.ExitCode)"
        Assert-OneWhole $whole $app 'a setup with a blocked folder'
        Close-Notice 'A setup with a blocked folder' 'notice-blocked'
        $aside = Value "HKCU:\$record" Aside
        Assert ((Value "HKCU:\$record" Folder) -eq $app) 'setup forgot a replacement that has no complete app'
        Assert ($aside -and (Value "HKCU:\$record\Folders" $aside) -eq $app) 'setup forgot the old folder'
        foreach ($name in 'EVB Viewer.exe', 'ffmpeg.dll', 'resources\app.asar') {
            Assert (Test-Path -LiteralPath (Join-Path $aside $name)) "the old folder lost $name"
        }
        Assert-UserFiles $aside 'A blocked setup'
        $entry = Value $runOnce "!$id-setup"
        Assert ($entry -match '^"(.+?)" (.+)$') "unexpected repair entry $entry"
        Invoke-Setup $Matches[1] $Matches[2]
        Remove-ItemProperty -LiteralPath $runOnce -Name "!$id-setup" -ErrorAction SilentlyContinue
        Assert-Installed $app 'The repair of a blocked setup'
        Assert-UserFiles $app 'The repair of a blocked setup'
        Assert (Test-Path -LiteralPath "$app\intruder.txt") 'the repair deleted a file of somebody else'
        Remove-Item -LiteralPath "$app\intruder.txt"
        Write-Host 'ok: neither folder could take the place of the app'

        # An older folder that could not be cleared: its record outlives the new one, and
        # a user file whose name is taken stays there.
        $stuck = "$app.old-0000BEEF"
        New-Item -ItemType Directory -Force "$stuck\resources" | Out-Null
        Set-Content -LiteralPath "$stuck\My notes.txt" -Value 'the older notes'
        Set-Content -LiteralPath "$stuck\resources\Older scan.pdf" -Value 'the older scan'
        Set-Content -LiteralPath "$stuck\ffmpeg.dll" -Value 'shipped'
        New-Item -Force "HKCU:\$record\Folders" | Out-Null
        Set-ItemProperty -LiteralPath "HKCU:\$record\Folders" -Name $stuck -Value $app
        # The app runs in it: nothing goes, not even a user file.
        Set-Content -LiteralPath "$stuck\EVB Viewer.exe" -Value 'shipped'
        $before = Get-Names $stuck
        $running = Lock-Program $stuck
        Invoke-Setup $Setup '--updated /S /currentuser'
        $running.Dispose()
        Assert (-not (Compare-Object $before (Get-Names $stuck))) 'setup took files from an app that runs'
        Assert ((Value "HKCU:\$record\Folders" $stuck) -eq $app) 'the folder of an app that runs lost its record'
        Invoke-Setup $Setup '--updated /S /currentuser'
        Assert-UserFiles $app 'An update beside an older folder'
        Assert ((Get-Content -LiteralPath "$stuck\My notes.txt") -eq 'the older notes') 'the older notes are gone'
        Assert ((Get-Content -LiteralPath "$app\resources\Older scan.pdf") -eq 'the older scan') 'the older scan did not return'
        Assert (-not (Test-Path -LiteralPath "$stuck\ffmpeg.dll")) 'a shipped file stayed in the older folder'
        Assert ((Value "HKCU:\$record\Folders" $stuck) -eq $app) 'the older folder lost its record'
        Assert ((Get-Content -LiteralPath $log -Raw).Contains($stuck)) 'the older folder is not in the log'
        Remove-Item -LiteralPath $stuck -Recurse -Force

        # A recorded folder that is now a link: nothing behind it goes. And a program
        # that is neither a file nor surely gone keeps the whole folder.
        $behind = Join-Path $root 'behind'
        New-Item -ItemType Directory -Force $behind, $stuck | Out-Null
        foreach ($name in 'EVB Viewer.exe', 'ffmpeg.dll') { Set-Content -LiteralPath "$behind\$name" -Value 'not ours' }
        Set-Content -LiteralPath "$stuck\ffmpeg.dll" -Value 'shipped'
        $link = "$app.old-0000CAFE"
        New-Item -ItemType Junction -Path $link -Target $behind | Out-Null
        New-Item -ItemType Junction -Path "$stuck\EVB Viewer.exe" -Target $behind | Out-Null
        New-Item -Force "HKCU:\$record\Folders" | Out-Null
        foreach ($folder in $link, $stuck) { Set-ItemProperty -LiteralPath "HKCU:\$record\Folders" -Name $folder -Value $app }
        Invoke-Setup $Setup '--updated /S /currentuser'
        foreach ($name in 'EVB Viewer.exe', 'ffmpeg.dll') { Assert (Test-Path -LiteralPath "$behind\$name") "setup deleted $name through a link" }
        Assert (Test-Path -LiteralPath "$stuck\ffmpeg.dll") 'setup took files beside a program that is not surely gone'
        foreach ($folder in $link, $stuck) { Assert ((Value "HKCU:\$record\Folders" $folder) -eq $app) "$folder lost its record" }
        # This removes the links and not what they lead to.
        [IO.Directory]::Delete("$stuck\EVB Viewer.exe")
        [IO.Directory]::Delete($link)
        Remove-Item -LiteralPath $stuck -Recurse -Force
        Invoke-Setup $Setup '--updated /S /currentuser'
        Assert-Installed $app 'The update after the older folder is gone'
        Write-Host 'ok: older folder'

        # The removal leaves the files of the user and nothing else.
        Invoke-Setup (Join-Path $app 'Uninstall EVB Viewer.exe') "/S /currentuser _?=$app"
        Assert-UserFiles $app 'The removal'
        # With _?= the uninstaller runs in its own folder and cannot delete itself.
        Remove-Item -LiteralPath (Join-Path $app 'Uninstall EVB Viewer.exe') -ErrorAction SilentlyContinue
        $left = @(Get-ChildItem -LiteralPath $app -Recurse -File | ForEach-Object { $_.FullName.Substring($app.Length + 1) })
        $expected = @($userFiles) + 'resources\Older scan.pdf'
        Assert (-not (Compare-Object $left $expected)) "the removal left: $($left -join ', ')"
        Assert (-not (Test-Path -LiteralPath "HKCU:\$uninstall")) 'the removal left its entry'
        Write-Host 'ok: removal'
    }

    'redirect' {
        Invoke-Setup $old "/S /currentuser /D=$first"
        Add-UserFiles $first

        # The registered folder cannot be changed, so the old uninstaller would delete the
        # real one. It must not run, and the old version stays complete.
        Edit-Rights "Software\$id" 'AddAccessRule'
        Invoke-Setup $Setup "/S /currentuser /D=$second"
        Assert ((Value $settings InstallLocation) -eq $first) 'the test did not protect the registered folder'
        foreach ($name in 'EVB Viewer.exe', 'ffmpeg.dll', 'resources\app.asar', 'Uninstall EVB Viewer.exe') {
            Assert (Test-Path -LiteralPath (Join-Path $first $name)) "setup without a redirected uninstaller lost $name"
        }
        Assert-UserFiles $first 'Setup without a redirected uninstaller'
        Edit-Rights "Software\$id" 'RemoveAccessRule'
        Write-Host 'ok: the uninstaller could not be redirected'

        Test-AnotherFolder
    }

    'another-folder' {
        Invoke-Setup $old "/S /currentuser /D=$first"
        Add-UserFiles $first
        $names = Get-Names $first
        $whole = Get-Whole $first
        $oldSize = Value "HKCU:\$uninstall" EstimatedSize

        # A scanner takes a file of the new version once that is registered, so the last
        # check fails. The old version is whole, registered, and starts.
        [Scanner]::Start((Join-Path $second 'evb-engine.exe'), '', $uninstall, $Version)
        Invoke-Setup $Setup "/S /currentuser /D=$second" 2
        [Scanner]::End()
        Assert ([Scanner]::Taken) 'no file of the version in the other folder was taken'
        $when = 'A damaged version in another folder'
        Assert (-not (Compare-Object $names (Get-Names $first))) "$when changed the old one"
        Assert-OneWhole $whole $first $when
        Assert-UserFiles $first $when
        Assert ((Value $settings InstallLocation) -eq $first) "$when stayed registered"
        Assert ((Value "HKCU:\$uninstall" DisplayVersion) -eq $oldVersion) "$when left its number"
        Assert ((Value "HKCU:\$uninstall" DisplayName) -eq "EVB Viewer $oldVersion") "$when left its name"
        Assert ((Value "HKCU:\$uninstall" EstimatedSize) -eq $oldSize) "$when left its size"
        Assert ((Value "HKCU:\$uninstall" UninstallString).Contains("$first\Uninstall EVB Viewer.exe")) "$when left its uninstaller"
        Assert ((Value $combine '').Contains("$first\EVB Viewer.exe")) "$when left its Combine command"
        foreach ($menu in 'Desktop', 'Programs') {
            $link = Join-Path ([Environment]::GetFolderPath($menu)) 'EVB Viewer.lnk'
            Assert (Test-Path -LiteralPath $link) "$when left no shortcut: $menu"
            $target = (New-Object -ComObject WScript.Shell).CreateShortcut($link).TargetPath
            Assert ($target -eq (Join-Path $first 'EVB Viewer.exe')) "$when left a shortcut to $target"
            $start = (New-Object -ComObject WScript.Shell).CreateShortcut($link).WorkingDirectory
            Assert ($start -eq $first) "$when left a shortcut that starts in $start"
        }
        Assert (-not (Test-Path -LiteralPath $second)) "$when is still there"
        Assert ((Get-Leftovers $second).Count -eq 0) "$when left a folder behind"
        Assert (-not (Test-Path -LiteralPath "HKCU:\$record")) "$when left its record"
        Assert-NoEntry $when
        $running = Start-Process -FilePath (Join-Path $first 'EVB Viewer.exe') -PassThru
        Assert (-not $running.WaitForExit(8000)) 'the old version does not start'
        $running.Kill($true)
        $running.WaitForExit()
        Start-Sleep -Seconds 2
        Write-Host 'ok: a damaged version in another folder leaves the old one'

        # The old version is opened after the new one is registered, before the last check
        # has ended. It stays whole, and the next setup removes it.
        $setupRun = Start-Setup $Setup "/S /currentuser /D=$second"
        $null = $setupRun.Handle
        while ([Microsoft.Win32.Registry]::GetValue("HKEY_CURRENT_USER\$uninstall", 'DisplayVersion', $null) -ne $Version) {
            Assert (-not $setupRun.HasExited) 'setup in another folder ended too early'
        }
        $window = Start-Process -FilePath (Join-Path $first 'EVB Viewer.exe') -PassThru
        Assert ($setupRun.WaitForExit(180000)) 'setup beside the open old version did not end'
        Assert ($setupRun.ExitCode -eq 0) "setup beside the open old version ended with $($setupRun.ExitCode)"
        Assert (-not $window.HasExited) 'setup ended the open old version'
        Assert (-not (Compare-Object $names (Get-Names $first))) 'setup changed the open old version'
        Assert ((Value $settings InstallLocation) -eq $second) 'the new version beside the open one is not registered'
        Assert (Test-Path -LiteralPath (Join-Path $second 'evb-engine.exe')) 'the new version beside the open one is not whole'
        Assert ((Value "HKCU:\$record" Other) -eq $first) 'setup forgot the open old version'
        Assert-NoEntry 'Setup beside the open old version'
        $window.Kill($true)
        $window.WaitForExit()
        Start-Sleep -Seconds 2
        Write-Host 'ok: an old version that is open stays'

        Test-AnotherFolder
        Invoke-Setup (Join-Path $second 'Uninstall EVB Viewer.exe') "/S /currentuser _?=$second"
        Assert (-not (Test-Path -LiteralPath (Join-Path $second 'EVB Viewer.exe'))) 'the uninstaller left the app'
        foreach ($key in "HKCU:\$uninstall", $settings, $combine) {
            Assert (-not (Test-Path -LiteralPath $key)) "the uninstaller left $key"
        }
        foreach ($menu in 'Desktop', 'Programs') {
            Assert (-not (Test-Path -LiteralPath (Join-Path ([Environment]::GetFolderPath($menu)) 'EVB Viewer.lnk'))) "the uninstaller left a shortcut: $menu"
        }
        Assert-UserFiles $first 'The uninstaller'
        Write-Host 'ok: the uninstaller after another folder'
    }

    'failing-uninstaller' {
        Invoke-Setup $Setup "/S /currentuser /D=$second"

        # The uninstaller of the old version fails, and something takes the name of its
        # folder. The version stays aside, complete, until the next setup brings it back.
        $moved = Join-Path $root 'moved'
        $failing = Join-Path $second 'Uninstall EVB Viewer.exe'
        $good = Join-Path $root 'uninstaller.exe'
        Copy-Item -LiteralPath $failing $good
        Copy-Item -LiteralPath "$env:SystemRoot\System32\where.exe" $failing -Force
        Add-UserFiles $second
        [NameTaker]::Start($second)
        Invoke-Setup $Setup "/S /currentuser /D=$moved"
        [NameTaker]::Stop = $true
        Assert ([NameTaker]::Taken) 'the name of the old folder was never free'
        Assert ((Value "HKCU:\Software\$id" InstallLocation) -eq $moved) 'setup beside a failing uninstaller is not registered'
        $aside = @(Get-Leftovers $second)
        Assert ($aside.Count -eq 1) 'the version whose uninstaller failed is gone'
        $aside = $aside[0].FullName
        Assert (Value "HKCU:\$record\Back" $aside) 'setup forgot that a version must return'
        Assert ((Value "HKCU:\$record\Folders" $aside) -eq $second) 'setup forgot where a version must return to'
        foreach ($name in 'EVB Viewer.exe', 'evb-engine.exe', 'vcruntime140.dll') {
            Assert (Test-Path -LiteralPath (Join-Path $aside $name)) "the version that must return lost $name"
        }
        Assert-UserFiles $aside 'A failed uninstaller'
        Assert (Test-Path -LiteralPath "$second\intruder.txt") 'setup deleted a file of somebody else'
        Remove-Item -LiteralPath $second -Recurse
        Invoke-Setup $Setup '--updated /S /currentuser'
        Assert-Installed $moved 'The setup after a failed uninstaller'
        foreach ($name in 'EVB Viewer.exe', 'evb-engine.exe', 'vcruntime140.dll') {
            Assert (Test-Path -LiteralPath (Join-Path $second $name)) "the version that returned has no $name"
        }
        Assert ((Get-Leftovers $second).Count -eq 0) 'the version returned only in part'
        Assert-UserFiles $second 'The way back'
        Copy-Item -LiteralPath $good $failing -Force
        Invoke-Setup $Setup "/S /currentuser /D=$second"
        Assert-Installed $second 'Setup in the folder of the version that returned'
        Assert (-not (Test-Path -LiteralPath (Join-Path $moved 'EVB Viewer.exe'))) 'the version in the other folder is still there'
        Assert-UserFiles $second 'Setup in the folder of the version that returned'
        Write-Host 'ok: a failed uninstaller and a blocked way back'
    }

    'second-administrator' {
        # The new version in a folder of the user, with files of the user.
        Invoke-Setup $Setup "/S /currentuser /D=$second"
        Add-UserFiles $second

        # A second administrator, whose tasks run with full rights in another session.
        $password = [guid]::NewGuid().ToString() + 'aA1!'
        $null = New-LocalUser -Name evbsecond -Password (ConvertTo-SecureString $password -AsPlainText -Force)
        Add-LocalGroupMember -SID 'S-1-5-32-544' -Member evbsecond
        function Invoke-AsSecond($file, $arguments) {
            $action = New-ScheduledTaskAction -Execute $file -Argument $arguments
            $null = Register-ScheduledTask -TaskName evbsecond -Action $action -User evbsecond -Password $password -RunLevel Highest -Force
            Start-ScheduledTask -TaskName evbsecond
            $watch = [Diagnostics.Stopwatch]::StartNew()
            # 267009: running, 267011: not run yet
            while (($result = (Get-ScheduledTaskInfo -TaskName evbsecond).LastTaskResult) -in 267009, 267011) {
                Assert ($watch.Elapsed.TotalSeconds -lt 180) 'the setup of the second administrator did not end'
                Start-Sleep -Milliseconds 300
            }
            Assert ($result -eq 0) "the setup of the second administrator ended with $result"
        }

        # From one user to all users, killed while it unpacks. Nothing starts by itself.
        Stop-Setup "/S /allusers /D=$third" $third 'new' $second
        Assert-NoEntry 'A killed setup for all users'
        Assert ((Value $machine User) -eq $person) 'the record does not name the first user'

        # The second administrator starts setup first. The version of the first user stays
        # complete until that user runs a setup.
        Invoke-AsSecond $Setup "/S /allusers /D=$third"
        Assert-NoEntry 'The setup of a second administrator'
        Assert ((Value "HKLM:\Software\$id" InstallLocation) -eq $third) 'the second setup did not register the app for all users'
        Assert (Test-Path -LiteralPath (Join-Path $third 'EVB Viewer.exe')) 'the second setup left no app for all users'
        foreach ($name in 'EVB Viewer.exe', 'evb-engine.exe', 'Uninstall EVB Viewer.exe') {
            Assert (Test-Path -LiteralPath (Join-Path $second $name)) "a second administrator removed $name of the first user"
        }
        Assert ((Value "HKCU:\Software\$id" InstallLocation) -eq $second) 'a second administrator changed the entries of the first user'
        Assert ((Value "HKCU:\$uninstall" DisplayVersion) -eq $Version) 'a second administrator removed the entry of the first user'
        Assert-UserFiles $second 'The repair of a second administrator'
        Assert ((Value $machine User) -eq $person) 'the repair of a second administrator forgot the first user'
        Write-Host 'ok: a second administrator leaves the first user alone'

        # The first user completes the change.
        Test-OneToAll '--updated /S /allusers'
    }

    'one-to-all' {
        # The new version in a folder of the user, with files of the user.
        Invoke-Setup $Setup "/S /currentuser /D=$second"
        Add-UserFiles $second
        Test-OneToAll "/S /allusers /D=$third"
    }

    'repair-again' {
        # One user, cut between the two renames. The app is started from the folder set
        # aside before the repair, so the repair gives up, and leaves the next entry.
        # The path of the setup is the longest that Windows runs at a sign-in.
        $folder = Join-Path $root ('long' * 20)
        $long = Join-Path $folder ('s' * (218 - $folder.Length - 5) + '.exe')
        New-Item -ItemType Directory -Force $folder | Out-Null
        Copy-Item -LiteralPath $Setup $long
        $Setup = $long
        Invoke-Setup $old "/S /currentuser /D=$app"
        Add-UserFiles $app
        Stop-Setup '--updated /S /currentuser' $app 'old'
        $aside = Value "HKCU:\$record" Aside
        if (Test-Path -LiteralPath $app) {
            # The kill came after the second rename. This is the state just before it.
            $stage = @((Get-Item -LiteralPath "HKCU:\$record\Folders").GetValueNames() | Where-Object { $_ -match '\.new-' })
            Assert ($stage.Count -eq 1) 'setup forgot its new folder'
            Move-Item -LiteralPath $app $stage[0]
        }
        # Windows leads the shortcut to the folder set aside.
        $link = Join-Path ([Environment]::GetFolderPath('Desktop')) 'EVB Viewer.lnk'
        Assert (Test-Path -LiteralPath $link) 'the old version has no desktop shortcut'
        $shell = New-Object -ComObject WScript.Shell
        $shortcut = $shell.CreateShortcut($link)
        $shortcut.TargetPath = Join-Path $aside 'EVB Viewer.exe'
        $shortcut.Save()

        $before = Get-Names $aside
        $running = Lock-Program $aside
        foreach ($name in "!$id-setup", "!$id-setup-again") {
            $entry = Value $runOnce $name
            Assert ($entry -match '^"(.+?)" (.+)$') "no repair entry $name"
            Assert ($entry.Length -eq 259 -and $Matches[1] -eq $long) "the repair entry $name is $entry"
            Invoke-Setup $Matches[1] $Matches[2] 32
            # Windows deletes the entry that has run.
            Remove-ItemProperty -LiteralPath $runOnce -Name $name
            Assert (-not (Compare-Object $before (Get-Names $aside))) "the repair $name took files from an app that runs"
        }
        Assert ((Value "HKCU:\$record" Tries) -eq '2') 'the repairs are not counted'

        # The next entry cannot be written: the repair says so.
        $entry = Value $runOnce "!$id-setup"
        Assert ($entry -match '^"(.+?)" (.+)$') 'the second repair wrote no entry'
        $key = $runOnce.Replace('HKCU:\', '')
        Edit-Rights $key 'AddAccessRule'
        Invoke-LastRepair $Matches[1] $Matches[2]
        Edit-Rights $key 'RemoveAccessRule'
        Assert ($null -eq (Value $runOnce "!$id-setup-again")) 'the test did not protect the entries'
        Assert ((Value "HKCU:\$record" Folder) -eq $app) 'a repair without a next one forgot the record'
        Assert (-not (Compare-Object $before (Get-Names $aside))) 'a repair without a next one took files from an app that runs'
        Write-Host 'ok: a repair without a next one says so'

        # The fifth one is the last: it leaves the record and no entry, and says so.
        Set-ItemProperty -LiteralPath "HKCU:\$record" -Name Tries -Value '4'
        $entry = Value $runOnce "!$id-setup"
        Assert ($entry -match '^"(.+?)" (.+)$') 'the entry before the fifth repair is gone'
        Invoke-LastRepair $Matches[1] $Matches[2]
        Remove-ItemProperty -LiteralPath $runOnce -Name "!$id-setup"
        Assert-NoEntry 'The fifth repair'
        Assert ((Value "HKCU:\$record" Folder) -eq $app) 'the fifth repair forgot the record'
        Assert (-not (Compare-Object $before (Get-Names $aside))) 'the fifth repair took files from an app that runs'
        $running.Dispose()
        Invoke-Setup $Setup '--updated /S /currentuser'
        Assert-Installed $app 'The setup after five repairs'
        Assert-UserFiles $app 'The setup after five repairs'
        Assert ($shell.CreateShortcut($link).TargetPath -eq (Join-Path $app 'EVB Viewer.exe')) 'the shortcut still leads to the folder set aside'
        Write-Host 'ok: a repair that gives up runs again, five times in all'
    }

    'last-page' {
        # A visible setup for all users beside the version of the user. The desktop of the
        # hosted computer has the rights of an administrator, so that version stays, and
        # the last page says so.
        Invoke-Setup $old "/S /currentuser /D=$second"
        Add-UserFiles $second
        Assert ([ShellRights]::Read() -eq 'administrator') 'this computer would remove the version of the user'
        $said = Invoke-VisibleSetup "/allusers /D=$third" 'is still installed for your account only' 'last-page'
        Write-Host "the last page says: $said"
        Assert ($said.StartsWith("EVB Viewer $oldVersion ")) 'the last page does not name the old version'
        # Its folder page adds a folder with the name of the app.
        $place = Value "HKLM:\Software\$id" InstallLocation
        Assert ($place -and $place.StartsWith($third)) "the visible setup is registered in $place"
        Assert (Test-Path -LiteralPath (Join-Path $place 'EVB Viewer.exe')) 'the visible setup installed nothing'
        Assert (Test-Path -LiteralPath (Join-Path $second 'EVB Viewer.exe')) 'the version of the user is gone'
        Assert-UserFiles $second 'A visible setup for all users'
        Write-Host 'ok: the last page names the version that stays'
    }

    'mcp-proxy' {
        # An assistant keeps a proxy of the app running. It ends when its input does.
        function Start-Proxy($argument, $folder = $app) {
            $start = [Diagnostics.ProcessStartInfo]::new((Join-Path $folder 'EVB Viewer.exe'), $argument)
            $start.UseShellExecute = $false
            $start.RedirectStandardInput = $true
            $start.Environment['ELECTRON_RUN_AS_NODE'] = '1'
            $start.Environment['EVB_MCP_URL'] = 'http://127.0.0.1:9/mcp'
            $start.Environment['EVB_MCP_TOKEN'] = 'none'
            $process = [Diagnostics.Process]::Start($start)
            Start-Sleep -Seconds 3
            Assert (-not $process.HasExited) "the proxy does not stay open: $argument"
            $process
        }
        $script = "`"$app\resources\app.asar\scripts\evb-mcp-proxy.mjs`""
        Invoke-Setup $old "/S /currentuser /D=$app"
        Add-UserFiles $app
        $proxy = Start-Proxy $script

        # The app is open too: setup ends neither.
        $window = Start-Process -FilePath (Join-Path $app 'EVB Viewer.exe') -PassThru
        Start-Sleep -Seconds 5
        Assert (-not $window.HasExited) 'the old version does not start'
        Invoke-Setup $Setup '--updated /S /currentuser' 32
        Assert (-not $window.HasExited) 'setup ended the open app'
        Assert (-not $proxy.HasExited) 'setup ended a proxy beside the open app'
        $window.Kill($true)
        $window.WaitForExit()
        Start-Sleep -Seconds 2
        Write-Host 'ok: the open app is asked about'

        # The same argument, but the program of another folder.
        $other = Join-Path $root 'other'
        New-Item -ItemType Directory -Force $other | Out-Null
        Copy-Item -LiteralPath (Get-Command node.exe).Source (Join-Path $other 'EVB Viewer.exe')
        $wait = Join-Path $other 'app.asar\scripts\evb-mcp-proxy.mjs'
        New-Item -ItemType Directory -Force (Split-Path $wait) | Out-Null
        Set-Content -LiteralPath $wait -Value 'process.stdin.resume()'
        $foreign = Start-Proxy "`"$wait`"" $other
        Invoke-Setup $Setup '--updated /S /currentuser' 32
        Assert (-not $foreign.HasExited) 'setup ended a program of another folder'
        Assert (-not $proxy.HasExited) 'setup ended a proxy beside another program'
        # An update with a window gives up too, and its last page says why.
        $said = Invoke-VisibleSetup '--updated /currentuser' 'the update was not installed' 'update-gave-up' 2 32
        Assert ($said.Contains('for example an AI assistant')) "the page names no other program: $said"
        Write-Host "the page of an update that gives up says: $said"
        $foreign.Kill()
        $foreign.WaitForExit()
        Write-Host 'ok: a program of another folder is asked about'

        # The app is opened while setup unpacks: nothing moves.
        $names = Get-Names $app
        $setupRun = Start-Setup $Setup '--updated /S /currentuser'
        $null = $setupRun.Handle
        $watch = [Diagnostics.Stopwatch]::StartNew()
        while (-not [IO.Directory]::GetDirectories($root, 'app.new-*').Length) {
            Assert (-not $setupRun.HasExited -and $watch.Elapsed.TotalSeconds -lt 120) 'setup did not unpack'
        }
        $window = Start-Process -FilePath (Join-Path $app 'EVB Viewer.exe') -PassThru
        Assert ($setupRun.WaitForExit(180000)) 'setup beside an app that was opened did not end'
        Assert ($setupRun.ExitCode -eq 32) "setup beside an app that was opened ended with $($setupRun.ExitCode)"
        Assert (-not $window.HasExited) 'setup ended an app that was opened'
        Assert (-not (Compare-Object $names (Get-Names $app))) 'setup changed the folder of an app that was opened'
        Assert ((Value "HKCU:\$uninstall" DisplayVersion) -eq $oldVersion) 'setup registered itself beside an app that was opened'
        Assert ((Get-Leftovers $app).Count -eq 0) 'setup beside an app that was opened left a folder behind'
        Assert (-not (Test-Path -LiteralPath "HKCU:\$record")) 'setup beside an app that was opened left its record'
        Assert-NoEntry 'Setup beside an app that was opened'
        $window.Kill($true)
        $window.WaitForExit()
        Start-Sleep -Seconds 2
        Write-Host 'ok: an app opened while setup unpacks'

        $proxy = Start-Proxy $script
        $second = Start-Proxy $script.Replace('\', '/')
        Invoke-Setup $Setup '--updated /S /currentuser'
        Assert ($proxy.HasExited -and $second.HasExited) 'a proxy of the old version outlived setup'
        Assert-Installed $app 'The update beside a proxy'
        Assert-UserFiles $app 'The update beside a proxy'
        Write-Host 'ok: the proxies of the old version'

        # A client that starts its proxy again one second after it has ended.
        Reset-Old
        [Client]::Start((Join-Path $app 'EVB Viewer.exe'), $script, 1000)
        Start-Sleep -Seconds 3
        Invoke-Setup $Setup '--updated /S /currentuser'
        $starts = [Client]::Starts
        Start-Sleep -Seconds 3
        Assert ([Client]::Running) 'the client has no proxy after setup'
        [Client]::End()
        Assert ($starts -gt 1) 'setup ended no proxy of the client'
        Assert-Installed $app 'The update beside a client'
        Assert-UserFiles $app 'The update beside a client'
        Write-Host "ok: a client that starts its proxy again after a second ($starts times, beside the old version: $([Client]::Beside))"

        # The same from the native version. A proxy that starts right before the move runs on
        # in the folder set aside, which then stays for the next setup.
        [Client]::Start((Join-Path $app 'EVB Viewer.exe'), '--mcp-proxy', 1000)
        Start-Sleep -Seconds 3
        Invoke-Setup $Setup '--updated /S /currentuser'
        $running = @(Get-Process -Name 'EVB Viewer' -ErrorAction SilentlyContinue | ForEach-Object Path)
        Write-Host "running: $($running -join ', '), entry: $($null -ne (Value $runOnce "!$id-setup"))"
        foreach ($folder in Get-Leftovers $app) {
            Assert ($folder.Name -match '\.old-' -and $running -contains (Join-Path $folder.FullName 'EVB Viewer.exe')) "setup left $($folder.Name), and nothing runs in it"
        }
        [Client]::End()
        Assert (Test-Path -LiteralPath (Join-Path $app 'evb-engine.exe')) 'the update of the native version beside a client left no app'
        if ((Get-Leftovers $app).Count) {
            Write-Host "beside the app: $((Get-Leftovers $app).Name -join ', ')"
            Invoke-Setup $Setup '--updated /S /currentuser'
        }
        Assert-Installed $app 'The update of the native version beside a client'
        Assert-UserFiles $app 'The update of the native version beside a client'
        Write-Host 'ok: a client that starts the proxy of the native version again'

        # One without any pause can win every try. Then setup gives up and changes nothing.
        # With a file of the old version held, no try can succeed, so it surely gives up.
        foreach ($held in $true, $false) {
            Reset-Old
            $whole = Get-Whole $app
            [Client]::Start((Join-Path $app 'EVB Viewer.exe'), $script, 0)
            $lock = if ($held) { [IO.File]::Open((Join-Path $app 'ffmpeg.dll'), 'Open', 'Read', 'ReadWrite') }
            Start-Sleep -Seconds 3
            $setupRun = Start-Setup $Setup '--updated /S /currentuser'
            $null = $setupRun.Handle
            Assert ($setupRun.WaitForExit(180000)) 'setup beside a client without a pause did not end'
            $code = $setupRun.ExitCode
            if ($code -eq 32) {
                $window = Start-Process -FilePath (Join-Path $app 'EVB Viewer.exe') -PassThru
                $watch = [Diagnostics.Stopwatch]::StartNew()
                do { Start-Sleep -Milliseconds 500; $window.Refresh() } while (-not $window.HasExited -and $window.MainWindowHandle -eq 0 -and $watch.Elapsed.TotalSeconds -lt 60)
                Assert (-not $window.HasExited -and $window.MainWindowHandle -ne 0) 'the old app opens no window beside the client'
                $window.Kill($true)
                $window.WaitForExit()
            }
            [Client]::End()
            if ($lock) { $lock.Dispose() }
            Assert ($code -eq 32 -or ($code -eq 0 -and -not $held)) "setup beside a client without a pause ended with $code"
            if ($code -eq 32) {
                Assert (-not (Compare-Object @($whole.Keys) @((Get-Whole $app).Keys))) 'setup that gave up changed the old version'
                Assert-OneWhole $whole $app 'setup that gave up'
                Assert-UserFiles $app 'Setup that gave up'
                Assert ((Value "HKCU:\$uninstall" DisplayVersion) -eq $oldVersion) 'setup that gave up registered itself'
                Assert ((Get-Leftovers $app).Count -eq 0) 'setup that gave up left a folder behind'
                Assert (-not (Test-Path -LiteralPath "HKCU:\$record")) 'setup that gave up left its record'
                Assert-NoEntry 'Setup that gave up'
                $window = Start-Process -FilePath (Join-Path $app 'EVB Viewer.exe') -PassThru
                Start-Sleep -Seconds 5
                Assert (-not $window.HasExited) 'the old version does not run after setup gave up'
                $window.Kill($true)
                $window.WaitForExit()
                Start-Sleep -Seconds 2
            }
            # Without the client the next one succeeds.
            Invoke-Setup $Setup '--updated /S /currentuser'
            Assert-Installed $app 'The update after a client without a pause'
            Assert-UserFiles $app 'The update after a client without a pause'
            Write-Host "$(if ($code -eq 32) { 'gave up cleanly' } else { 'installed' }): a client without a pause, a file held: $held"
        }

        # The new version knows both arguments.
        $proxy = Start-Proxy $script
        $second = Start-Proxy '--mcp-proxy'
        Invoke-Setup $Setup '/S /currentuser'
        Assert ($proxy.HasExited -and $second.HasExited) 'a proxy of the new version outlived setup'
        Assert-Installed $app 'Setup beside a proxy'

        # A proxy that starts right as the folder moves runs on in the folder set aside.
        # Windows does not delete a program that runs. Nothing may lead there.
        $setupRun = Start-Setup $Setup '--updated /S /currentuser'
        $null = $setupRun.Handle
        $watch = [Diagnostics.Stopwatch]::StartNew()
        while ($true) {
            $aside = [IO.Directory]::GetDirectories($root, 'app.old-*')
            if ($aside.Length) { break }
            Assert (-not $setupRun.HasExited -and $watch.Elapsed.TotalSeconds -lt 120) 'setup did not move the folder'
        }
        $aside = $aside[0]
        $late = Start-Proxy '--mcp-proxy' $aside
        Assert ($setupRun.WaitForExit(180000)) 'setup beside a late proxy did not end'
        Assert ($setupRun.ExitCode -eq 0) "setup beside a late proxy ended with $($setupRun.ExitCode)"
        Assert (-not $late.HasExited -and (Test-Path -LiteralPath $aside)) 'the late proxy did not keep its folder'
        function Assert-NothingLeadsAside($when) {
            foreach ($menu in 'Desktop', 'Programs') {
                $link = Join-Path ([Environment]::GetFolderPath($menu)) 'EVB Viewer.lnk'
                $target = (New-Object -ComObject WScript.Shell).CreateShortcut($link).TargetPath
                Assert ($target -eq (Join-Path $app 'EVB Viewer.exe')) "$when has a shortcut to $target"
            }
            $windows = 'HKCU\Software\Microsoft\Windows\CurrentVersion'
            foreach ($key in 'HKCU\Software\Classes', "HKCU\Software\$id", "HKCU\$uninstall", "$windows\Run", "$windows\RunOnce", "$windows\App Paths") {
                $place = ''
                foreach ($line in reg.exe query $key /s /f 'app.old-' 2>$null) {
                    if ($line -match '^HKEY_') { $place = $line }
                    # Windows notes the names of programs that ran in its own list.
                    elseif ($line -match 'app\.old-' -and $place -notmatch 'Local Settings') { throw "Failed: $when leads aside in $place`: $line" }
                }
            }
            # reg.exe ends with 1 if it finds nothing.
            $global:LASTEXITCODE = 0
        }
        Assert-NothingLeadsAside 'Setup beside a late proxy'

        # Two updates that give up beside the open app leave the folder to the next one.
        $window = Start-Process -FilePath (Join-Path $app 'EVB Viewer.exe') -PassThru
        foreach ($try in 1, 2) {
            Invoke-Setup $Setup '--updated /S /currentuser' 32
            Assert (-not $window.HasExited) 'setup ended the open app'
            Assert-NothingLeadsAside "Update $try that gave up"
        }
        $window.Kill($true)
        $window.WaitForExit()
        Start-Sleep -Seconds 2
        Write-Host "the late proxy runs before the last setup: $(-not $late.HasExited)"
        Invoke-Setup $Setup '--updated /S /currentuser'
        Assert $late.HasExited 'the late proxy outlived the last setup'
        Assert-Installed $app 'The setup after two that gave up'
        Write-Host 'ok: a proxy in the folder set aside'

        $proxy = Start-Proxy '--mcp-proxy'
        Invoke-Setup (Join-Path $app 'Uninstall EVB Viewer.exe') "/S /currentuser _?=$app"
        Assert $proxy.HasExited 'a proxy outlived the uninstaller'
        Assert (-not (Test-Path -LiteralPath (Join-Path $app 'EVB Viewer.exe'))) 'the uninstaller left the app beside a proxy'
        Write-Host 'ok: the proxies of the new version'
    }

    'damaged' {
        # A virus scanner takes a file of the new version in the moment after the move.
        # evb-engine.exe is not in this place in the old version.
        Invoke-Setup $Setup "/S /currentuser /D=$app"
        $size = (Get-Item -LiteralPath (Join-Path $app 'evb-engine.exe')).Length
        Invoke-Setup (Join-Path $app 'Uninstall EVB Viewer.exe') "/S /currentuser _?=$app"
        if (Test-Path -LiteralPath $app) { Remove-Item -LiteralPath $app -Recurse -Force }
        Invoke-Setup $old "/S /currentuser /D=$app"
        Add-UserFiles $app
        $whole = Get-Whole $app
        $oldSize = Value "HKCU:\$uninstall" EstimatedSize
        Assert $oldSize 'the old version is registered without its size'
        $engine = Join-Path $app 'evb-engine.exe'
        [Scanner]::Start($engine, '', '', '')
        Invoke-Setup $Setup '--updated /S /currentuser' 2
        [Scanner]::End()
        Assert ([Scanner]::Taken) 'no file of the new version was taken'
        Assert-Old 'A setup whose new version was damaged'
        Write-Host 'ok: the old version returned at once'

        # The scanner takes the file only after the first check, when the new version is
        # registered. Setup must not succeed, nor start the app it was asked to start.
        [Scanner]::Start($engine, '', $uninstall, $Version)
        Invoke-Setup $Setup '--updated --force-run /S /currentuser' 2
        [Scanner]::End()
        Assert ([Scanner]::Taken) 'no file of the registered version was taken'
        Start-Sleep -Seconds 3
        Assert (-not (Get-Process -Name 'EVB Viewer' -ErrorAction SilentlyContinue)) 'setup started an app after it had failed'
        Assert-Old 'A setup whose registered version was damaged'
        Write-Host 'ok: the old version returned after the new one was registered'

        # The scanner holds the folder too, so the old version cannot return at once. It
        # returns with the next setup, although that one meets the same scanner.
        [Scanner]::Start($engine, (Join-Path $app 'vcruntime140.dll'), '', '')
        Invoke-Setup $Setup '--updated /S /currentuser' 2
        [Scanner]::End()
        Assert ([Scanner]::Taken -and [Scanner]::Held) 'the damaged version was not held'
        Close-Notice 'A setup whose damaged version was held' 'notice-one-user'
        Assert-OneWhole $whole $app 'a setup whose damaged version was held'
        $aside = Value "HKCU:\$record" Aside
        Assert (Test-Path -LiteralPath (Join-Path $app 'EVB Viewer.exe')) 'the held version is gone'
        Assert (Test-Path -LiteralPath (Join-Path $aside 'EVB Viewer.exe')) 'the complete old version is gone'
        Assert-UserFiles $aside 'A setup whose damaged version was held'
        # The user keeps something new in the damaged version.
        Set-Content -LiteralPath (Join-Path $app 'Later notes.txt') -Value 'later'
        [Scanner]::Start($engine, '', '', '')
        Invoke-Setup $Setup '--updated /S /currentuser' 2
        [Scanner]::End()
        Assert ([Scanner]::Taken) 'the next setup met no scanner'
        Assert-Old 'The setup after a damaged version'
        Assert ((Get-Content -LiteralPath (Join-Path $app 'Later notes.txt')) -eq 'later') 'the later notes are gone'
        # The new version is in place, one file is changed and has the right size, and the
        # record does not say so. The setup cannot judge it, like that of another version.
        function Set-Unjudged {
            [Scanner]::Start($engine, (Join-Path $app 'vcruntime140.dll'), '', '')
            Invoke-Setup $Setup '--updated /S /currentuser' 2
            [Scanner]::End()
            Close-Notice 'A held version' 'notice-one-user'
            [IO.File]::WriteAllBytes($engine, [byte[]]::new($size))
            Remove-ItemProperty -LiteralPath "HKCU:\$record" -Name Damaged
            Assert (Value "HKCU:\$record" NewApp) 'the record has lost the new version'
        }
        # It stops before it unpacks anything, so what is in place then stays.
        function Invoke-StoppedSetup {
            $running = Start-Other
            Invoke-Setup $Setup '--updated /S /currentuser' 32
            $running.Kill()
            $running.WaitForExit()
        }

        # A cut before it was registered: the complete old version returns.
        Set-Unjudged
        Invoke-StoppedSetup
        foreach ($name in 'EVB Viewer.exe', 'ffmpeg.dll', 'resources\app.asar') {
            Assert (Test-Path -LiteralPath (Join-Path $app $name)) "a cut before the check cost $name of the old version"
        }
        Assert (-not (Test-Path -LiteralPath $engine)) 'the changed version stayed'
        Assert-UserFiles $app 'The setup after a cut before the check'
        Write-Host 'ok: only the check of every file proves a new version'

        # It was registered, so it can be in use: it stays, and so does the old one.
        Set-Unjudged
        $aside = Value "HKCU:\$record" Aside
        Set-ItemProperty -LiteralPath "HKCU:\$uninstall" -Name DisplayVersion -Value $Version
        Invoke-StoppedSetup
        Close-Notice 'A setup beside a version it cannot judge' 'notice-one-user'
        Assert (Test-Path -LiteralPath $engine) 'the older version returned over a registered one'
        Assert (Test-Path -LiteralPath (Join-Path $aside 'EVB Viewer.exe')) 'the older version went without a proof'
        # Its setup had found every file good, and only a flush had failed.
        $good = Value "HKCU:\$record" NewApp
        Set-ItemProperty -LiteralPath "HKCU:\$record" -Name OldApp -Value $good
        Remove-ItemProperty -LiteralPath "HKCU:\$record" -Name NewApp
        Invoke-StoppedSetup
        Assert (Test-Path -LiteralPath $engine) 'the older version returned over a good one'
        Assert (-not (Test-Path -LiteralPath $aside)) 'the older version stayed beside a good one'
        Assert-UserFiles $app 'The setup after a failed flush'
        Write-Host 'ok: a registered version stays'

        # A read-only shortcut cannot be flushed. It does not keep the record.
        $link = Get-Item -LiteralPath (Join-Path ([Environment]::GetFolderPath('Desktop')) 'EVB Viewer.lnk')
        $link.IsReadOnly = $true
        Invoke-Setup $Setup '--updated /S /currentuser'
        Assert-Installed $app 'The setup without a scanner'
        Assert-UserFiles $app 'The setup without a scanner'
        $link.IsReadOnly = $false
        Write-Host 'ok: the old version returned with the next setup'

        # A program of this name runs elsewhere, as for another signed-in user.
        $running = Start-Other
        Invoke-Setup $Setup '--updated /S /currentuser' 32
        Assert (-not $running.HasExited) 'the other program ended too early'
        $running.Kill()
        $running.WaitForExit()
        Assert-Installed $app 'A setup beside a program of the same name'
        Write-Host 'ok: in use is 32'

        # A disk without room for the app.
        $disk = Join-Path $root 'small.vhd'
        $script = Join-Path $root 'disk.txt'
        Set-Content -LiteralPath $script -Encoding ascii -Value "create vdisk file=`"$disk`" maximum=40 type=fixed",
            "select vdisk file=`"$disk`"", 'attach vdisk', 'create partition primary', 'format fs=ntfs quick', 'assign letter=V'
        diskpart.exe /s $script | Write-Host
        Assert (Test-Path -LiteralPath 'V:\') 'there is no small disk'
        Invoke-Setup (Join-Path $app 'Uninstall EVB Viewer.exe') "/S /currentuser _?=$app"
        Invoke-Setup $Setup '/S /currentuser /D=V:\app' 112
        Assert (-not (Test-Path -LiteralPath 'V:\app')) 'a setup without room left an app'
        Assert ((Get-Leftovers 'V:\app').Count -eq 0) 'a setup without room left a folder'
        Assert (-not (Test-Path -LiteralPath "HKCU:\$record")) 'a setup without room left its record'
        Write-Host 'ok: a full disk is 112'
    }

    'second-try' {
        # A damaged version is in place, and the whole old one is set aside.
        Invoke-Setup $old "/S /currentuser /D=$app"
        Add-UserFiles $app
        $whole = Get-Whole $app
        $oldSize = Value "HKCU:\$uninstall" EstimatedSize
        $engine = Join-Path $app 'evb-engine.exe'
        function Set-Damaged {
            [Scanner]::Start($engine, (Join-Path $app 'vcruntime140.dll'), '', '')
            Invoke-Setup $Setup '--updated /S /currentuser' 2
            Close-Notice 'A held version' 'notice-second-try'
            Assert ([Scanner]::Taken -and [Scanner]::Held) 'the damaged version was not held'
            Assert-OneWhole $whole $app 'a setup whose damaged version was held'
        }
        # Starts the app of a folder, runs a setup beside it, and ends it.
        function Invoke-BesideApp($folder, $when) {
            $aside = Value "HKCU:\$record" Aside
            $before = @(Get-Names $app) + @(Get-Names $aside)
            $running = Start-Process -FilePath (Join-Path $folder 'EVB Viewer.exe') -PassThru
            Start-Sleep -Seconds 5
            Assert (-not $running.HasExited) "$when does not run"
            Invoke-Setup $Setup '--updated /S /currentuser' 32
            Close-Notice $when 'notice-second-try'
            Assert (-not $running.HasExited) "setup ended $when"
            Assert (-not (Compare-Object $before (@(Get-Names $app) + @(Get-Names $aside)))) "setup moved a folder beside $when"
            Assert ((Value "HKCU:\$record" Aside) -eq $aside) "setup beside $when forgot the old version"
            Assert ((Value "HKCU:\$record" Folder) -eq $app) "setup beside $when forgot its folder"
            $running.Kill($true)
            $running.WaitForExit()
            Start-Sleep -Seconds 2
            Assert-OneWhole $whole $app $when
        }

        Set-Damaged
        [Scanner]::End()
        Invoke-BesideApp $app 'the damaged version in its place'
        Write-Host 'ok: the app runs in its place'
        Invoke-BesideApp (Value "HKCU:\$record" Aside) 'the old version set aside'
        Write-Host 'ok: the app runs in the folder set aside'
        Invoke-Setup $Setup '--updated /S /currentuser'
        Assert-Installed $app 'The setup after the app was closed'
        Assert-UserFiles $app 'The setup after the app was closed'

        # The second setup cannot move the damaged version either, and perhaps cannot read
        # a file of the old one. The third one is damaged at once, and still brings the
        # old version back.
        # Or it cannot even ask what is in a folder of the old one.
        foreach ($unreadable in 'nothing', 'a file', 'a folder') {
            Reset-Old
            Set-Damaged
            $aside = Value "HKCU:\$record" Aside
            $known = Value "HKCU:\$record" OldApp
            Assert $known 'the first try recorded nothing that proves the old version'
            $lock = if ($unreadable -eq 'a file') { [IO.File]::Open((Join-Path $aside 'ffmpeg.dll'), 'Open', 'Read', 'None') }
            if ($unreadable -eq 'a folder') {
                icacls.exe (Join-Path $aside 'resources') /deny "*${person}:(OI)(CI)(RX)" | Out-Null
                Assert ($LASTEXITCODE -eq 0) 'the folder was not denied'
                Assert (-not [IO.File]::Exists((Join-Path $aside 'resources\app.asar'))) 'the denied folder can be read'
            }
            Invoke-Setup $Setup '--updated /S /currentuser' 32
            if ($lock) { $lock.Dispose() }
            if ($unreadable -eq 'a folder') {
                icacls.exe (Join-Path $aside 'resources') /remove:d "*$person" | Out-Null
                Assert ($LASTEXITCODE -eq 0) 'the folder stayed denied'
            }
            [Scanner]::End()
            Close-Notice 'A second try' 'notice-second-try'
            Assert ((Value "HKCU:\$record" Aside) -eq $aside) 'the second try forgot the old version'
            Assert ((Value "HKCU:\$record" OldApp) -eq $known) 'the second try forgot what proves the old version'
            Assert-OneWhole $whole $app 'a second try'
            [Scanner]::Start($engine, '', '', '')
            Invoke-Setup $Setup '--updated /S /currentuser' 2
            [Scanner]::End()
            Assert-Old 'The third try'
            Invoke-Setup $Setup '--updated /S /currentuser'
            Assert-Installed $app 'The setup after three tries'
            Assert-UserFiles $app 'The setup after three tries'
            Write-Host "ok: the old version returns after a second try, unreadable: $unreadable"
        }

        # The damaged version has moved away, but the old one is held and cannot return.
        # Somebody opens the damaged one where it is: it is not moved under the open app.
        Reset-Old
        Set-Damaged
        [Scanner]::End()
        $aside = Value "HKCU:\$record" Aside
        $known = Value "HKCU:\$record" OldApp
        $lock = [IO.File]::Open((Join-Path $aside 'ffmpeg.dll'), 'Open', 'Read', 'ReadWrite')
        $setupRun = Start-Setup $Setup '--updated /S /currentuser'
        $null = $setupRun.Handle
        $watch = [Diagnostics.Stopwatch]::StartNew()
        while ([IO.Directory]::Exists($app)) {
            Assert (-not $setupRun.HasExited -and $watch.Elapsed.TotalSeconds -lt 120) 'setup did not move the damaged version'
        }
        $away = [IO.Directory]::GetDirectories($root, 'app.new-*')[0]
        $running = Start-Process -FilePath (Join-Path $away 'EVB Viewer.exe') -PassThru
        Assert ($setupRun.WaitForExit(180000)) 'setup beside the damaged app did not end'
        Assert ($setupRun.ExitCode -eq 32) "setup beside the damaged app ended with $($setupRun.ExitCode)"
        Close-Notice 'A damaged app that is open' 'notice-second-try'
        Assert (-not $running.HasExited) 'the damaged app does not run'
        Assert (Test-Path -LiteralPath (Join-Path $away 'EVB Viewer.exe')) 'setup moved the damaged app while it was open'
        Assert (-not (Test-Path -LiteralPath $app)) 'something is in the place of the damaged app'
        Assert ((Value "HKCU:\$record" Aside) -eq $aside) 'setup beside the damaged app forgot the old version'
        Assert ((Value "HKCU:\$record" OldApp) -eq $known) 'setup beside the damaged app forgot what proves the old version'
        $lock.Dispose()
        Assert-OneWhole $whole $app 'the damaged app was open'
        $running.Kill($true)
        $running.WaitForExit()
        Start-Sleep -Seconds 2
        Invoke-Setup $Setup '--updated /S /currentuser'
        Assert-Installed $app 'The setup after the damaged app was open'
        Assert-UserFiles $app 'The setup after the damaged app was open'
        Write-Host 'ok: the damaged app is open where it was moved'

        # The first setup cannot read a file while it records the old version. The file is
        # free again before the move, and the new version is damaged: the old one returns.
        foreach ($name in 'ffmpeg.dll', 'EVB Viewer.exe') {
            Reset-Old
            [Scanner]::Start($engine, '', '', '')
            $lock = [IO.File]::Open((Join-Path $app $name), 'Open', 'Read', 'None')
            $setupRun = Start-Setup $Setup '--updated /S /currentuser'
            $null = $setupRun.Handle
            $watch = [Diagnostics.Stopwatch]::StartNew()
            while (-not [IO.Directory]::GetDirectories($root, 'app.new-*').Length) {
                Assert (-not $setupRun.HasExited -and $watch.Elapsed.TotalSeconds -lt 120) "setup did not unpack beside an unreadable $name"
            }
            $known = Value "HKCU:\$record" OldApp
            $lock.Dispose()
            Assert ($known -like "*|$name|*") "the record does not call $name unknown: $known"
            Assert ($setupRun.WaitForExit(180000)) 'setup after an unreadable file did not end'
            [Scanner]::End()
            Assert ($setupRun.ExitCode -eq 2) "setup after an unreadable file ended with $($setupRun.ExitCode)"
            Assert ([Scanner]::Taken) 'no file of the new version was taken'
            Assert-Old "A setup that could not read $name at first"
            Write-Host "ok: the old version returns although $name was unknown"
            # The uninstaller of the old version would delete the files of the user.
            Invoke-Setup $Setup '--updated /S /currentuser'
            Assert-Installed $app "The setup after an unknown $name"
            Assert-UserFiles $app "The setup after an unknown $name"
        }

        # A cut between the two moves: no app is in its place, and somebody has opened the
        # native one in the folder set aside. It is not moved under the open app.
        Stop-Setup '--updated /S /currentuser' $app 'old'
        $aside = Value "HKCU:\$record" Aside
        $known = Value "HKCU:\$record" OldApp
        if (Test-Path -LiteralPath $app) { [IO.Directory]::Move($app, $aside.Replace('.old-', '.new-')) }
        Assert (Test-Path -LiteralPath (Join-Path $aside 'evb-engine.exe')) 'the native version is not set aside'
        # Started under a short name, if this disk has any.
        fsutil.exe 8dot3name set $aside.Substring(0, 2) 0 | Out-Null
        fsutil.exe file setshortname $aside 'EVBOLD~1' | Out-Null
        $global:LASTEXITCODE = 0
        $short = Join-Path $root 'EVBOLD~1'
        $from = if (Test-Path -LiteralPath $short) { $short } else { $aside }
        $running = Start-Process -FilePath (Join-Path $from 'EVB Viewer.exe') -PassThru
        Start-Sleep -Seconds 5
        Assert (-not $running.HasExited) 'the app in the folder set aside does not run'
        Write-Host "the app in the folder set aside runs as $($running.Path)"
        Invoke-Setup $Setup '--updated /S /currentuser' 32
        Close-Notice 'A native app in the folder set aside' 'notice-second-try'
        Assert (-not $running.HasExited) 'setup ended the app in the folder set aside'
        Assert (Test-Path -LiteralPath (Join-Path $aside 'evb-engine.exe')) 'setup moved the folder of an open app'
        Assert (-not (Test-Path -LiteralPath $app)) 'setup put something in the place of an open app'
        Assert ((Value "HKCU:\$record" Aside) -eq $aside) 'setup forgot the folder of an open app'
        Assert ((Value "HKCU:\$record" OldApp) -eq $known) 'setup forgot what proves an open app'
        $running.Kill($true)
        $running.WaitForExit()
        Start-Sleep -Seconds 2
        Invoke-Setup $Setup '--updated /S /currentuser'
        Assert-Installed $app 'The setup after a native app in the folder set aside'
        Assert-UserFiles $app 'The setup after a native app in the folder set aside'
        Write-Host 'ok: a native app in the folder set aside'

        # A file of the old version that stays unreadable does not stop the update.
        Reset-Old
        Set-Damaged
        [Scanner]::End()
        $aside = Value "HKCU:\$record" Aside
        $lock = [IO.File]::Open((Join-Path $aside 'ffmpeg.dll'), 'Open', 'Read', 'None')
        Invoke-Setup $Setup '--updated /S /currentuser'
        Assert (Test-Path -LiteralPath $engine) 'an unreadable old file stopped the update'
        Assert ((Value "HKCU:\$uninstall" DisplayVersion) -eq $Version) 'the update beside an unreadable old file is not registered'
        Assert ((Value "HKCU:\$record\Folders" $aside) -eq $app) 'the folder with an unreadable file lost its record'
        $lock.Dispose()
        Invoke-Setup $Setup '--updated /S /currentuser'
        Assert-Installed $app 'The setup after an unreadable file'
        Assert-UserFiles $app 'The setup after an unreadable file'
        Write-Host 'ok: an unreadable old file does not stop the update'
    }

    'all-cut' {
        # All users, cut between the two renames: there is no app. Windows starts nothing,
        # and a setup started by hand is enough, without a scope and without a removal. An
        # earlier test build has left its two entries and its copy of the setup.
        Invoke-Setup $old "/S /allusers /D=$third"
        Add-UserFiles $third
        Stop-Setup '--updated /S /allusers' $third 'old'
        Assert-NoEntry 'A setup for all users killed between the renames'
        $aside = Value $machine Aside
        foreach ($name in 'EVB Viewer.exe', 'ffmpeg.dll', 'resources\app.asar') {
            Assert (Test-Path -LiteralPath (Join-Path $aside $name)) "the folder set aside for all users lost $name"
        }
        if (Test-Path -LiteralPath $third) {
            # The kill came after the second rename. This is the state just before it.
            $stage = @((Get-Item -LiteralPath "$machine\Folders").GetValueNames() | Where-Object { $_ -match '\.new-' })
            Assert ($stage.Count -eq 1) 'setup forgot its new folder'
            Move-Item -LiteralPath $third $stage[0]
        }
        Assert (-not (Test-Path -LiteralPath $third)) 'the test left an app in place'
        # The old app runs in the folder set aside: setup stops and takes nothing.
        $before = Get-Names $aside
        $running = Start-Process -FilePath (Join-Path $aside 'EVB Viewer.exe') -PassThru
        Start-Sleep -Seconds 5
        Assert (-not $running.HasExited) 'the old app does not run'
        Invoke-Setup $Setup '/S' 32
        Close-Notice 'A setup for all users that leaves no app' 'notice-all-users'
        Assert (-not $running.HasExited) 'setup ended the old app'
        Assert (Value "$machine\Folders" $aside) 'the folder of an app that runs lost its record'
        Get-Process -Name 'EVB Viewer' -ErrorAction SilentlyContinue | Stop-Process -Force
        $running.WaitForExit()
        Start-Sleep -Seconds 2
        Assert (-not (Compare-Object $before (Get-Names $aside))) 'setup took files from an app that runs'
        Assert-NoEntry 'A setup for all users that stops'
        $copy = Join-Path $env:ProgramFiles 'EVB Viewer.setup-0000BEEF'
        New-Item -ItemType Directory $copy | Out-Null
        Copy-Item -LiteralPath $Setup (Join-Path $copy 'evb-update-launcher.exe')
        Set-ItemProperty -LiteralPath "$machine\Folders" -Name $copy -Value ''
        Set-ItemProperty -LiteralPath $machine -Name Setup -Value 'a hash'
        foreach ($key in $runOnce, $runOnce.Replace('HKCU:', 'HKLM:')) {
            if (-not (Test-Path -LiteralPath $key)) { New-Item $key | Out-Null }
        }
        Set-ItemProperty -LiteralPath $runOnce -Name "!$id-setup-all" -Value 'cmd.exe /c exit'
        Set-ItemProperty -LiteralPath $runOnce.Replace('HKCU:', 'HKLM:') -Name "!$id-setup" -Value 'cmd.exe /c exit'
        Invoke-Setup $Setup '/S'
        Assert-Installed $third 'A setup by hand after a cut for all users' 'HKLM:'
        Assert-UserFiles $third 'A setup by hand after a cut for all users'
        Assert (-not (Test-Path -LiteralPath $copy)) 'the copy of an earlier setup is still there'
        Assert (-not (Test-Path -LiteralPath "HKCU:\$uninstall")) 'a setup by hand for all users registered another version for the user'
        Write-Host 'ok: a setup by hand after a cut for all users'
    }

    'all-open-folder' {
        # Everybody may write to the folder above the app. The next setup finishes the change.
        $open = Join-Path $root 'open\app'
        New-Item -ItemType Directory -Force (Split-Path $open) | Out-Null
        icacls (Split-Path $open) /grant '*S-1-5-32-545:(OI)(CI)M' | Out-Null
        Assert ($LASTEXITCODE -eq 0) 'the folder could not be opened to everybody'
        Invoke-Setup $old "/S /allusers /D=$open"
        Add-UserFiles $open
        Stop-Setup '--updated /S /allusers' $open 'old'
        Assert-NoEntry 'A kill in an open folder'
        Assert ((Value $machine Folder) -eq $open) 'setup in an open folder has no record'
        $aside = @(Get-Leftovers $open | Where-Object Name -Match '\.old-')
        Assert ($aside.Count -eq 1) 'setup in an open folder never moved the old version'
        Assert-UserFiles $aside[0].FullName 'A kill in an open folder'
        Invoke-Setup $Setup '/S'
        Assert-Installed $open 'The setup after a kill in an open folder' 'HKLM:'
        Assert-UserFiles $open 'The setup after a kill in an open folder'
        Invoke-StartingSetup '/allusers' 'HKEY_LOCAL_MACHINE' 'the update for all users'
        Assert-Installed $open 'The update for all users' 'HKLM:'
        Write-Host 'ok: a folder that everybody can write to'
    }

    'both-scopes' {
        Invoke-Setup $Setup "/S /allusers /D=$third"

        # For all users, the Combine command of another version of a user stays.
        New-Item -Force $combine | Out-Null
        Set-ItemProperty -LiteralPath $combine -Name '(default)' -Value $elsewhere
        New-Item -Force $machine | Out-Null
        Set-ItemProperty -LiteralPath $machine -Name Folder -Value $third
        Invoke-Setup $Setup '--updated /S /allusers'
        Assert-Installed $third 'An update for all users' 'HKLM:'
        Assert ((Value $combine '') -eq $elsewhere) 'an update for all users changed the Combine command of another version'
        $shared = Value $combine.Replace('HKCU:', 'HKLM:') ''
        Assert ($shared -eq "`"$third\EVB Viewer.exe`" --combine `"%1`"") "the Combine command for all users is $shared"

        # Both kinds of installation are registered. The launcher names the scope, and
        # only that one is updated.
        $own = Join-Path $root 'own'
        Invoke-Setup $old "/S /currentuser /D=$own"
        $marker = Join-Path $third 'ffmpeg.dll'
        Set-Content -LiteralPath $marker -Value 'a file of the old version'
        Invoke-Setup $Setup "--updated /S /currentuser /D=$own"
        Assert-Installed $own 'The update of one of two installations'
        Assert ((Value "HKLM:\Software\$id" InstallLocation) -eq $third) 'the update for one user changed the installation for all users'
        Assert (Test-Path -LiteralPath $marker) 'the update for one user replaced the installation for all users'
        Invoke-Setup (Join-Path $own 'Uninstall EVB Viewer.exe') "/S /currentuser _?=$own"
        Invoke-Setup $Setup "--updated /S /allusers /D=$third"
        Assert-Installed $third 'The update for all users in its folder' 'HKLM:'
        Write-Host 'ok: the launcher updates the installation it was started from'
        New-Item -Force $combine | Out-Null
        Set-ItemProperty -LiteralPath $combine -Name '(default)' -Value $elsewhere

        Invoke-Setup (Join-Path $third 'Uninstall EVB Viewer.exe') "/S /allusers _?=$third"
        Assert ((Value $combine '') -eq $elsewhere) 'the removal for all users changed the Combine command of another version'
        Assert (-not (Test-Path -LiteralPath $combine.Replace('HKCU:', 'HKLM:'))) 'the removal left the Combine command for all users'
        Write-Host 'ok: all users'
    }

    'records' {
        # The app reads the record: "Whole" beside the same "Folder" means that only the
        # record is left to clear. The uninstaller cannot be written through, as with a
        # virus scanner, so setup keeps the record of a version it has proven.
        $mine = "HKCU:\$record"
        Invoke-Setup $old "/S /currentuser /D=$app"
        Add-UserFiles $app
        # No setup can be tried from a path that has no plain form. Windows starts no program
        # by the number of a volume. From a folder that ends in a dot it does, but it names the
        # program without the dot, and so the setup of that other folder runs.
        $process = Start-Launched $Setup '--updated /S /currentuser'
        $null = $process.Handle
        $held = $null
        while (-not $held -and -not $process.HasExited) {
            if ([IO.File]::Exists("$app\evb-engine.exe")) {
                try { $held = [IO.File]::Open("$app\Uninstall EVB Viewer.exe", 'Open', 'Read', 'Read') } catch { }
            }
        }
        Assert $held 'the uninstaller could not be held'
        Assert ($process.WaitForExit(180000)) 'setup beside a held uninstaller did not end'
        $held.Dispose()
        Assert ((Value $mine Folder) -eq $app) 'setup forgot a record that is not on the disk'
        Assert ((Value $mine Whole) -ceq (Value $mine Folder)) 'the record does not call a proven version whole'
        Assert ((Value $mine Id).StartsWith("$(Value $mine Since)-{")) 'the record has no Id of its own'
        Assert ((Value $mine WholeId) -ceq (Value $mine Id)) 'the proof does not name its record'
        Assert ([long](Value $mine WholeAt) -gt [long](Value $mine Since)) 'version 0.2.0 does not understand the proof'
        Assert ((Value $mine Installer) -eq $Setup) 'the record does not name its setup'
        Assert ($null -eq (Value $mine Answer)) 'the proof answers a record that is not there'
        Assert ($null -eq (Value $mine NewApp)) 'the proven version is still called new'
        Write-Host 'ok: a proven version is called whole'
        # The next setup is cut while it unpacks.
        Stop-Setup '--updated /S /currentuser' $app 'new'
        Assert ((Value $mine Folder) -eq $app) 'a cut setup has no record'
        Assert ((Value $mine Whole) -ceq (Value $mine Id)) 'the record of a cut setup calls the version whole'
        Invoke-Setup $Setup '--updated /S /currentuser'
        Assert-Installed $app 'The setup after a cut'
        Assert-UserFiles $app 'The setup after a cut'
        Write-Host 'ok: a cut setup calls nothing whole'

        # A setup for all users was cut, and one for the user goes into the same folder.
        $shared = Join-Path $root 'shared'
        Invoke-Setup (Join-Path $app 'Uninstall EVB Viewer.exe') "/S /currentuser _?=$app"
        Invoke-Setup $old "/S /allusers /D=$shared"
        Add-UserFiles $shared
        Stop-Setup '--updated /S /allusers' $shared 'old'
        Assert ((Value $machine Folder) -eq $shared) 'the cut setup for all users has no record'
        # What earlier test builds wrote as well.
        Set-ItemProperty -LiteralPath $machine -Name Setup -Value 'a hash'
        Set-ItemProperty -LiteralPath $machine -Name User -Value $person
        if (-not (Test-Path -LiteralPath $runOnce)) { New-Item $runOnce | Out-Null }
        Set-ItemProperty -LiteralPath $runOnce -Name "!$id-setup-all" -Value 'cmd.exe /c exit'
        Invoke-Setup $Setup "/S /currentuser /D=$shared"
        Assert-Installed $shared 'A setup for the user after one for all users'
        Assert-UserFiles $shared 'A setup for the user after one for all users'
        Assert (-not (Test-Path -LiteralPath $machine)) 'the record for all users stayed'
        Write-Host 'ok: a setup for the user settles the one for all users'

        # Without the right to change that record, its own one gives the answer.
        New-Item -Force $machine | Out-Null
        Set-ItemProperty -LiteralPath $machine -Name Folder -Value $shared
        Set-ItemProperty -LiteralPath $machine -Name Since -Value '5'
        Set-ItemProperty -LiteralPath $machine -Name Id -Value '5-{a}'
        Set-ItemProperty -LiteralPath $machine -Name Whole -Value '5-{a}'
        Set-ItemProperty -LiteralPath $runOnce -Name "!$id-setup-all" -Value 'cmd.exe /c exit'
        Edit-Rights $record 'AddAccessRule' 'LocalMachine'
        # The answer comes while the own record is still there, and a cut leaves both proofs.
        $process = Start-Launched $Setup "--updated /S /currentuser /D=$shared"
        $answer = $folder = $null
        while (-not $answer -and -not $process.HasExited) {
            $answer = [Microsoft.Win32.Registry]::GetValue("HKEY_CURRENT_USER\$record", 'Answer', $null)
            if ($answer) { $folder = [Microsoft.Win32.Registry]::GetValue("HKEY_CURRENT_USER\$record", 'Folder', $null) }
        }
        $process.Kill($true)
        $process.WaitForExit()
        Assert ($folder -eq $shared) 'the own record went before the answer was there'
        Assert ($answer -ceq '5-{a}' -and (Value $mine Answer) -ceq '5-{a}') 'a cut after the answer lost it'
        Assert ((Value $mine Whole) -ceq $shared) 'the answer took the own proof away'
        Assert ((Value $mine WholeId) -and (Value $mine WholeId) -ceq (Value $mine Id)) 'the answer changed the own proof'
        # The next setup of the user is cut too. That the record for all users is settled
        # stays true, whatever becomes of this one.
        Stop-Setup "--updated /S /currentuser /D=$shared" $shared 'new'
        Assert ((Value $mine Folder) -eq $shared -and (Value $mine Whole) -ceq (Value $mine Id)) 'the next setup has no record of its own'
        Assert ((Value $mine Answer) -ceq '5-{a}') 'the next setup took the answer away before it had proven anything'
        Invoke-Setup $Setup "--updated /S /currentuser /D=$shared"
        Edit-Rights $record 'RemoveAccessRule' 'LocalMachine'
        Assert ((Value $machine Folder) -eq $shared) 'the test did not protect the record for all users'
        Assert ((Value $mine Answer) -ceq '5-{a}') 'nothing says that the folder is whole'
        Assert ($null -eq (Value $mine Folder) -and $null -eq (Value $mine Whole)) 'the setup for the user left its own record'
        Assert-NoEntry 'A setup without the right to change the other record'
        Invoke-Setup $Setup "--updated /S /currentuser /D=$shared"
        Assert-Installed $shared 'The setup with the right to change both records'
        Assert (-not (Test-Path -LiteralPath $machine)) 'the record for all users stayed for ever'
        Write-Host 'ok: a record that has to stay is answered'

        # A record of another folder stays.
        New-Item -Force $machine | Out-Null
        Set-ItemProperty -LiteralPath $machine -Name Folder -Value $third
        # Once nobody could read that record. The answer from then stays as long as it does.
        if (-not (Test-Path -LiteralPath $mine)) { New-Item $mine | Out-Null }
        Set-ItemProperty -LiteralPath $mine -Name Answer -Value '*'
        Invoke-Setup $Setup "--updated /S /currentuser /D=$shared"
        Assert-Installed $shared 'A setup beside a record of another folder'
        Assert ((Value $machine Folder) -eq $third) 'the record of another folder is gone'
        Assert ((Value $mine Answer) -ceq '*') 'a setup in another folder took the answer to any record away'
        Invoke-Setup (Join-Path $shared 'Uninstall EVB Viewer.exe') "/S /currentuser _?=$shared"
        Assert ((Value $mine Answer) -ceq '*') 'the removal of another folder took the answer away'
        Remove-Item -LiteralPath $machine -Recurse
        Invoke-Setup $Setup "/S /currentuser /D=$shared"
        Assert ($null -eq (Value $mine Answer)) 'an answer without a record stays for ever'
        Invoke-Setup (Join-Path $shared 'Uninstall EVB Viewer.exe') "/S /currentuser _?=$shared"

        # A setup is cut after its two moves, so an older version is set aside. One file of
        # the version in place is changed and has the right size: the record knows that
        # version, and the setup finds that it is not its own.
        function Set-Unjudged($scope, $key) {
            Invoke-Setup $old "/S $scope /D=$shared"
            Stop-Setup "--updated /S $scope" $shared 'old'
            $script:older = Value $key Aside
            Assert (Test-Path -LiteralPath "$older\ffmpeg.dll") 'the older version is not set aside'
            if (-not (Test-Path -LiteralPath $shared)) {
                $script:stage = @((Get-Item -LiteralPath "$key\Folders").GetValueNames() | Where-Object { $_ -match '\.new-' })
                Move-Item -LiteralPath $stage[0] $shared
            }
            $script:engine = Join-Path $shared 'evb-engine.exe'
            [IO.File]::WriteAllBytes($engine, [byte[]]::new((Get-Item -LiteralPath $engine).Length))
        }

        # A setup for all users is cut beside a version that is older than its own. Later
        # the user gets a version there that this setup cannot judge, like a newer one. It
        # must not go back to the older one if the answer names this record. One that names
        # another record says nothing. A proof without an answer, as 0.2.0 wrote it, has only
        # a time: then neither of the two versions goes.
        foreach ($proof in 'this record', 'another record', 'only a time') {
            Set-Unjudged '/allusers' $machine
            if (-not (Test-Path -LiteralPath $mine)) { New-Item $mine | Out-Null }
            $since = [long](Value $machine Since)
            if ($proof -eq 'only a time') {
                Set-ItemProperty -LiteralPath $mine -Name Whole -Value $shared
                Set-ItemProperty -LiteralPath $mine -Name WholeAt -Value "$($since - 1)"
            } else {
                $answer = $proof -eq 'this record' ? (Value $machine Id) : "$($since + 1)-{b}"
                Set-ItemProperty -LiteralPath $mine -Name Answer -Value $answer
            }
            # Written later, and no proof of anything.
            Set-ItemProperty -LiteralPath $machine -Name Tries -Value '1'
            if ($proof -eq 'only a time') {
                # This setup replaces the version and fails. That version returns, not the
                # older one. It lacks a file, so a virus scanner can take only the new one.
                $library = Join-Path $shared 'vcruntime140.dll'
                Remove-Item -LiteralPath $library
                [Scanner]::Start($library, '', '', '')
                Invoke-Setup $Setup "--updated /S /allusers /D=$shared" 2
                [Scanner]::End()
                Assert ([Scanner]::Taken) 'no file of the replacing version was taken'
                Close-Notice 'A setup that failed beside an unclear proof' 'notice-unclear'
                Assert ([IO.File]::ReadAllBytes($engine)[0] -eq 0) 'the version that was there did not return'
                Assert (-not (Test-Path -LiteralPath $library)) 'the failed version is still in place'
                Assert ((Get-Item -LiteralPath "$machine\Folders").GetValueNames() -contains $older) 'the older version is no longer recorded'
            } else {
                $process = Start-Launched $Setup "--updated /S /allusers /D=$shared"
                $watch = [Diagnostics.Stopwatch]::StartNew()
                $stages = 0
                while ($stages -eq 0 -and -not $process.HasExited -and $watch.Elapsed.TotalSeconds -lt 120) {
                    $stages = @([IO.Directory]::GetDirectories($root, 'shared.new-*') | Where-Object { $_ -notin $stage }).Length
                }
                $process.Kill($true)
                $process.WaitForExit()
                Assert ($stages -gt 0) 'the setup for all users never unpacked'
            }
            if ($proof -eq 'another record') {
                Assert (Test-Path -LiteralPath "$shared\ffmpeg.dll") 'an answer to another record kept a damaged version'
            } else {
                Assert (Test-Path -LiteralPath $engine) 'the older version took the place of the proven one'
                Assert (-not (Test-Path -LiteralPath "$shared\ffmpeg.dll")) 'files of the older version are back'
            }
            if ($proof -eq 'this record') {
                Assert ((Value $machine Aside) -ne $older) 'the older version is still the way back'
            }
            if ($proof -eq 'only a time') {
                Assert ((Value $machine Aside) -ne $older) 'the older version is the way back from an unclear one'
                Assert (Test-Path -LiteralPath "$older\ffmpeg.dll") 'a proof that names no record cleared the older version'
            }
            Invoke-Setup $Setup "--updated /S /allusers /D=$shared"
            Assert-Installed $shared 'The setup for all users after it' 'HKLM:'
            Remove-Item -LiteralPath $mine -Recurse -ErrorAction SilentlyContinue
            Invoke-Setup (Join-Path $shared 'Uninstall EVB Viewer.exe') "/S /allusers _?=$shared"
            Remove-Item -LiteralPath $shared -Recurse -Force -ErrorAction SilentlyContinue
            Write-Host "ok: a proof of the other scope that names $proof"
        }

        # A repair of the user is cut after it has counted itself, and a setup for all users
        # has proven the folder since. The next repair only clears its record.
        Set-Unjudged '/currentuser' $mine
        New-Item -Force $machine | Out-Null
        # A short name of the same folder.
        fsutil.exe file setshortname $shared 'SHARED~1' | Out-Null
        $short = Join-Path $root 'SHARED~1'
        Assert (Test-Path -LiteralPath (Join-Path $short 'evb-engine.exe')) 'the folder has no short name'
        Set-ItemProperty -LiteralPath $mine -Name Tries -Value '1'
        $entry = Value $runOnce "!$id-setup"
        Assert ($entry -match '^"(.+?)" (.+)$') 'the cut setup of the user left no repair'
        $repair, $arguments = $Matches[1], $Matches[2]
        # Nobody can say that such a proof is older: the repair changes nothing, and says so.
        $since = Value $mine Since
        foreach ($proof in @(
            @{ Whole = $short; WholeAt = "$([long]$since + 1)" },
            # The clock went back, for both scopes.
            @{ Whole = $short; WholeAt = "$([long]$since - 1)" },
            # An answer that names only the time of the record.
            @{ Answer = "?$since" },
            # An answer to the record before. A setup of 0.2.0 began again at the same time:
            # it left that Id and removed only the value that ties it to its record.
            @{ Answer = (Value $mine Id); Loose = 'yes' }
        )) {
            if ($proof.Loose) {
                $proof.Remove('Loose')
                Remove-ItemProperty -LiteralPath $mine -Name Whole
            }
            New-Item -Force $machine | Out-Null
            foreach ($name in $proof.Keys) { Set-ItemProperty -LiteralPath $machine -Name $name -Value $proof[$name] }
            $what = "a repair beside $($proof.Keys -join ' and ')"
            Invoke-LastRepair $repair $arguments 2
            Assert ((Value $mine Aside) -eq $older -and (Value $mine Tries) -eq '1') "$what changed the record"
            Assert (Test-Path -LiteralPath "$older\ffmpeg.dll") "$what cleared the older version"
            Assert ([IO.File]::ReadAllBytes($engine)[0] -eq 0) "$what replaced the version there"
        }
        Set-ItemProperty -LiteralPath $mine -Name Whole -Value (Value $mine Id)
        Set-ItemProperty -LiteralPath $machine -Name Answer -Value (Value $mine Id)
        Invoke-Setup $repair $arguments
        Assert ((Get-Item -LiteralPath $engine).Length -gt 0 -and [IO.File]::ReadAllBytes($engine)[0] -eq 0) 'the repair replaced a version that is proven'
        Assert (-not (Test-Path -LiteralPath "$shared\ffmpeg.dll")) 'the repair brought the older version back'
        Assert (-not (Test-Path -LiteralPath $mine)) 'the repair left its record'
        Assert (-not (Test-Path -LiteralPath $older)) 'the repair left the older version'
        Assert-NoEntry 'A repair that is not needed'
        Remove-Item -LiteralPath $machine -Recurse
        Invoke-Setup $Setup "--updated /S /currentuser /D=$shared"
        Assert-Installed $shared 'The setup after a repair that is not needed'
        Invoke-Setup (Join-Path $shared 'Uninstall EVB Viewer.exe') "/S /currentuser _?=$shared"
        Remove-Item -LiteralPath $shared -Recurse -Force -ErrorAction SilentlyContinue
        Write-Host 'ok: a repair after a proof of the other scope'

        # An ordinary setup beside an unclear proof is cut between its two moves. The version
        # that was there is the way back, and the older one stays until a new one is proven.
        Set-Unjudged '/currentuser' $mine
        $library = Join-Path $shared 'vcruntime140.dll'
        Remove-Item -LiteralPath $library
        New-Item -Force $machine | Out-Null
        Set-ItemProperty -LiteralPath $machine -Name Whole -Value $shared
        Set-ItemProperty -LiteralPath $machine -Name WholeAt -Value "$([long](Value $mine Since) + 1)"
        # An earlier setup has left its second entry. It could be one of an older version.
        Set-ItemProperty -LiteralPath $runOnce -Name "!$id-setup-again" -Value 'cmd.exe /c exit'
        $process = Start-Launched $Setup "--updated /S /currentuser /D=$shared"
        $watch = [Diagnostics.Stopwatch]::StartNew()
        $moved = @()
        while ($moved.Count -eq 0 -and -not $process.HasExited -and $watch.Elapsed.TotalSeconds -lt 120) {
            $moved = @([IO.Directory]::GetDirectories($root, 'shared.old-*') | Where-Object { $_ -ne $older })
        }
        $process.Kill($true)
        $process.WaitForExit()
        Assert ($moved.Count -eq 1 -and (Value $mine Aside) -eq $moved[0]) 'the setup never moved the version there'
        if (Test-Path -LiteralPath $shared) {
            # It was killed after the second move: that one is undone.
            Move-Item -LiteralPath $shared $moved[0].Replace('.old-', '.new-')
        }
        Assert ($null -eq (Value $runOnce "!$id-setup-again")) 'the repair of an earlier setup would run too'
        $named = Value $mine Id
        # The repair fails too, and says nothing because another one follows.
        $entry = Value $runOnce "!$id-setup"
        Assert ($entry -match '^"(.+?)" (.+)$') 'the cut setup left no repair'
        $repair, $arguments = $Matches[1], $Matches[2]
        Remove-ItemProperty -LiteralPath $runOnce -Name "!$id-setup"
        [Scanner]::Start($library, '', '', '')
        Invoke-Setup $repair $arguments 2
        [Scanner]::End()
        Assert ([Scanner]::Taken) 'no file of the repaired version was taken'
        Assert ([IO.File]::ReadAllBytes($engine)[0] -eq 0) 'the version from before the cut did not return'
        Assert (-not (Test-Path -LiteralPath "$shared\ffmpeg.dll")) 'the older version returned after the cut'
        Assert (Test-Path -LiteralPath "$older\ffmpeg.dll") 'the older version went before a new one was proven'
        Assert ($named -and (Value $mine Id) -ceq $named) 'a repair made another record of it'
        $entry = Value $runOnce "!$id-setup-again"
        Assert ($entry -match '^"(.+?)" (.+)$') 'the failed repair left no next one'
        $repair, $arguments = $Matches[1], $Matches[2]
        Remove-ItemProperty -LiteralPath $runOnce -Name "!$id-setup-again"
        Invoke-Setup $repair $arguments
        Assert-Installed $shared 'The repair after a cut beside an unclear proof'
        Remove-Item -LiteralPath $machine -Recurse
        Invoke-Setup (Join-Path $shared 'Uninstall EVB Viewer.exe') "/S /currentuser _?=$shared"
        Remove-Item -LiteralPath $shared -Recurse -Force -ErrorAction SilentlyContinue
        Write-Host 'ok: a cut beside an unclear proof keeps both versions'

        # The other way round. An administrator does not follow a record of a user to
        # other folders: what it names stays, and stays recorded.
        $aside = "$shared.old-0000BEEF"
        New-Item -ItemType Directory -Force $aside | Out-Null
        Set-Content -LiteralPath "$aside\My notes.txt" -Value 'set aside'
        New-Item -Force "$mine\Folders" | Out-Null
        Set-ItemProperty -LiteralPath $mine -Name Folder -Value $shared
        Set-ItemProperty -LiteralPath $mine -Name Aside -Value $aside
        Set-ItemProperty -LiteralPath "$mine\Folders" -Name $aside -Value $shared
        if (-not (Test-Path -LiteralPath $runOnce)) { New-Item $runOnce | Out-Null }
        Set-ItemProperty -LiteralPath $runOnce -Name "!$id-setup" -Value 'cmd.exe /c exit'
        Invoke-Setup $Setup "/S /allusers /D=$shared"
        Assert ((Value "HKLM:\Software\$id" InstallLocation) -eq $shared) 'the setup for all users took another folder'
        Assert (Test-Path -LiteralPath (Join-Path $shared 'evb-engine.exe')) 'the setup for all users left no app'
        Assert ((Get-Item -LiteralPath $mine).ValueCount -eq 0) 'the record of the user stayed'
        Assert ((Value "$mine\Folders" $aside) -eq $shared) 'the folder of the user lost its record'
        Assert ((Get-Content -LiteralPath "$aside\My notes.txt") -eq 'set aside') 'the setup for all users moved a file of the user'
        Assert-NoEntry 'A setup for all users after one for the user'
        Write-Host 'ok: a setup for all users settles the one for the user'
    }
}
