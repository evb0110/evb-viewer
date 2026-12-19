/** M07 native child. Only this process owns its inherited command and event pipes. */
import { spawn, type ChildProcessWithoutNullStreams } from 'node:child_process';
import { once } from 'node:events';
import { existsSync, realpathSync } from 'node:fs';
import { dirname, join } from 'node:path';
import { createInterface } from 'node:readline';
import * as v from 'valibot';
import { resolveBenchmarkEvbEngineBinary } from '@scripts/lib/ocrLanguageBenchmarkEngine';
import { pilotDisplay, type TPilotLane } from '@scripts/diagnostics/desktopBaselinePilot';
import { cropClient, windowCapture } from '@scripts/diagnostics/desktopBaselineNativeCapture';
import { killSpawnedProcessTree } from '@scripts/electron-run/electronRunProcessTree';
import { readProcessStartEpochMs } from '@scripts/diagnostics/processTreeMemory';
import type { IAppSession, IAppUnderTest, IVisualSample } from '@scripts/diagnostics/desktopBaselineElectronApp';

const now = () => performance.timeOrigin + performance.now();
const number = v.pipe(v.number(), v.finite());
const natural = v.pipe(number, v.integer(), v.minValue(0));
const positive = v.pipe(natural, v.minValue(1));
const rect = v.tuple([v.pipe(number, v.integer()), v.pipe(number, v.integer()), positive, positive]);
const wheel = v.object({ x: number, y: number, dx: number, dy: number, zoom: v.boolean() });
const paint = v.object({
    event: v.literal('paint'),
    at: number,
    input: natural,
    shell: v.boolean(),
    first: v.boolean(),
    failed: v.boolean(),
    displayServer: v.picklist(['x11', 'wayland', 'windows', 'macos']),
    backend: v.picklist(['vulkan', 'gl', 'direct3d11', 'metal']),
    adapter: v.pipe(v.string(), v.nonEmpty()),
    software: v.boolean(),
    size: v.tuple([positive, positive]),
    viewport: rect,
    scale: v.pipe(number, v.minValue(Number.EPSILON)),
    pageCount: natural,
    currentPage: positive,
    zoom: v.nullable(number),
    fit: v.boolean(),
    scroll: v.object({ top: number, left: number }),
    pages: v.pipe(v.array(v.object({ page: positive, rect, state: v.picklist(['ready', 'stale', 'blank']) })), v.maxLength(512)),
});
const event = v.variant('event', [paint, v.object({ event: v.literal('ack'), id: positive, at: number, wheel: v.nullable(wheel) })]);
type TPaint = v.InferOutput<typeof paint>;
type TWheel = v.InferOutput<typeof wheel>;
type TCommand =
    { cmd: 'clock' | 'fitWidth' } | { cmd: 'zoom'; factor: number } | { cmd: 'jump'; page: number } | ({ cmd: 'wheel' } & TWheel);

export function readPilotEvent(line: string) {
    if (line.length > 65536) {
        throw new Error('Oversized pilot event');
    }
    return v.parse(event, JSON.parse(line));
}

/** Device coordinates in the X11 client window. A small sliver is not a ready page. */
export function visiblePilotPage(frame: TPaint, target: number) {
    const entry = frame.pages.find(({ page }) => page === target);
    if (entry?.state !== 'ready') {
        return null;
    }
    const [x, y, width, height] = entry.rect;
    const [vx, vy, vw, vh] = frame.viewport;
    const left = Math.max(vx, x);
    const top = Math.max(vy, y);
    const right = Math.min(x + width, vx + vw);
    const bottom = Math.min(y + height, vy + vh);
    if (
        left < 0 ||
        top < 0 ||
        right > frame.size[0] ||
        bottom > frame.size[1] ||
        right - left < 8 * frame.scale ||
        bottom - top < Math.min(height, vh) / 2
    ) {
        return null;
    }
    return {
        left,
        top,
        width: right - left,
        height: bottom - top,
        pageFraction: { left: (left - x) / width, right: (right - x) / width, top: (top - y) / height, bottom: (bottom - y) / height },
    };
}

export function checkPilotWheel(request: TWheel, observed: TWheel | null) {
    if (
        !observed ||
        observed.dx !== request.dx ||
        observed.dy !== request.dy ||
        observed.zoom !== request.zoom ||
        Math.abs(observed.x - request.x) > 0.00001 ||
        Math.abs(observed.y - request.y) > 0.00001
    ) {
        throw new Error('Viewport did not receive the requested wheel delta, modifier and anchor');
    }
}

