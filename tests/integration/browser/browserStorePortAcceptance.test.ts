import {mkdir, mkdtemp, readFile, rm, writeFile} from 'node:fs/promises';
import {createServer, type Server} from 'node:http';
import {join, resolve} from 'node:path';
import {build} from 'esbuild';
import {chromium, firefox, webkit, type Page} from 'playwright';
import {afterAll, beforeAll, describe, expect, it} from 'vitest';

let server: Server;
let origin = '';
let temporaryDirectory = '';

const OPFS_WORKER_PRELUDE = `
const mode = location.search.slice(1);
if (mode === 'crash') {
    throw new Error('Injected OPFS worker initialization failure');
}
if (mode === 'pause' || mode === 'denied') {
    const move = FileSystemFileHandle.prototype.move;
    FileSystemFileHandle.prototype.move = async function (dir, name) {
        if (name === 'probe.bin') {
            if (mode === 'denied') {
                throw new DOMException('Storage denied', 'NotAllowedError');
            }
            await new Promise((resolve) => {
                self.addEventListener('message', (event) => {
                    event.stopImmediatePropagation();
                    resolve();
                }, {once: true, capture: true});
                self.postMessage('probe-paused');
            });
        }
        return move.call(this, dir, name);
    };
}
if (mode === 'fork') {
    let fault;
    self.addEventListener('message', (event) => {
        if (typeof event.data === 'string') {
            event.stopImmediatePropagation();
            fault = event.data;
        }
    });
    const read = FileSystemSyncAccessHandle.prototype.read;
    FileSystemSyncAccessHandle.prototype.read = function (buffer, options) {
        if (fault === 'off' || fault === undefined) {
            return read.call(this, buffer, options);
        }
        const into = fault === 'short-read' && options.at === 4 * 1024 * 1024 ? buffer.subarray(0, 16) : buffer;
        const size = read.call(this, into, options);
        self.postMessage({copyRead: [options.at, buffer.byteLength, size]});
        return size;
    };
    const write = FileSystemSyncAccessHandle.prototype.write;
    FileSystemSyncAccessHandle.prototype.write = function (buffer, options) {
        return write.call(this, fault === 'quota' && options.at === 4 * 1024 * 1024 ? buffer.subarray(0, -1) : buffer, options);
    };
}
`;

beforeAll(async () => {
    await mkdir(join(process.cwd(), '.devkit'), {recursive: true});
    temporaryDirectory = await mkdtemp(join(process.cwd(), '.devkit/browser-store-port-'));
    const bundle = (entry: string, outfile: string, prelude = '') =>
        build({
            bundle: true,
            entryPoints: [resolve(process.cwd(), entry)],
            format: 'esm',
            outfile: join(temporaryDirectory, outfile),
            platform: 'browser',
            sourcemap: false,
            banner: {js: prelude},
            tsconfig: resolve(process.cwd(), 'tsconfig.json'),
        });
    await Promise.all([
        bundle('tests/integration/browser/browserStorePortAcceptanceEntry.ts', 'entry.js'),
        bundle('app/platform/browser/opfsStore.worker.ts', 'opfs-store-worker.js', OPFS_WORKER_PRELUDE),
    ]);
    server = createServer((request, response) => {
        const path = request.url?.split('?', 1)[0];
        const name = path === '/entry.js' ? 'entry.js' : path === '/opfs-store-worker.js' ? 'opfs-store-worker.js' : null;
        if (!name) {
            response.writeHead(200, {'content-type': 'text/html'});
            response.end('<!doctype html><title>Browser store port</title><script type="module" src="/entry.js"></script>');
            return;
        }
        void readFile(join(temporaryDirectory, name)).then((body) => {
            response.writeHead(200, {'content-type': 'text/javascript'});
            response.end(body);
        });
    });
    await new Promise<void>((resolveListen, rejectListen) => {
        server.once('error', rejectListen);
        server.listen(0, '127.0.0.1', resolveListen);
    });
    const address = server.address();
    if (!address || typeof address === 'string') {
        throw new Error('The store port harness did not bind a TCP port');
    }
    origin = `http://127.0.0.1:${address.port}`;
});

async function openHarness(page: Page) {
    await page.goto(origin);
    await page.waitForFunction(() => Boolean(Reflect.get(globalThis, '__evbStorePortAcceptance')));
}

function run(page: Page, scenario: string, ...args: unknown[]) {
    return page.evaluate(
        ([name, values]) => {
            const scenarios = Reflect.get(globalThis, '__evbStorePortAcceptance') as Record<
                string,
                (...input: unknown[]) => Promise<unknown>
            >;
            return scenarios[name as string]!(...(values as unknown[]));
        },
        [scenario, args] as const,
    );
}

