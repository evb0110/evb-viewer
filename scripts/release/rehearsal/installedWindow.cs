// Input is restricted to a window of the expected installed binary. Keep the
// uninstall registry and the NSIS install directory on the disposable account.
using System;
using System.Collections.Generic;
using System.Diagnostics;
using System.Runtime.InteropServices;
using System.Threading;
using System.Windows.Automation;

public static class InstalledWindow {
    [StructLayout(LayoutKind.Sequential)] struct WinRect { public int Left, Top, Right, Bottom; }
    [StructLayout(LayoutKind.Sequential)] struct Point { public int X, Y; }
    [DllImport("user32.dll")] static extern bool ScreenToClient(IntPtr hwnd, ref Point p);
    [DllImport("user32.dll")] static extern bool GetClientRect(IntPtr hwnd, out WinRect r);
    [DllImport("user32.dll")] static extern uint GetWindowThreadProcessId(IntPtr hwnd, out int pid);
    [DllImport("kernel32.dll")] static extern uint GetCurrentThreadId();
    [DllImport("user32.dll")] static extern uint GetQueueStatus(uint flags);
    [DllImport("user32.dll")] static extern bool AttachThreadInput(uint from, uint to, bool attach);
    [DllImport("user32.dll")] static extern bool GetKeyboardState([Out] byte[] state);
    [DllImport("user32.dll")] static extern bool SetKeyboardState(byte[] state);
    [DllImport("user32.dll")] static extern uint MapVirtualKey(uint key, uint mode);
    [DllImport("user32.dll")] static extern bool PostMessage(IntPtr h, uint msg, IntPtr w, IntPtr l);
    static readonly Dictionary<string, int> Bindings = new Dictionary<string, int> {
        { "settings", 0xbc }, { "select-all", 0x41 }, { "save", 0x53 }, { "close", 0x57 },
        { "quit", 0x51 }, { "commit", 0x0d }, { "up", 0x26 }, { "down", 0x28 },
        { "tab", 0x09 }, { "enter", 0x0d }, { "escape", 0x1b }, { "end", 0x23 },
        { "space", 0x20 }, { "2", 0x32 }, { "3", 0x33 }, { "4", 0x34 }, { "note", 0x4e },
        { "u", 0x55 }, { "p", 0x50 }, { "d", 0x44 }, { "a", 0x41 }, { "t", 0x54 }, { "e", 0x45 }, { "s", 0x53 }
    };
    static readonly string[] ControlKeys = { "settings", "select-all", "save", "close", "quit", "commit", "note" };
    static InvalidOperationException Fail(string message) { return new InvalidOperationException(message); }
    static string Env(string name) { return Environment.GetEnvironmentVariable(name); }
    static string Role(AutomationElement e) { return e.Cached.ControlType == null ? "" : e.Cached.ControlType.ProgrammaticName; }
    static uint Owner(IntPtr hwnd, int pid) {
        int owner;
        uint thread = GetWindowThreadProcessId(hwnd, out owner);
        if (thread == 0 || owner != pid) throw Fail("Reader window changed");
        return thread;
    }
    static void Post(IntPtr hwnd, int pid, uint message, int key, int data) {
        Owner(hwnd, pid);
        if (!PostMessage(hwnd, message, (IntPtr)key, (IntPtr)data)) throw Fail("Reader input failed");
    }
    static void Place(IntPtr hwnd, int pid) {
        WinRect r;
        Owner(hwnd, pid);
        if (!GetClientRect(hwnd, out r) || r.Right < 400 || r.Bottom < 300) throw Fail("Reader bounds");
        Click(hwnd, pid, r.Right / 2, r.Bottom * 3 / 5, false);
    }
    static void Click(IntPtr hwnd, int pid, int x, int y, bool screen) {
        Owner(hwnd, pid);
        Point p = new Point { X = x, Y = y };
        WinRect r;
        if ((screen && !ScreenToClient(hwnd, ref p)) || !GetClientRect(hwnd, out r) ||
            p.X < 0 || p.Y < 0 || p.X >= r.Right || p.Y >= r.Bottom) throw Fail("Outside reader");
        int point = (p.Y << 16) | p.X;
        Post(hwnd, pid, 0x200, 0, point); Post(hwnd, pid, 0x201, 1, point); Post(hwnd, pid, 0x202, 0, point);
        Thread.Sleep(300);
    }
    static void Key(IntPtr hwnd, int pid, int key, bool control, bool shift) {
        uint target = Owner(hwnd, pid), current = GetCurrentThreadId();
        GetQueueStatus(0x1FF);
        if (!AttachThreadInput(current, target, true)) throw Fail("Cannot join reader input queue");
        try {
            byte[] saved = new byte[256], state = new byte[256];
            if (!GetKeyboardState(saved)) throw Fail("Cannot read key state");
            if (control) state[0x11] = state[0xa2] = 128;
            if (shift) state[0x10] = state[0xa0] = 128;
            if (!SetKeyboardState(state)) throw Fail("Cannot set key state");
            try {
                int bits = 1 | ((int)MapVirtualKey((uint)key, 0) << 16) | (key == 0x23 || key == 0x26 || key == 0x28 ? 1 << 24 : 0);
                Post(hwnd, pid, 0x100, key, bits); Post(hwnd, pid, 0x101, key, bits | (3 << 30));
                Thread.Sleep(150);
            } finally { if (!SetKeyboardState(saved)) throw Fail("Cannot restore key state"); }
        } finally { AttachThreadInput(current, target, false); }
    }
    static int Run(string[] args) {
        if (args.Length < 1 || string.IsNullOrEmpty(args[0])) throw Fail("Expected reader executable path");
        bool stable = Env("EVB_INSTALLED_UPDATE_CHECK") == "true";
        if (Env("RUNNER_ENVIRONMENT") != "github-hosted" || Env("RUNNER_OS") != "Windows" ||
            (!stable && (Env("EVB_RELEASE_DESKTOP") != "rehearsal" || Env("EVB_RELEASE_DRY_RUN") != "true")))
            throw Fail("Expected a disposable Windows rehearsal runner");
        Process process = null;
        foreach (Process candidate in Process.GetProcessesByName(stable ? "EVB Viewer" : "evb-viewer-next")) {
            string path = null;
            IntPtr handle = IntPtr.Zero;
            try { path = candidate.MainModule.FileName; handle = candidate.MainWindowHandle; } catch { }
            if (string.Equals(path, args[0], StringComparison.OrdinalIgnoreCase) && handle != IntPtr.Zero) {
                if (process != null) { candidate.Dispose(); process.Dispose(); throw Fail("Multiple installed reader windows"); }
                process = candidate;
            } else candidate.Dispose();
        }
        if (process == null) { Console.WriteLine(0); return 0; }
        try {
            using (Process self = Process.GetCurrentProcess())
                if (process.SessionId != self.SessionId) throw Fail("Wrong reader session");
            IntPtr window = process.MainWindowHandle;
            int colon;
            if (stable && args.Length == 2 && (colon = args[1].IndexOf(':')) >= 0) {
                string verb = args[1].Substring(0, colon), label = args[1].Substring(colon + 1);
                CacheRequest cache = new CacheRequest();
                cache.Add(AutomationElement.NameProperty);
                cache.Add(AutomationElement.ControlTypeProperty);
                cache.Add(AutomationElement.BoundingRectangleProperty);
                AutomationElementCollection nodes;
                using (cache.Activate())
                    nodes = AutomationElement.FromHandle(window).FindAll(TreeScope.Descendants, Condition.TrueCondition);
                if (verb == "names") {
                    foreach (AutomationElement e in nodes) Console.WriteLine(Role(e) + " " + e.Cached.Name);
                    return 0;
                }
                AutomationElement target = null;
                foreach (AutomationElement e in nodes) {
                    string text = e.Cached.Name ?? "", role = Role(e);
                    if (verb == "see" && text.Contains(label)) { target = e; break; }
                    if (verb == "press" && role == "ControlType.Button" && string.Equals(text, label, StringComparison.OrdinalIgnoreCase)) target = e;
                    if (verb == "tab" && role == "ControlType.TabItem" && (string.Equals(text, label, StringComparison.OrdinalIgnoreCase) || text.StartsWith(label + ",", StringComparison.Ordinal))) target = e;
                }
                if (target == null) { Console.WriteLine(0); return 0; }
                if (verb == "see") { Console.WriteLine(process.Id); return 0; }
                System.Windows.Rect click = target.Current.BoundingRectangle;
                if (click.IsEmpty || click.Width <= 0 || click.Height <= 0) throw Fail("Empty reader control");
                double dx = verb == "tab" ? Math.Min(30.0, click.Width / 2.0) : click.Width / 2.0;
                Click(window, process.Id, (int)Math.Round(click.Left + dx), (int)Math.Round(click.Top + click.Height / 2.0), true);
                Console.WriteLine(process.Id);
                return 0;
            }
            for (int i = 1; i < args.Length; i++) {
                string key = args[i];
                if (process.HasExited) throw Fail("Reader exited during input");
                int code;
                if (key == "place") Place(window, process.Id);
                else if (Bindings.TryGetValue(key, out code)) Key(window, process.Id, code, Array.IndexOf(ControlKeys, key) >= 0, key == "note");
                else throw Fail("Unknown reader key " + key);
            }
            Console.WriteLine(process.Id);
            return 0;
        } finally { process.Dispose(); }
    }
    public static int Main(string[] args) {
        try { return Run(args); }
        catch (Exception ex) { Console.Error.WriteLine(ex.Message); return 1; }
    }
}