/** Cmd zooms 2.5 times faster on macOS, in the viewer as in Electron. */
const WHEEL_ZOOM_GAIN = process.platform === 'darwin' ? 2.5 : 1;

/** Validate the resulting paints without inserting extra waits into M01's fixed cadence. */
export function checkPilotReplay(
    commands: readonly { id: number; input: TCommand }[],
    paints: readonly TPaint[],
    gain: number = WHEEL_ZOOM_GAIN,
) {
    const travel = new Set<string>();
    const expected = new Set<string>();
    let prior = paints.findLast((frame) => frame.input === 0);
    for (const { id, input } of commands) {
        const frames = paints.filter((frame) => frame.input === id);
        const last = frames.at(-1);
        if ((input.cmd === 'zoom' && (last?.zoom !== input.factor || last.fit)) || (input.cmd === 'fitWidth' && !last?.fit)) {
            throw new Error('Missing absolute zoom or fit paint');
        }
        if (input.cmd === 'wheel') {
            if (input.zoom) {
                if (
                    !prior?.zoom ||
                    !last?.zoom ||
                    last.fit ||
                    Math.abs(last.zoom / prior.zoom - Math.exp(-input.dy * gain * 0.0016)) > 0.00001
                ) {
                    throw new Error('Wrong modifier-wheel zoom');
                }
            } else {
                const axis = input.dx ? 'left' : 'top';
                const direction = Math.sign(input.dx || input.dy);
                const key = `${axis}:${direction}`;
                expected.add(key);
                if (last && prior && Math.sign(last.scroll[axis] - prior.scroll[axis]) === direction) {
                    travel.add(key);
                }
            }
        }
        prior = last ?? prior;
    }
    if (expected.size !== travel.size) {
        throw new Error('Missing forward or reverse travel');
    }
}

type TCapture = ReturnType<typeof windowCapture>;

async function captureWindow(capture: TCapture, pid: number, frame: TPaint, page: number) {
    const crop = visiblePilotPage(frame, page);
    if (!crop) {
        throw new Error('No dominant committed page to capture');
    }
    const started = now();
    const shot = await capture(pid, frame.size, frame.scale);
    const ended = now();
    return {
        timing: { page, paintEpochMs: frame.at, captureStartEpochMs: started, captureEndEpochMs: ended, crop },
        capture: { png: await cropClient(shot, crop), pageFraction: crop.pageFraction },
    };
}

async function bounded<T>(operation: Promise<T>, timeout: number, name: string) {
    let timer: ReturnType<typeof setTimeout> | undefined;
    try {
        return await Promise.race([
            operation,
            new Promise<never>((_, reject) => {
                timer = setTimeout(() => reject(new Error(`Native ${name} timeout`)), timeout);
            }),
        ]);
    } finally {
        clearTimeout(timer);
    }
}

