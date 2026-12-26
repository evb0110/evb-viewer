// One installed copy of a frozen Electron version, driven over stdin by frozenClient.ts.
// Supplies the parts of Electron that its update code calls, on the platform it is told to be.
import childProcess from 'node:child_process';
import { createHash } from 'node:crypto';
import { EventEmitter } from 'node:events';
import { readFileSync, writeFileSync } from 'node:fs';
import http from 'node:http';
import { createRequire } from 'node:module';
import os from 'node:os';
import path from 'node:path';
import { createInterface } from 'node:readline';

const [bundle = '', home = '', rawOptions = ''] = process.argv.slice(2);
/** @type {import('./frozenClient.ts').IFrozenClientOptions} */
const options = JSON.parse(rawOptions);
Object.defineProperty(process, 'platform', { value: options.platform });
Object.defineProperty(process, 'arch', { value: options.arch });
process.execPath = path.join(home, 'EVB Viewer.app/Contents/MacOS/EVB Viewer');
Object.defineProperty(process, 'resourcesPath', { value: home });
os.release = () => options.osRelease ?? (options.platform === 'win32' ? '10.0.22631' : '23.6.0');
// The packaged app carries this file. Windows setups are unsigned, so it names no publisher.
writeFileSync(path.join(home, 'app-update.yml'), 'provider: generic\nurl: http://127.0.0.1:9\nupdaterCacheDirName: evb-viewer-updater\n');

/** @type {string | null} */
let installed = null;
/** @param {Buffer} bytes */
const sha256 = (bytes) => createHash('sha256').update(bytes).digest('hex');
Object.defineProperty(childProcess, 'spawn', {
    value: (/** @type {string} */ command) => {
        installed = sha256(readFileSync(command));
        const child = Object.assign(new EventEmitter(), { unref() {}, pid: 1 });
        setImmediate(() => child.emit('spawn'));
        return child;
    },
});

// Squirrel fetches the package from the address that MacUpdater gives it.
class Squirrel extends EventEmitter {
    feed = { url: '', headers: {} };
    package = Buffer.alloc(0);
    /** @param {{ url: string, headers: Record<string, string> }} feed */
    setFeedURL(feed) {
        this.feed = feed;
    }
    checkForUpdates() {
        void (async () => {
            const { url } = await (await fetch(this.feed.url, { headers: this.feed.headers })).json();
            this.package = Buffer.from(await (await fetch(url)).arrayBuffer());
            this.emit('update-downloaded');
        })();
    }
    quitAndInstall() {
        installed = sha256(this.package);
    }
}

/** @type {Map<string, string>} */
const cookies = new Map();
const session = {
    cookies: {
        get: async (/** @type {{ name: string }} */ { name }) => (cookies.has(name) ? [{ name, value: cookies.get(name) }] : []),
        set: async (/** @type {{ name: string, value: string }} */ { name, value }) => void cookies.set(name, value),
    },
};
const app = Object.assign(new EventEmitter(), {
    isPackaged: true,
    name: 'EVB Viewer',
    getVersion: () => options.version,
    getName: () => 'EVB Viewer',
    getPath: () => home,
    getAppPath: () => home,
    whenReady: async () => {},
    isReady: () => true,
    quit() {},
    relaunch() {},
});
const electron = {
    app,
    autoUpdater: new Squirrel(),
    BrowserWindow: { getAllWindows: () => [] },
    webContents: { fromId: () => undefined, getAllWebContents: () => [] },
    systemPreferences: { setUserDefault() {} },
    session: { defaultSession: session, fromPartition: () => session },
    // The private feed is plain HTTP on loopback; Electron's request has the same events as Node's.
    net: {
        request: (
            /** @type {http.RequestOptions & { session: unknown, redirect: unknown }} */ {
                session: _session,
                redirect: _redirect,
                ...request
            },
        ) => {
            if (request.hostname !== '127.0.0.1') {
                throw new Error(`The frozen client asked for ${request.hostname}`);
            }
            return http.request(request);
        },
    },
};
Object.assign(globalThis, { frozenElectron: electron });
const outsideFetch = globalThis.fetch;
globalThis.fetch = (url, init) => {
    if (new URL(url instanceof Request ? url.url : url).hostname !== '127.0.0.1') {
        throw new Error(`The frozen client asked for ${String(url)}`);
    }
    return outsideFetch(url, init);
};

const updates = createRequire(import.meta.url)(bundle);
const requester = { senderId: 1 };
let status = { phase: '' };
updates.configureUpdateInstallShutdown(
    (/** @type {() => Promise<void>} */ install) => void install().catch((error) => console.error(error)),
);
updates.initializeUpdates((/** @type {typeof status} */ next) => (status = next));

/** @param {(phase: string) => boolean} ready */
async function settled(ready) {
    const deadline = Date.now() + 20_000;
    while (!ready(status.phase) && Date.now() < deadline) {
        await new Promise((done) => setTimeout(done, 10));
    }
}
/** @type {Record<string, () => Promise<object>>} */
const commands = {
    async check() {
        await updates.triggerManualUpdateCheck(requester);
        return {};
    },
    async download() {
        const answer = updates.downloadAvailableUpdate(requester);
        await settled((phase) => phase !== 'downloading');
        return answer;
    },
    async install() {
        const answer = await updates.installDownloadedUpdate(requester);
        if (answer.started) {
            await settled(() => installed !== null);
        }
        return answer;
    },
};
for await (const command of createInterface({ input: process.stdin })) {
    const answer = await commands[command]?.();
    process.stdout.write(`answer ${JSON.stringify({ ...status, ...answer, installed })}\n`);
}