it('opens durable Chromium ports across overlapping probes on separate tabs', async () => {
    const profile = await mkdtemp(join(temporaryDirectory, 'overlapping-probe-'));
    const context = await chromium.launchPersistentContext(profile, {headless: true});
    try {
        const [first, second] = [context.pages()[0]!, await context.newPage()];
        await Promise.all([openHarness(first), openHarness(second)]);
        const pending = run(second, 'probePort', 'pause');
        await run(second, 'waitForProbe');
        const openedFirst = await run(first, 'probePort', 'normal');
        await run(second, 'releaseProbe');
        const openedSecond = await pending;

        expect(openedFirst).toEqual({durable: true, marker: [57], faults: []});
        expect(openedSecond).toEqual(openedFirst);
        expect(await run(first, 'rootNames')).toEqual(['acceptance']);
    } finally {
        await context.close();
    }
});

it.each([
    ['denied', []],
    ['crash', ['StoreTransportError']],
] as const)('keeps a usable memory port on OPFS startup %s', async (mode, faults) => {
    const profile = await mkdtemp(join(temporaryDirectory, 'probe-failure-'));
    const context = await chromium.launchPersistentContext(profile, {headless: true});
    try {
        const page = context.pages()[0]!;
        await openHarness(page);
        expect(await run(page, 'probePort', mode)).toEqual({durable: false, marker: [57], faults});
    } finally {
        await context.close();
    }
});

it.each([
    ['observe', undefined, 17],
    ['short-read', 'NotReadableError', 16],
    ['quota', 'QuotaExceededError', 17],
] as const)('forks the committed OPFS prefix with %s', async (fault, errorName, readSize) => {
    const browser = await chromium.launch({headless: true});
    try {
        const page = await browser.newPage();
        await openHarness(page);
        expect(await run(page, 'forkPrefix', fault)).toEqual({
            reads: [
                [0, 4 * 1024 * 1024, 4 * 1024 * 1024],
                [4 * 1024 * 1024, 17, readSize],
            ],
            errorName,
            targetExistsAfterFailure: false,
            physicalSize: 4 * 1024 * 1024 + 17,
            committedBytes: true,
            sourceIntact: true,
            drafts: {note: 'keep this draft'},
        });
    } finally {
        await browser.close();
    }
});

afterAll(async () => {
    if (server) {
        await new Promise<void>((resolveClose) => server.close(() => resolveClose()));
    }
    await rm(temporaryDirectory, {force: true, recursive: true});
});

// The storage adapter on each engine's origin private file system: the operations the core uses, the core's
// crash recovery over them, one writer per file across contexts, and reading a large document page by page.
describe('browser store port on the origin private file system', () => {
    it.each([
        ['chromium', chromium],
        ['firefox', firefox],
        ['webkit', webkit],
    ] as const)(
        '%s',
        async (engine, browserType) => {
            const profile = await mkdtemp(join(temporaryDirectory, `${engine}-`));
            const context = await browserType.launchPersistentContext(profile, {headless: true});
            try {
                const page = context.pages()[0] ?? (await context.newPage());
                await openHarness(page);

                expect(await run(page, 'portBasics')).toEqual({
                    manifest: '{"v":2}',
                    afterReplace: ['manifest.json'],
                    grown: 13,
                    middle: [5, 6, 7, 8],
                    pastEnd: [11, 12],
                    truncated: 4,
                    copiedBytes: [0, 1, 2, 3],
                    copiedInBytes: [7, 8, 9],
                    copyOntoExisting: false,
                    listed: ['manifest.json', 'r1.bin', 'r2.bin', 'r3.bin'],
                    missingList: [],
                    missingRead: false,
                    afterRemove: [],
                });
                expect(await run(page, 'coreRecovery')).toEqual({
                    appended: 'committed',
                    drafts: 'stored',
                    length: 200_015,
                    expectedLength: 200_015,
                    bytesIntact: true,
                    draftsAfter: {note: 'unsaved note'},
                    dirty: true,
                    files: ['manifest.json', 'r1.pdf'],
                });
                expect(await run(page, 'exclusive')).toEqual({
                    otherContext: expect.stringMatching(/^(NoModificationAllowedError|InvalidStateError)$/u),
                    sameContext: 'refused',
                    afterRelease: true,
                });
                expect(await run(page, 'witnessInWorker')).toEqual({
                    whole: true,
                    prefix: true,
                    ofBlob: true,
                    crossed: ['witness', 'witness', 'witnessBlob'],
                    handedRange: true,
                });
                expect(await run(page, 'prefixEdges')).toEqual({empty: 0, missingError: 'NotFoundError', sourceCreated: false});
                expect(await run(page, 'promoteScratch')).toEqual({content: 'scratch content', scratch: []});
                // WebKit's default OPFS quota is 1000 MiB, with capacity reserved in 128 MiB steps.
                const mib = engine === 'webkit' ? 768 : 1024;
                const large = (await run(page, 'largeRead', mib)) as Record<string, unknown>;
                // Evidence for the reader: throughput of a large document read page by page through the store worker.
                await writeFile(join(process.cwd(), '.devkit', `store-port-large-${engine}.json`), JSON.stringify(large, null, 2));
                expect(large).toMatchObject({
                    readBytes: mib * 1024 * 1024,
                    randomBytes: 512 * 256 * 1024,
                    firstOfChunk: [3],
                });
            } finally {
                await context.close();
            }
        },
        300_000,
    );
});