async function attach(child: ChildProcessWithoutNullStreams, pid: number, capture: TCapture): Promise<IAppSession> {
    const processStartEpochMs = await readProcessStartEpochMs(pid);
    const lines = createInterface({ input: child.stdout })[Symbol.asyncIterator]();
    const samples: IVisualSample[] = [];
    const paints: TPaint[] = [];
    const captures: Array<Awaited<ReturnType<typeof captureWindow>>['timing']> = [];
    const commands: Array<{ id: number; input: TCommand; at: number; observed: TWheel | null }> = [];
    let last: TPaint | undefined;
    let shell: number | undefined;
    let first: number | undefined;
    let sequence = 0;
    let input = 0;
    let tracing = false;
    let previous = 0;
    let events = 0;
    const next = async () => {
        const line = await lines.next();
        if (line.done || ++events > 40000) {
            throw new Error('Native diagnostic stream ended or exceeded its bound');
        }
        const item = readPilotEvent(line.value);
        if (item.at < previous) {
            throw new Error('Native clock went backwards');
        }
        previous = item.at;
        if (item.event === 'paint') {
            if (item.failed || item.input !== input) {
                throw new Error('Native document failed or paint has the wrong input sequence');
            }
            paints.push(item);
            if (item.shell) {
                shell ??= item.at;
            }
            if (item.first) {
                if (first !== undefined || item.currentPage !== 1 || !visiblePilotPage(item, 1)) {
                    throw new Error('Invalid first-correct-page signal');
                }
                first = item.at;
            }
            if (tracing) {
                samples.push({
                    atEpochMs: item.at,
                    scroll: item.scroll,
                    visible: item.pages.map(({ page }) => page),
                    blank: !item.pages.length
                        ? [item.currentPage]
                        : item.pages.filter(({ state }) => state === 'blank').map(({ page }) => page),
                    stale: item.pages.filter(({ state }) => state === 'stale').map(({ page }) => page),
                });
            }
            last = item;
        }
        return item;
    };
    const request = async (command: TCommand) => {
        const id = ++sequence;
        child.stdin.write(`${JSON.stringify({ id, input: command })}\n`);
        for (;;) {
            const item = await next();
            if (item.event !== 'ack') {
                continue;
            }
            if (item.id !== id) {
                throw new Error('Out-of-order native acknowledgement');
            }
            if (command.cmd === 'wheel') {
                checkPilotWheel(command, item.wheel);
            }
            if (command.cmd !== 'wheel' && item.wheel) {
                throw new Error('Unexpected external wheel input');
            }
            if (command.cmd !== 'clock') {
                input = id;
                commands.push({ id, input: command, at: item.at, observed: item.wheel });
            }
            return item.at;
        }
    };
    const clock = () => bounded(request({ cmd: 'clock' }), 5000, 'clock');
    // Startup may include a blocking initial open. It counts from OS creation, never from handshake.
    await bounded(request({ cmd: 'clock' }), 90000, 'startup');
    const calibration: Array<{ rtt: number; offset: number }> = [];
    for (let i = 0; i < 5; i++) {
        const start = now();
        const at = await clock();
        const end = now();
        calibration.push({ rtt: end - start, offset: at - (start + end) / 2 });
    }
    const clockOffsetMs = calibration.sort((a, b) => a.rtt - b.rtt)[0]!.offset;
    const frame = () => {
        if (!last || last.input !== input) {
            throw new Error('No paint for the last input');
        }
        return last;
    };
    const until = async (read: () => number | undefined) => {
        for (;;) {
            const result = read();
            if (result !== undefined) {
                return result;
            }
            if ((await next()).event !== 'paint') {
                throw new Error('Unexpected native acknowledgement');
            }
        }
    };
    let aborted = false;
    const duringTrace = async <T>(operation: Promise<T>, timeout: number, label: string) => {
        try {
            return await bounded(operation, timeout, label);
        } catch (error) {
            // No subsequent read may race a timed-out stream consumer.
            aborted = true;
            throw error;
        }
    };
    const wait = (test: (item: TPaint) => boolean, timeout: number) =>
        duringTrace(
            until(() => (last && last.input === input && test(last) ? last.at : undefined)),
            timeout,
            'paint',
        );
    const send = async (command: TCommand) => {
        await duringTrace(request(command), 5000, 'input');
    };
    const pause = async (enabled: boolean) => {
        const at = await clock();
        tracing = enabled;
        return at;
    };
    return {
        rootPid: pid,
        processStartEpochMs,
        clockOffsetMs,
        waitForShellSignal: (timeout) =>
            bounded(
                until(() => shell),
                timeout,
                'interactive shell',
            ),
        waitForFirstPageSignal: (timeout) =>
            bounded(
                until(() => first),
                timeout,
                'first page',
            ),
        waitForPageReady: (page, timeout) => wait((item) => item.currentPage === page && visiblePilotPage(item, page) !== null, timeout),
        waitForViewSettled: (timeout) =>
            wait((item) => item.pages.length > 0 && item.pages.every(({ state }) => state === 'ready'), timeout),
        pageCount: async () => frame().pageCount,
        async capturePage(page) {
            await clock();
            const result = await captureWindow(capture, pid, frame(), page);
            captures.push(result.timing);
            return result.capture;
        },
        async startVisualTrace() {
            await pause(true);
        },
        pauseVisualTrace: () => pause(false),
        resumeVisualTrace: () => pause(true),
        async stopVisualTrace() {
            if (!aborted) {
                await pause(false);
            }
            return samples;
        },
        wheel: ({ deltaX = 0, deltaY = 0, zoomModifier = false, atFraction = { x: 0.5, y: 0.5 } }) =>
            send({ cmd: 'wheel', dx: deltaX, dy: deltaY, zoom: zoomModifier, ...atFraction }),
        setZoom: (factor) => send({ cmd: 'zoom', factor }),
        fitWidth: () => send({ cmd: 'fitWidth' }),
        goToPage: (page) => send({ cmd: 'jump', page }),
        async describe() {
            const { displayServer, backend, adapter, software, viewport, scale, currentPage, zoom, fit } = frame();
            checkPilotReplay(commands, paints);
            return {
                displayServer,
                backend,
                adapter,
                software,
                viewport,
                scale,
                currentPage,
                zoom,
                fit,
                timingSource: 'gpui-canvas-paint',
                calibration,
                commands: [...commands],
                captures: [...captures],
                paints: paints.map(({ at, input, currentPage, scroll, zoom, fit, pages }) => ({
                    at,
                    input,
                    currentPage,
                    scroll,
                    zoom,
                    fit,
                    pages,
                })),
            };
        },
        async stop() {
            try {
                if (child.exitCode !== null || child.signalCode !== null) {
                    throw new Error('Native process exited before shutdown');
                }
                const exited = once(child, 'exit');
                child.stdin.end(`${JSON.stringify({ id: ++sequence, input: { cmd: 'close' } })}\n`);
                const [code] = await bounded(exited, 5000, 'shutdown');
                if (code !== 0) {
                    throw new Error('Native process did not exit cleanly');
                }
            } finally {
                if (child.exitCode === null && child.signalCode === null) {
                    await killSpawnedProcessTree(child, 1000);
                }
            }
        },
    };
}

