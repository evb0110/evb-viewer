// Vitest setup file for Electron E2E. When a Linux lane runs several files at
// once (scripts/test-electron-e2e-headless.sh sets EVB_E2E_PER_WORKER_XVFB),
// each Vitest worker starts its own X server, so concurrent files never share
// a clipboard, keyboard focus, xdotool window search or screen.
import { spawn } from 'node:child_process';
import type { Readable } from 'node:stream';

// Electron E2E specs run in Node Vitest and invoke QPDF/PageOps helpers directly
// for fixture setup and verification while the Electron app runs in a child process.
// Native integration specs install the test lane inside their own `beforeAll`
// after `vi.mock('node:fs', ...)` declarations, so skip eager static loading there.
if (process.env.EVB_E2E_SKIP_PAGE_OPS_TEST_LANE !== '1') {
    const { installPageOpsQpdfTestLane } = await import('@tests/helpers/pageOpsQpdfTestLane');
    installPageOpsQpdfTestLane();
}

const XVFB_START_TIMEOUT_MS = 15_000;
const STDERR_TAIL_BYTES = 4_096;
const WORKER_XVFB = Symbol.for('evb.e2e.workerXvfb');

// Xvfb picks a free display itself and writes it to fd 3 (-displayfd), so
// parallel workers cannot race for a display number. The shell stays as a
// watchdog on its stdin, a pipe from this worker: when the worker exits for
// any reason, including SIGKILL, the pipe closes and the watchdog stops Xvfb.
// The watchdog leads its own process group, which Xvfb joins (a
// non-interactive shell starts background jobs in its own group), so a failed
// start kills both through the group instead of orphaning Xvfb.
const WATCHDOG_SCRIPT = [
    'Xvfb "$@" -displayfd 3 </dev/null >/dev/null &',
    'xvfb=$!',
    'echo "$xvfb"',
    'exec 3>&-',
    'cat >/dev/null',
    'kill -TERM "$xvfb" 2>/dev/null',
    'wait "$xvfb"',
].join('\n');

interface IWorkerXvfb {
    display: string;
    pid: number;
}

function readFirstLine(stream: Readable) {
    return new Promise<string>((resolve, reject) => {
        let text = '';
        const onData = (chunk: Buffer) => {
            text += chunk.toString('utf8');
            const newline = text.indexOf('\n');
            if (newline >= 0) {
                stream.off('data', onData);
                stream.off('end', onEnd);
                resolve(text.slice(0, newline).trim());
            }
        };
        const onEnd = () => reject(new Error(`stream ended before a line: '${text}'`));
        stream.on('data', onData);
        stream.once('end', onEnd);
    });
}

async function startWorkerXvfb(): Promise<IWorkerXvfb> {
    const screen = process.env.EVB_XVFB_SCREEN || '1920x1440x24';
    const watchdog = spawn('sh', ['-c', WATCHDOG_SCRIPT, 'sh', '-screen', '0', screen, '-nolisten', 'tcp'], {
        stdio: ['pipe', 'pipe', 'pipe', 'pipe'],
        detached: true,
    });
    const { stdin, stdout, stderr } = watchdog;
    const displayFd = watchdog.stdio[3] as Readable;

    let stderrTail = '';
    stderr.on('data', (chunk: Buffer) => {
        stderrTail = (stderrTail + chunk.toString('utf8')).slice(-STDERR_TAIL_BYTES);
    });

    let timer: NodeJS.Timeout | undefined;
    try {
        const [pidLine, displayLine] = await Promise.race([
            Promise.all([readFirstLine(stdout), readFirstLine(displayFd)]),
            new Promise<never>((_, reject) => {
                watchdog.once('exit', (code, signal) => reject(new Error(`Xvfb exited (${signal ?? code}) before it reported a display`)));
                watchdog.once('error', reject);
                timer = setTimeout(
                    () => reject(new Error(`Xvfb reported no display within ${XVFB_START_TIMEOUT_MS} ms`)),
                    XVFB_START_TIMEOUT_MS,
                );
            }),
        ]);
        const pid = Number(pidLine);
        if (!/^\d+$/u.test(displayLine) || !Number.isInteger(pid) || pid <= 0) {
            throw new Error(`Xvfb reported display '${displayLine}' and pid '${pidLine}'`);
        }

        // The X server lives until this process exits; none of these handles
        // may keep the worker's event loop alive.
        watchdog.unref();
        for (const stream of [stdin, stdout, stderr, displayFd] as Array<{ unref?: () => void }>) {
            stream.unref?.();
        }
        stdout.resume();
        displayFd.resume();
        process.once('exit', () => {
            try {
                process.kill(pid, 'SIGTERM');
            } catch {
                // Already gone.
            }
        });
        return { display: `:${displayLine}`, pid };
    } catch (error) {
        try {
            if (watchdog.pid) {
                process.kill(-watchdog.pid, 'SIGKILL');
            }
        } catch {
            // The group is already gone.
        }
        const detail = stderrTail.trim() ? `\n${stderrTail.trim()}` : '';
        throw new Error(`Could not start a private Xvfb for this Vitest worker: ${(error as Error).message}${detail}`, {
            cause: error,
        });
    } finally {
        clearTimeout(timer);
    }
}

if (process.platform === 'linux' && process.env.EVB_E2E_PER_WORKER_XVFB === '1') {
    const state = globalThis as typeof globalThis & { [WORKER_XVFB]?: IWorkerXvfb };
    state[WORKER_XVFB] ??= await startWorkerXvfb();
    process.env.DISPLAY = state[WORKER_XVFB].display;
    // Chromium's Ozone layer prefers a Wayland compositor over DISPLAY.
    delete process.env.WAYLAND_DISPLAY;
    process.env.XDG_SESSION_TYPE = 'x11';
}
