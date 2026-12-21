/**
 * Window captures of the native pilot for the M07 page check, one route per
 * lane. Each returns the window's client area in device pixels, exactly the
 * size of the painted frame, or throws. Nothing here moves input or focus.
 */
import { execFile } from 'node:child_process';
import { mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { promisify } from 'node:util';
import { createCanvas, loadImage, type Image } from '@napi-rs/canvas';
import * as v from 'valibot';
import { assertNever } from '@contracts/assertNever';
import type { TPilotLane } from '@scripts/diagnostics/desktopBaselinePilot';

const exec = promisify(execFile);

export interface IClientCrop {
    left: number;
    top: number;
    width: number;
    height: number;
}

export interface IWindowCapture {
    image: Image;
    /** Device-pixel offset of the client area's origin inside `image`. */
    origin: { x: number; y: number };
}

type TFrameSize = readonly [number, number];

function exactly(image: Image, size: TFrameSize): IWindowCapture {
    if (image.width !== size[0] || image.height !== size[1]) {
        throw new Error('Window capture dimensions differ from the painted frame');
    }
    return { image, origin: { x: 0, y: 0 } };
}

/** Logical position of the borderless window on BGK's KWin screen. */
const KWIN_ORIGIN = { x: 40, y: 40 } as const;

const kwinRectSchema = v.object({
    x: v.pipe(v.number(), v.finite()),
    y: v.pipe(v.number(), v.finite()),
    width: v.pipe(v.number(), v.finite(), v.minValue(1)),
    height: v.pipe(v.number(), v.finite(), v.minValue(1)),
});

const kwinWindowGeometrySchema = v.object({
    frame: kwinRectSchema,
    client: kwinRectSchema,
    buffer: kwinRectSchema,
});

export type TKwinWindowGeometry = v.InferOutput<typeof kwinWindowGeometrySchema>;

function formatJournalSince(date: Date) {
    const pad = (n: number) => String(n).padStart(2, '0');
    return `${date.getFullYear()}-${pad(date.getMonth() + 1)}-${pad(date.getDate())} ${pad(date.getHours())}:${pad(date.getMinutes())}:${pad(date.getSeconds())}`;
}

export function parseKwinGeometryLog(logOutput: string, tag: string): TKwinWindowGeometry | null {
    const prefix = `${tag} `;
    const entries = logOutput.split('\n').flatMap((line) => {
        const idx = line.indexOf(prefix);
        if (idx < 0) {
            return [];
        }
        const value = line.slice(idx + prefix.length).trim();
        return value.length > 0 ? [value] : [];
    });
    if (!entries.includes('end')) {
        return null;
    }
    const payload = entries.findLast((line) => line !== 'end');
    if (!payload) {
        return null;
    }
    return v.parse(kwinWindowGeometrySchema, JSON.parse(payload));
}

/**
 * Choose the KWin geometry rectangle whose device-pixel extent matches the
 * painted GPUI viewport (`size`). Under client-side decorations
 * (`_GTK_FRAME_EXTENTS` on X11 or `xdg_surface.set_window_geometry` on
 * Wayland), `frameGeometry` excludes the transparent shadow inset while
 * `bufferGeometry` / `clientGeometry` spans the full painted GPUI viewport
 * buffer in which `pages[].rect` coordinates are expressed.
 */
export function resolveKwinCaptureOrigin(
    geometry: TKwinWindowGeometry,
    size: TFrameSize,
    scale: number,
    image: { readonly width: number; readonly height: number },
): { x: number; y: number } {
    const candidates = [geometry.buffer, geometry.client, geometry.frame] as const;
    const matched = candidates.find(
        (rect) => Math.abs(Math.round(rect.width * scale) - size[0]) <= 2 && Math.abs(Math.round(rect.height * scale) - size[1]) <= 2,
    );
    if (!matched) {
        throw new Error(
            `KWin window geometry does not match painted frame ${size[0]}x${size[1]} ` +
                `(buffer=${Math.round(geometry.buffer.width * scale)}x${Math.round(geometry.buffer.height * scale)}, ` +
                `client=${Math.round(geometry.client.width * scale)}x${Math.round(geometry.client.height * scale)}, ` +
                `frame=${Math.round(geometry.frame.width * scale)}x${Math.round(geometry.frame.height * scale)})`,
        );
    }
    const origin = { x: Math.round(matched.x * scale), y: Math.round(matched.y * scale) };
    if (origin.x < 0 || origin.y < 0 || origin.x + size[0] > image.width || origin.y + size[1] > image.height) {
        throw new Error('Placed window lies outside the screen capture');
    }
    return origin;
}

async function runKwinScript(name: string, source: string) {
    const dir = mkdtempSync(join(process.env.TMPDIR ?? tmpdir(), 'm07-kwin-'));
    const file = join(dir, `${name}.js`);
    writeFileSync(file, source);
    try {
        await exec('qdbus6', ['org.kde.KWin', '/Scripting', 'org.kde.kwin.Scripting.loadScript', file, name], { timeout: 5000 });
        await exec('qdbus6', ['org.kde.KWin', '/Scripting', 'org.kde.kwin.Scripting.start'], { timeout: 5000 });
    } finally {
        await exec('qdbus6', ['org.kde.KWin', '/Scripting', 'org.kde.kwin.Scripting.unloadScript', name], { timeout: 5000 }).catch(
            () => undefined,
        );
        rmSync(dir, { recursive: true, force: true });
    }
}

async function queryKwinWindowGeometry(pid: number): Promise<TKwinWindowGeometry> {
    const tag = `m07-geom-${pid}-${Date.now()}`;
    const since = formatJournalSince(new Date(Date.now() - 2000));
    await runKwinScript(
        tag,
        `function out(text) { print("${tag} " + text); }
for (const w of workspace.windowList()) {
    if (w.pid === ${pid} && w.normalWindow) {
        out(JSON.stringify({
            frame: { x: w.frameGeometry.x, y: w.frameGeometry.y, width: w.frameGeometry.width, height: w.frameGeometry.height },
            client: { x: w.clientGeometry.x, y: w.clientGeometry.y, width: w.clientGeometry.width, height: w.clientGeometry.height },
            buffer: { x: w.bufferGeometry.x, y: w.bufferGeometry.y, width: w.bufferGeometry.width, height: w.bufferGeometry.height },
        }));
    }
}
out("end");`,
    );
    for (let attempt = 0; attempt < 20; attempt += 1) {
        const { stdout } = await exec('journalctl', ['--user', '--since', since, '--no-pager', '-o', 'cat'], { timeout: 10000 });
        const geometry = parseKwinGeometryLog(stdout, tag);
        if (geometry) {
            return geometry;
        }
        await new Promise((resolve) => setTimeout(resolve, 100));
    }
    throw new Error(`KWin did not report window geometry for pid ${pid}`);
}

/**
 * Linux, X11 and Wayland alike: KWin strips any server-side frame and moves
 * the window to a known point once per session without resizing client-side
 * decorated windows, then reports the live buffer/client/frame geometry so the
 * capture crops from the real painted viewport origin. The screen capture is
 * KWin's composited output, what the user sees. A Wayland client cannot read
 * its own place on screen, and under Xwayland `import` reads the X server's
 * copy of the window, which lagged the presented frame after a DjVu jump
 * (M07 P05).
 */
function kwinCapture() {
    let placed = false;
    let cachedGeometry: { geometry: TKwinWindowGeometry; size: TFrameSize } | null = null;
    return async (pid: number, size: TFrameSize, scale: number): Promise<IWindowCapture> => {
        if (!placed) {
            await runKwinScript(
                `m07-place-${pid}`,
                `for (const w of workspace.windowList()) {
    // GPUI sets _NET_WM_PID on X11. The caption names the open document.
    if (w.pid === ${pid} && w.normalWindow) {
        const insetX = Math.max(0, w.frameGeometry.x - w.bufferGeometry.x);
        const insetY = Math.max(0, w.frameGeometry.y - w.bufferGeometry.y);
        const width = Math.min(w.frameGeometry.width, w.clientGeometry.width);
        const height = Math.min(w.frameGeometry.height, w.clientGeometry.height);
        if (w.frameGeometry.width > w.clientGeometry.width || w.frameGeometry.height > w.clientGeometry.height) {
            w.noBorder = true;
        }
        w.frameGeometry = {
            x: Math.max(${KWIN_ORIGIN.x}, insetX + 16),
            y: Math.max(${KWIN_ORIGIN.y}, insetY + 16),
            width,
            height,
        };
    }
}`,
            );
            placed = true;
            cachedGeometry = null;
            // One compositor frame for the move. The window content is unchanged.
            await new Promise((resolve) => setTimeout(resolve, 500));
        }
        if (!cachedGeometry || cachedGeometry.size[0] !== size[0] || cachedGeometry.size[1] !== size[1]) {
            const geometry = await queryKwinWindowGeometry(pid);
            cachedGeometry = { geometry, size };
        }
        const dir = mkdtempSync(join(process.env.TMPDIR ?? tmpdir(), 'm07-shot-'));
        const file = join(dir, 'screen.png');
        try {
            await exec('spectacle', ['-b', '-n', '-f', '-o', file], { timeout: 15000 });
            const image = await loadImage(readFileSync(file));
            const origin = resolveKwinCaptureOrigin(cachedGeometry.geometry, size, scale, image);
            return { image, origin };
        } finally {
            rmSync(dir, { recursive: true, force: true });
        }
    };
}

const WINDOWS_CAPTURE = String.raw`param([int]$TargetPid, [string]$Out)
$ErrorActionPreference = 'Stop'
Add-Type -AssemblyName System.Drawing
Add-Type -TypeDefinition @'
using System; using System.Runtime.InteropServices;
public static class M07Capture {
    [StructLayout(LayoutKind.Sequential)] public struct RECT { public int L, T, R, B; }
    [StructLayout(LayoutKind.Sequential)] public struct POINT { public int X, Y; }
    [DllImport("user32.dll")] public static extern bool SetProcessDPIAware();
    [DllImport("user32.dll")] public static extern bool GetClientRect(IntPtr h, out RECT r);
    [DllImport("user32.dll")] public static extern bool ClientToScreen(IntPtr h, ref POINT p);
    [DllImport("user32.dll")] public static extern bool IsIconic(IntPtr h);
}
'@
[void][M07Capture]::SetProcessDPIAware()
$process = Get-Process -Id $TargetPid
$hwnd = $process.MainWindowHandle
if ($hwnd -eq [IntPtr]::Zero -or [M07Capture]::IsIconic($hwnd)) { throw 'No visible pilot window' }
$rect = New-Object M07Capture+RECT
if (-not [M07Capture]::GetClientRect($hwnd, [ref]$rect)) { throw 'GetClientRect failed' }
$origin = New-Object M07Capture+POINT
if (-not [M07Capture]::ClientToScreen($hwnd, [ref]$origin)) { throw 'ClientToScreen failed' }
$bitmap = New-Object System.Drawing.Bitmap ($rect.R - $rect.L), ($rect.B - $rect.T)
$graphics = [System.Drawing.Graphics]::FromImage($bitmap)
try { $graphics.CopyFromScreen($origin.X, $origin.Y, 0, 0, $bitmap.Size) } finally { $graphics.Dispose() }
$bitmap.Save($Out, [System.Drawing.Imaging.ImageFormat]::Png)
$bitmap.Dispose()
`;

/** Windows: the desktop's composed pixels under the client area. */
async function captureWindows(pid: number, size: TFrameSize): Promise<IWindowCapture> {
    const dir = mkdtempSync(join(process.env.TMPDIR ?? tmpdir(), 'm07-shot-'));
    const script = join(dir, 'capture.ps1');
    const file = join(dir, 'client.png');
    writeFileSync(script, WINDOWS_CAPTURE);
    try {
        await exec(
            'powershell.exe',
            ['-NoProfile', '-NonInteractive', '-ExecutionPolicy', 'Bypass', '-File', script, '-TargetPid', String(pid), '-Out', file],
            { timeout: 30000, windowsHide: true },
        );
        return exactly(await loadImage(readFileSync(file)), size);
    } finally {
        rmSync(dir, { recursive: true, force: true });
    }
}

const MACOS_CAPTURE = String.raw`import AppKit
import ScreenCaptureKit

@MainActor
func capture() async throws {
    let arguments = CommandLine.arguments
    guard arguments.count == 4, let pid = Int32(arguments[1]), let scale = Double(arguments[2]) else { exit(2) }
    // Connect this command-line process to WindowServer before ScreenCaptureKit
    // queries the current windows. It has no NSApplication event loop.
    let session = CGSessionCopyCurrentDictionary() as? [String: Any]
    guard session?["kCGSSessionOnConsoleKey"] as? Bool == true,
          session?["kCGSessionLoginDoneKey"] as? Bool == true,
          session?["CGSSessionScreenIsLocked"] as? Bool != true,
          CGDisplayIsActive(CGMainDisplayID()) != 0, !NSScreen.screens.isEmpty
    else { print("No active WindowServer session"); exit(5) }
    let content = try await SCShareableContent.excludingDesktopWindows(true, onScreenWindowsOnly: true)
    let owned = content.windows.filter { $0.owningApplication?.processID == pid && $0.windowLayer == 0 }
    guard owned.count == 1 else { print("windows=\(owned.count)"); exit(3) }
    let window = owned[0]
    let config = SCStreamConfiguration()
    config.width = Int((window.frame.width * scale).rounded())
    config.height = Int((window.frame.height * scale).rounded())
    config.colorSpaceName = CGColorSpace.sRGB
    config.showsCursor = false
    config.ignoreShadowsSingleWindow = true
    let image = try await SCScreenshotManager.captureImage(contentFilter: SCContentFilter(desktopIndependentWindow: window), configuration: config)
    guard let png = NSBitmapImageRep(cgImage: image).representation(using: .png, properties: [:]) else { exit(4) }
    try png.write(to: URL(fileURLWithPath: arguments[3]))
}
@main
struct Capture {
    static func main() async {
        do { try await capture() } catch { print(error); exit(1) }
    }
}
`;

/** macOS: ScreenCaptureKit's image of the titled window. The client area is its bottom part. */
let macosHelper: Promise<string> | null = null;

function macosCapture() {
    const build = async () => {
        const dir = mkdtempSync(join(process.env.TMPDIR ?? tmpdir(), 'm07-capture-'));
        writeFileSync(join(dir, 'capture.swift'), MACOS_CAPTURE);
        await exec('swiftc', ['-O', '-parse-as-library', '-o', join(dir, 'capture'), join(dir, 'capture.swift')], { timeout: 300000 });
        return join(dir, 'capture');
    };
    return async (pid: number, size: TFrameSize, scale: number): Promise<IWindowCapture> => {
        macosHelper ??= build();
        const dir = mkdtempSync(join(process.env.TMPDIR ?? tmpdir(), 'm07-shot-'));
        const file = join(dir, 'window.png');
        try {
            await exec(await macosHelper, [String(pid), String(scale), file], { timeout: 30000 });
            const image = await loadImage(readFileSync(file));
            if (image.width !== size[0] || image.height < size[1]) {
                throw new Error('Window capture dimensions differ from the painted frame');
            }
            return { image, origin: { x: 0, y: image.height - size[1] } };
        } finally {
            rmSync(dir, { recursive: true, force: true });
        }
    };
}

/** One capture route per lane, chosen once per application under test. */
export function windowCapture(target: TPilotLane): (pid: number, size: TFrameSize, scale: number) => Promise<IWindowCapture> {
    switch (target.platform) {
        case 'linux':
            return kwinCapture();
        case 'win32':
            return captureWindows;
        case 'darwin':
            return macosCapture();
        default:
            return assertNever(target);
    }
}

/** Crop a page region, in client device pixels, out of a checked capture. */
export function cropClient({ image, origin }: IWindowCapture, crop: IClientCrop) {
    const canvas = createCanvas(crop.width, crop.height);
    canvas.getContext('2d').drawImage(image, -(origin.x + crop.left), -(origin.y + crop.top));
    return canvas.encode('png');
}