type TRenderer = Extract<TPilotLane, { platform: 'linux' }>['renderer'];

/** Mesa overrides belong to the pilot child only. Verify the selected device independently. */
function pilotEnvironment(renderer: TRenderer) {
    if (renderer === 'default') {
        return process.env;
    }
    if (renderer === 'llvmpipe') {
        return {
            ...process.env,
            VK_DRIVER_FILES: '/dev/null',
            VK_ICD_FILENAMES: '/dev/null',
            LIBGL_ALWAYS_SOFTWARE: '1',
            GALLIUM_DRIVER: 'llvmpipe',
        };
    }
    const driver = ['/usr/share/vulkan/icd.d/lvp_icd.json', '/usr/share/vulkan/icd.d/lvp_icd.x86_64.json'].find(existsSync);
    if (!driver) {
        throw new Error('Missing Mesa lavapipe ICD');
    }
    // GPUI enumerates Vulkan and GL together and ranks an integrated GPU above any CPU
    // adapter, so GL must be software too or hardware GL outranks lavapipe. Between two
    // CPU adapters GPUI prefers Vulkan.
    return {
        ...process.env,
        VK_DRIVER_FILES: driver,
        VK_ICD_FILENAMES: driver,
        LIBGL_ALWAYS_SOFTWARE: '1',
        GALLIUM_DRIVER: 'llvmpipe',
    };
}

export function nativeAppUnderTest(binary: string, target: TPilotLane): IAppUnderTest {
    if (target.platform !== process.platform) {
        throw new Error('Native pilot runs on its own lane host');
    }
    if (target.platform === 'linux' && pilotDisplay() !== target.display) {
        throw new Error(`Native pilot capture requires a ${target.display} session`);
    }
    const engine = join(dirname(realpathSync(binary)), process.platform === 'win32' ? 'evb-engine.exe' : 'evb-engine');
    if (realpathSync(resolveBenchmarkEvbEngineBinary()) !== realpathSync(engine)) {
        throw new Error('Set EVB_ENGINE_PATH to the engine beside evb-viewer-next');
    }
    const env = target.platform === 'linux' ? pilotEnvironment(target.renderer) : process.env;
    return {
        name: 'evb-viewer-next',
        async launch(documentPath) {
            const child = spawn(binary, ['--pilot-stdio', ...(documentPath ? [documentPath] : [])], { stdio: 'pipe', env });
            child.stderr.resume();
            child.stdin.on('error', () => child.stdout.destroy());
            await once(child, 'spawn');
            try {
                return await attach(child, child.pid!, windowCapture(target));
            } catch (error) {
                if (child.exitCode === null && child.signalCode === null) {
                    await killSpawnedProcessTree(child, 1000);
                }
                throw error;
            }
        },
    };
}
