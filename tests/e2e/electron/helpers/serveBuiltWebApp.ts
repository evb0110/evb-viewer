import {spawn} from 'node:child_process';
import {createServer} from 'node:net';
import {join} from 'node:path';
import {projectRoot} from '@scripts/electron-run/projectRoot';

const SERVER_ENTRY = join(projectRoot, 'nuxt-output', 'server', 'index.mjs');
const BOOT_TIMEOUT_MS = process.platform === 'win32' ? 30_000 : 12_000;
const SHUTDOWN_TIMEOUT_MS = process.platform === 'win32' ? 5_000 : 2_000;

function reserveLoopbackPort() {
    return new Promise<number>((resolve, reject) => {
        const reservation = createServer();
        reservation.once('error', reject);
        reservation.listen(0, '127.0.0.1', () => {
            const address = reservation.address();
            if (!address || typeof address === 'string') {
                reservation.close();
                reject(new Error('Unable to reserve a loopback port for serveBuiltWebApp.'));
                return;
            }
            reservation.close((error) => {
                if (error) {
                    reject(error);
                    return;
                }
                resolve(address.port);
            });
        });
    });
}

/**
 * Serves the built SSR web app via Nitro (`nuxt-output/server/index.mjs`), so
 * E2E parity tests exercise the real built web renderer alongside Electron.
 */
export async function serveBuiltWebApp() {
    const port = await reserveLoopbackPort();
    const origin = `http://127.0.0.1:${String(port)}`;
    const state: {
        output: string;
        exitInfo: {code: number | null; signal: NodeJS.Signals | null} | null;
        spawnError: Error | null;
    } = {
        output: '',
        exitInfo: null,
        spawnError: null,
    };

    const child = spawn(process.execPath, [SERVER_ENTRY], {
        env: {
            ...process.env,
            HOST: '127.0.0.1',
            NITRO_HOST: '127.0.0.1',
            NITRO_PORT: String(port),
            PORT: String(port),
        },
        stdio: ['ignore', 'pipe', 'pipe'],
        windowsHide: true,
    });
    child.stdout?.setEncoding('utf8');
    child.stderr?.setEncoding('utf8');
    const appendOutput = (chunk: string) => {
        state.output = `${state.output}${chunk}`.slice(-16_384);
    };
    child.stdout?.on('data', appendOutput);
    child.stderr?.on('data', appendOutput);
    const childClosed = new Promise<void>((resolve) => {
        child.once('error', (error) => {
            state.spawnError = error;
        });
        child.once('exit', (code, signal) => {
            state.exitInfo = {code, signal};
        });
        child.once('close', (code, signal) => {
            state.exitInfo ??= {code, signal};
            resolve();
        });
    });

    const close = async () => {
        if (child.exitCode === null && child.signalCode === null) {
            child.kill('SIGTERM');
        }
        let timer: ReturnType<typeof setTimeout> | undefined;
        await Promise.race([
            childClosed,
            new Promise<void>((resolve) => {
                timer = setTimeout(resolve, SHUTDOWN_TIMEOUT_MS);
            }),
        ]);
        if (timer) {
            clearTimeout(timer);
        }
        if (child.exitCode === null && child.signalCode === null) {
            child.kill('SIGKILL');
            await childClosed;
        }
    };

    const deadline = Date.now() + BOOT_TIMEOUT_MS;
    let lastError: unknown = null;
    while (Date.now() < deadline) {
        if (state.spawnError) {
            await close();
            throw state.spawnError;
        }
        if (state.exitInfo) {
            await close();
            throw new Error(
                `Built web app server exited before listening (code ${String(state.exitInfo.code)}, signal ${String(state.exitInfo.signal)}).\n${state.output}`,
            );
        }
        try {
            const response = await fetch(`${origin}/`, {signal: AbortSignal.timeout(1_500)});
            await response.arrayBuffer();
            if (response.ok) {
                return {origin, close};
            }
            lastError = new Error(`Built web app server returned HTTP ${String(response.status)}`);
        } catch (error) {
            lastError = error;
        }
        await new Promise((resolve) => setTimeout(resolve, 75));
    }

    await close();
    throw new Error(
        `Built web app server did not become ready at ${origin}: ${lastError instanceof Error ? lastError.message : String(lastError)}\n${state.output}`,
    );
}
