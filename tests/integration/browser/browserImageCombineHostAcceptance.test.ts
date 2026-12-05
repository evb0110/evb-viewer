import {browserWasmPath} from '@app/platform/browser/browserWasmAssets';
import {execFileSync, spawnSync} from 'node:child_process';
import {createHash} from 'node:crypto';
import {copyFile, mkdir, mkdtemp, readFile, rm, writeFile} from 'node:fs/promises';
import {createServer, type Server} from 'node:http';
import {dirname, join, resolve} from 'node:path';
import {createCanvas} from '@napi-rs/canvas';
import {build} from 'esbuild';
import {PDFDocument} from 'pdf-lib';
import {chromium, type Browser, type BrowserContext, type Page} from 'playwright';
import {afterAll, beforeAll, describe, expect, it} from 'vitest';
import {encodeMultiPageTiffHeader} from '@pdf-core/tiffEncoding';
import {createPdfImageCombineHostWasmRunner, loadPdfImageCombineHostWasmModule} from '@node-runtime/pdfImageCombineHostWasmRunner';
import {resolveExternalPdfOracle} from '@tests/helpers/externalPdfOracle';
import {closeChromiumBrowser, connectOrLaunchChromium} from './browserIntegrationChromium';

const MiB = 1024 * 1024;
const HOST_WASM = resolve(process.cwd(), 'public/wasm/evb-pdf-image-combine-host.wasm');
const ZERO_IMPORT_WASM = resolve(process.cwd(), 'public/wasm/evb-pdf-image-combine.wasm');
// 435 MiB of comment segments per JPEG: five of them pass 0x7fff_ffff together, each within desktop's 512 MiB input cap.
const PADDED_SEGMENTS = Math.ceil((435 * MiB) / 65537);
const COMBINE_FAULT_PRELUDE = `
{
    const fault = location.search.slice(1);
    if (['abort', 'timeout', 'quarantine'].includes(fault)) {
        const open = FileSystemFileHandle.prototype.createSyncAccessHandle;
        FileSystemFileHandle.prototype.createSyncAccessHandle = async function () {
            const handle = await open.call(this);
            self.postMessage({scratchHeld: this.name});
            // Keep the real exclusive handle held until the owner hard-terminates this worker.
            await new Promise(() => {});
            return handle;
        };
    } else if (fault === 'flush' || fault === 'close') {
        FileSystemSyncAccessHandle.prototype[fault] = () => {
            throw new Error('Injected scratch ' + fault + ' failure');
        };
    }
}
`;
const STORE_SCRATCH_PRELUDE = `
{
    const open = FileSystemFileHandle.prototype.createSyncAccessHandle;
    let held;
    let released = location.search !== '?quarantine';
    self.addEventListener('message', (event) => {
        if (event.data === 'release-quarantine') {
            event.stopImmediatePropagation();
            released = true;
            held?.close();
        }
    });
    FileSystemFileHandle.prototype.createSyncAccessHandle = async function () {
        if (!/^[0-9a-f-]{36}$/.test(this.name)) {
            return open.call(this);
        }
        try {
            if (!released && !held) {
                held = await open.call(this);
                if (released) {
                    held.close();
                }
            }
            const handle = await open.call(this);
            self.postMessage({scratchPhase: 'reacquired', name: this.name});
            return handle;
        } catch (error) {
            self.postMessage({scratchPhase: 'held', name: this.name});
            throw error;
        }
    };
    const removeEntry = FileSystemDirectoryHandle.prototype.removeEntry;
    FileSystemDirectoryHandle.prototype.removeEntry = async function (name, options) {
        await removeEntry.call(this, name, options);
        if (this.name === 'combine-scratch') {
            self.postMessage({scratchPhase: 'removed', name});
        }
    };
}
`;

let server: Server;
let origin = '';
let temporaryDirectory = '';
let browser: Browser | undefined;
let serveHostEngine = true;
const fixtures = new Map<string, Buffer>();
const HARNESS_PAGE = '<!doctype html><title>Browser image combine host acceptance</title><script type="module" src="/entry.js"></script>';

const sha256 = (bytes: Uint8Array) => createHash('sha256').update(bytes).digest('hex');

function canvasImage(width: number, height: number, color: string, type: 'image/jpeg' | 'image/png') {
    const canvas = createCanvas(width, height);
    const context = canvas.getContext('2d');
    context.fillStyle = color;
    context.fillRect(0, 0, width, height);
    return type === 'image/jpeg' ? canvas.toBuffer('image/jpeg') : canvas.toBuffer('image/png');
}

function withExifOrientation(jpeg: Buffer, orientation: number) {
    const exif = Buffer.from([
        0xff,
        0xe1,
        0x00,
        0x22,
        0x45,
        0x78,
        0x69,
        0x66,
        0x00,
        0x00,
        0x49,
        0x49,
        0x2a,
        0x00,
        0x08,
        0x00,
        0x00,
        0x00,
        0x01,
        0x00,
        0x12,
        0x01,
        0x03,
        0x00,
        0x01,
        0x00,
        0x00,
        0x00,
        orientation,
        0x00,
        0x00,
        0x00,
        0x00,
        0x00,
        0x00,
        0x00,
    ]);
    return Buffer.concat([jpeg.subarray(0, 2), exif, jpeg.subarray(2)]);
}

function twoFrameTiff() {
    const frames = [
        {width: 140, height: 100, rgba: [40, 120, 210, 255]},
        {width: 100, height: 100, rgba: [30, 160, 80, 255]},
    ];
    const payloads = frames.map(({width, height, rgba}) => {
        const bytes = Buffer.alloc(width * height * 4);
        for (let offset = 0; offset < bytes.length; offset += 4) {
            bytes.set(rgba, offset);
        }
        return bytes;
    });
    const {header, firstDataOffset, totalByteLength} = encodeMultiPageTiffHeader(
        frames.map((frame, index) => ({
            width: frame.width,
            height: frame.height,
            dataLength: payloads[index]!.byteLength,
            dpiX: 72,
            dpiY: 72,
        })),
    );
    const tiff = Buffer.alloc(totalByteLength);
    tiff.set(header, 0);
    let offset = firstDataOffset;
    for (const payload of payloads) {
        tiff.set(payload, offset);
        offset += payload.byteLength;
    }
    return tiff;
}

/** A JPEG padded with comment segments to about `megabytes` MiB, as a scanner's file. */
function paddedJpeg(megabytes: number) {
    const jpeg = canvasImage(32, 24, '#406080', 'image/jpeg');
    const segment = Buffer.alloc(65537, 0x41);
    segment.set([0xff, 0xfe, 0xff, 0xff]);
    return Buffer.concat([
        jpeg.subarray(0, 2),
        ...Array.from({length: Math.ceil((megabytes * MiB) / 65537)}, () => segment),
        jpeg.subarray(2),
    ]);
}

beforeAll(async () => {
    await mkdir(join(process.cwd(), '.devkit'), {recursive: true});
    temporaryDirectory = await mkdtemp(join(process.cwd(), '.devkit/browser-image-combine-host-'));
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
        bundle('tests/integration/browser/browserImageCombineHostAcceptanceEntry.ts', 'entry.js'),
        bundle('app/platform/browser-api/browserPdfCombine.worker.ts', 'combine-worker.js', COMBINE_FAULT_PRELUDE),
        bundle('app/platform/browser/opfsStore.worker.ts', 'store-worker.js', STORE_SCRATCH_PRELUDE),
    ]);
    fixtures.set('01-rotated.jpg', withExifOrientation(canvasImage(180, 90, '#c83232', 'image/jpeg'), 6));
    fixtures.set('02-page.png', canvasImage(120, 80, '#3264c8', 'image/png'));
    fixtures.set('03-frames.tif', twoFrameTiff());
    fixtures.set('tiny.jpg', canvasImage(32, 24, '#406080', 'image/jpeg'));
    fixtures.set('padded.jpg', paddedJpeg(3));

    const files: Record<string, {path: string; type: string}> = {
        '/entry.js': {path: join(temporaryDirectory, 'entry.js'), type: 'text/javascript'},
        '/browserPdfCombine.worker.ts': {path: join(temporaryDirectory, 'combine-worker.js'), type: 'text/javascript'},
        '/opfsStore.worker.ts': {path: join(temporaryDirectory, 'store-worker.js'), type: 'text/javascript'},
        [browserWasmPath('evb-pdf-image-combine-host.wasm')]: {path: HOST_WASM, type: 'application/wasm'},
        [browserWasmPath('evb-pdf-image-combine.wasm')]: {path: ZERO_IMPORT_WASM, type: 'application/wasm'},
    };
    server = createServer((request, response) => {
        const pathname = (request.url ?? '/').split('?', 1)[0] ?? '/';
        // The isolated page is the hosted app's cross-origin isolated mirror. A worker it starts must answer with an
        // embedder policy of its own, so every response carries one; only that page's document opts into isolation.
        const isolation = {
            'cross-origin-resource-policy': 'same-origin',
            'cross-origin-embedder-policy': 'require-corp',
            ...(pathname === '/isolated' ? {'cross-origin-opener-policy': 'same-origin'} : {}),
        };
        const fixture = pathname.startsWith('/fixtures/') ? fixtures.get(pathname.slice('/fixtures/'.length)) : undefined;
        if (fixture) {
            response.writeHead(200, {'content-type': 'application/octet-stream', 'cache-control': 'no-store', ...isolation});
            response.end(fixture);
            return;
        }
        const file = files[pathname];
        if (!file || (pathname === browserWasmPath('evb-pdf-image-combine-host.wasm') && !serveHostEngine)) {
            if (pathname === '/' || pathname === '/isolated') {
                const {['cross-origin-embedder-policy']: embedderPolicy, ...shared} = isolation;
                response.writeHead(200, {
                    'content-type': 'text/html',
                    ...shared,
                    ...(pathname === '/isolated' ? {'cross-origin-embedder-policy': embedderPolicy} : {}),
                });
                response.end(HARNESS_PAGE);
                return;
            }
            response.writeHead(404, isolation);
            response.end('Not found');
            return;
        }
        void readFile(file.path).then((body) => {
            response.writeHead(200, {'content-type': file.type, 'cache-control': 'no-store', ...isolation});
            response.end(body);
        });
    });
    await new Promise<void>((resolveListen, rejectListen) => {
        server.once('error', rejectListen);
        server.listen(0, '127.0.0.1', resolveListen);
    });
    const address = server.address();
    if (!address || typeof address === 'string') {
        throw new Error('Browser image combine host acceptance harness did not bind a TCP port');
    }
    origin = `http://127.0.0.1:${address.port}`;
    browser = await connectOrLaunchChromium();
});

afterAll(async () => {
    await closeChromiumBrowser(browser);
    if (server) {
        await new Promise<void>((resolveClose) => server.close(() => resolveClose()));
    }
    await rm(temporaryDirectory, {force: true, recursive: true});
});

interface IAcceptance {
    reset(): Promise<void>;
    warmHost(): Promise<string>;
    combineFixtures(
        names: string[],
        output: string,
    ): Promise<{
        receipt: {status: string; outputLength?: number; pageCount?: number; wasmMemoryBytes?: number; reason?: string};
        progress: Array<[number, number]>;
        engineSha256: string | null;
        output: {size: number; unlocked: true | string} | null;
        base64: string | null;
    }>;
    combineFixturesInMemory(names: string[]): Promise<{engineSha256: string | null; base64: string}>;
    combineAggregate(count: number, segments: number): Promise<Record<string, unknown> & {receipt: Record<string, number | string>}>;
    cancelAggregate(count: number, segments: number): Promise<{settled: string; name?: string; unlocked: true | string; releaseMs: number}>;
    timeCombines(names: string[], warm: number): Promise<{host: number[]; inMemory: number[]}>;
    productionScratch(fault: string): Promise<{
        error: string | null;
        name: string | undefined;
        beforeRelease: string[];
        afterRelease: string[];
        phases: string[];
        documents: number;
        sourceIntact: boolean;
        terminated: boolean;
        header: string | null;
    }>;
}

/**
 * The harness page in a fresh context, or with `profile` in a browser of its own over that profile on disk: an
 * off-the-record context keeps its origin private file system and its Blobs in memory.
 */
async function openAcceptance(path = '/', profile?: string) {
    const context: BrowserContext = profile
        ? await chromium.launchPersistentContext(profile, {headless: true})
        : await browser!.newContext();
    const page = context.pages()[0] ?? (await context.newPage());
    const problems: string[] = [];
    page.on('pageerror', (error) => problems.push(error.message));
    await page.goto(`${origin}${path}`);
    return {page, context, call: await acceptanceOn(page), problems};
}

async function acceptanceOn(page: Page) {
    await page.waitForFunction(() => Boolean(Reflect.get(globalThis, '__evbImageCombineHostAcceptance')));
    await page.evaluate(() => (Reflect.get(globalThis, '__evbImageCombineHostAcceptance') as IAcceptance).reset());
    return <TResult>(method: keyof IAcceptance, ...args: unknown[]) =>
        page.evaluate(
            ([name, values]) => {
                const acceptance = Reflect.get(globalThis, '__evbImageCombineHostAcceptance') as Record<
                    string,
                    (...input: unknown[]) => unknown
                >;
                return acceptance[name as string]!(...(values as unknown[]));
            },
            [method, args] as const,
        ) as Promise<TResult>;
}

/**
 * The resident memory of the browser running over `profile` and its child processes (renderer, GPU, utility),
 * peak while `run` runs. The renderer hosts the page and its workers.
 */
async function sampleChromiumRss<T>(profile: string, run: () => Promise<T>) {
    const sample = () => {
        const rows = execFileSync('ps', ['-axo', 'pid=,ppid=,rss=,command='], {encoding: 'utf8', maxBuffer: 64 * MiB})
            .trim()
            .split('\n')
            .map((line) => /^\s*(\d+)\s+(\d+)\s+(\d+)\s+(.*)$/u.exec(line))
            .filter((match): match is RegExpExecArray => match !== null)
            .map((match) => ({pid: Number(match[1]), ppid: Number(match[2]), rss: Number(match[3]) * 1024, command: match[4]!}));
        const tree = new Set(rows.filter((row) => row.command.includes(profile) && !row.command.includes('--type=')).map((row) => row.pid));
        for (let grew = true; grew;) {
            grew = false;
            for (const row of rows) {
                if (tree.has(row.ppid) && !tree.has(row.pid)) {
                    tree.add(row.pid);
                    grew = true;
                }
            }
        }
        const members = rows.filter((row) => tree.has(row.pid));
        return {
            total: members.reduce((sum, row) => sum + row.rss, 0),
            renderer: Math.max(0, ...members.filter((row) => row.command.includes('--type=renderer')).map((row) => row.rss)),
            processes: members.length,
        };
    };
    const baseline = sample();
    const peak = {...baseline};
    const timeline: Array<{at: number; total: number; renderer: number}> = [];
    const timer = setInterval(() => {
        const now = sample();
        timeline.push({at: Date.now(), total: now.total, renderer: now.renderer});
        peak.total = Math.max(peak.total, now.total);
        peak.renderer = Math.max(peak.renderer, now.renderer);
        peak.processes = Math.max(peak.processes, now.processes);
    }, 100);
    try {
        const result = await run();
        return {result, baselineRss: baseline, peakRss: peak, rssTimeline: timeline};
    } finally {
        clearInterval(timer);
    }
}

async function writeEvidence(name: string, data: unknown) {
    const directory = process.env.EVB_HOST_COMBINE_EVIDENCE_DIR;
    if (directory) {
        await mkdir(directory, {recursive: true});
        await writeFile(join(directory, name), `${JSON.stringify(data, null, 2)}\n`);
    }
}

function checkWithIndependentReaders(bytes: Uint8Array, name: string, pageCount: number) {
    const path = join(temporaryDirectory, name);
    return writeFile(path, bytes).then(() => {
        const qpdf = spawnSync('qpdf', ['--check', path], {encoding: 'utf8'});
        if (qpdf.error === undefined) {
            expect(qpdf.status, qpdf.stderr + qpdf.stdout).toBe(0);
        }
        expect(execFileSync(resolveExternalPdfOracle('pdfinfo'), [path], {encoding: 'utf8'})).toMatch(
            new RegExp(`Pages:\\s+${pageCount}\\b`, 'u'),
        );
    });
}

describe('browser file-backed image combine in real Chromium (P3-07b)', () => {
    it.each(['/', '/isolated'])(
        'combines stored images into an OPFS file on the shipped host engine, byte for byte as desktop (%s)',
        async (path) => {
            const {context, call, problems} = await openAcceptance(path);
            try {
                const names = ['01-rotated.jpg', '02-page.png', '03-frames.tif'];
                const combined = await call<Awaited<ReturnType<IAcceptance['combineFixtures']>>>('combineFixtures', names, 'small.pdf');

                expect(combined.receipt).toMatchObject({status: 'written', pageCount: 4, outputLength: combined.output?.size});
                expect(combined.engineSha256).toBe(sha256(await readFile(HOST_WASM)));
                expect(combined.output?.unlocked).toBe(true);
                expect(combined.progress.at(-1)).toEqual([3, 3]);
                const bytes = Buffer.from(combined.base64!, 'base64');
                expect((await PDFDocument.load(bytes)).getPageCount()).toBe(4);
                await checkWithIndependentReaders(bytes, `chromium-small${path === '/' ? '' : '-isolated'}.pdf`, 4);

                const runner = createPdfImageCombineHostWasmRunner(await loadPdfImageCombineHostWasmModule(HOST_WASM));
                try {
                    const inputPaths = [];
                    for (const name of names) {
                        const inputPath = join(temporaryDirectory, name);
                        await writeFile(inputPath, fixtures.get(name)!);
                        inputPaths.push(inputPath);
                    }
                    const desktopPath = join(temporaryDirectory, 'desktop-small.pdf');
                    runner.combineImagesToFile({inputPaths, outputPath: desktopPath, rotationDegrees: [90, 0, 0]});
                    expect(sha256(await readFile(desktopPath))).toBe(sha256(bytes));
                } finally {
                    runner.dispose();
                }
                expect(problems).toEqual([]);
            } finally {
                await context.close();
            }
        },
    );

    it('times a cold and ten warm combines on the host engine and in memory', async () => {
        const {context, call} = await openAcceptance();
        try {
            const timed = await call<Awaited<ReturnType<IAcceptance['timeCombines']>>>(
                'timeCombines',
                ['02-page.png', '03-frames.tif'],
                10,
            );
            const percentile = (values: number[], p: number) =>
                [...values].sort((a, b) => a - b)[Math.ceil((p / 100) * values.length) - 1]!;
            const summary = (values: number[]) => ({
                cold: values[0],
                warmP50: percentile(values.slice(1), 50),
                warmP95: percentile(values.slice(1), 95),
            });
            await writeEvidence('timing.json', {host: summary(timed.host), inMemory: summary(timed.inMemory), raw: timed});

            expect(timed.host).toHaveLength(11);
            expect(timed.inMemory).toHaveLength(11);
        } finally {
            await context.close();
        }
    });

    it('combines 2.1 GiB of stored JPEGs into one PDF past 0x7fff_ffff, checked where its cross-reference points', async () => {
        const profile = await mkdtemp(join(temporaryDirectory, 'profile-'));
        const {context, call, problems} = await openAcceptance('/', profile);
        try {
            const {result, baselineRss, peakRss, rssTimeline} = await sampleChromiumRss(profile, () =>
                call<Awaited<ReturnType<IAcceptance['combineAggregate']>>>('combineAggregate', 5, PADDED_SEGMENTS),
            );
            await writeEvidence('aggregate.json', {...result, baselineRss, peakRss, rssTimeline});

            expect(result.inputBytes).toBeGreaterThan(0x7fff_ffff);
            expect(result.receipt).toMatchObject({status: 'written', pageCount: 5, outputLength: result.fileSize});
            expect(result.fileSize).toBeGreaterThan(result.inputBytes as number);
            expect(result.startxref).toBeGreaterThan(0x7fff_ffff);
            expect(result.objectsAtOffsets).toBe(result.objects);
            expect(result.objectsPast2GiB).toBeGreaterThan(0);
            expect(result.pageCount).toBe(5);
            expect(result.imagesMatchInputs).toBe(true);
            expect(result.images).toHaveLength(5);
            expect(result.unlocked).toBe(true);
            expect(result.progress).toContainEqual([5, 5]);
            // One page at a time: the engine's memory stays far below the 2.1 GiB it combined.
            expect(result.receipt.wasmMemoryBytes).toBeLessThan(1536 * MiB);
            expect(problems).toEqual([]);
        } finally {
            await context.close();
        }
    }, 180_000);

    it('ends the engine when the caller cancels, and the browser releases the store file', async () => {
        const {context, call} = await openAcceptance('/', await mkdtemp(join(temporaryDirectory, 'profile-')));
        try {
            const canceled = await call<Awaited<ReturnType<IAcceptance['cancelAggregate']>>>('cancelAggregate', 3, PADDED_SEGMENTS);
            await writeEvidence('cancel.json', canceled);

            expect(canceled).toMatchObject({settled: 'rejected', name: 'AbortError', unlocked: true});
        } finally {
            await context.close();
        }
    }, 120_000);

    it('reports a full store as storage-full, leaving the file empty and unlocked', async () => {
        const {context, page, call} = await openAcceptance();
        const session = await context.newCDPSession(page);
        try {
            await session.send('Storage.overrideQuotaForOrigin', {origin, quotaSize: 4 * MiB});
            const full = await call<Awaited<ReturnType<IAcceptance['combineFixtures']>>>(
                'combineFixtures',
                ['padded.jpg', 'padded.jpg'],
                'full.pdf',
            );
            await writeEvidence('quota.json', full);

            expect(full.receipt).toEqual({status: 'storage-full'});
            expect(full.output).toEqual({size: 0, unlocked: true});
        } finally {
            await session.send('Storage.overrideQuotaForOrigin', {origin}).catch(() => undefined);
            await context.close();
        }
    });

    it.each([
        ['abort', 'AbortError', true],
        ['timeout', 'timed out', true],
        ['quarantine', 'AbortError', true],
        ['flush', 'Injected scratch flush failure', true],
        ['close', 'Injected scratch close failure', true],
        ['quota', 'QuotaExceededError', false],
    ] as const)('reclaims production Combine scratch after %s', async (fault, error, terminated) => {
        const {context, page, call} = await openAcceptance();
        try {
            if (fault === 'quota') {
                const session = await context.newCDPSession(page);
                await session.send('Storage.overrideQuotaForOrigin', {origin, quotaSize: 7 * MiB});
            }
            const result = await call<Awaited<ReturnType<IAcceptance['productionScratch']>>>('productionScratch', fault);
            expect(result.error).toContain(error);
            expect(result.name).toMatch(/^[0-9a-f-]{36}$/u);
            expect(result).toMatchObject({documents: 1, sourceIntact: true, afterRelease: [], terminated});
            expect(result.phases.slice(-2)).toEqual(['reacquired', 'removed']);
            if (fault === 'quarantine') {
                expect(result.beforeRelease).toEqual([result.name]);
                expect(result.phases[0]).toBe('held');
                expect(result.header).toBe('%PDF-');
            }
        } finally {
            await context.close();
        }
    });

    it('publishes a file-backed production combine through the store', async () => {
        const {context, call} = await openAcceptance();
        try {
            const result = await call<Awaited<ReturnType<IAcceptance['productionScratch']>>>('productionScratch', 'success');
            expect(result).toMatchObject({error: null, documents: 2, header: '%PDF-', afterRelease: [], sourceIntact: true});
            expect(result.phases).toEqual(['reacquired']);
        } finally {
            await context.close();
        }
    });

    it('hands the compiled host module and its digest to a fresh worker', async () => {
        const {context, call} = await openAcceptance();
        try {
            const digest = sha256(await readFile(HOST_WASM));
            expect(await call('warmHost')).toBe(digest);
            serveHostEngine = false;
            const result = await call<Awaited<ReturnType<IAcceptance['combineFixtures']>>>(
                'combineFixtures',
                ['tiny.jpg'],
                'preloaded.pdf',
            );
            expect(result).toMatchObject({receipt: {status: 'written', pageCount: 1}, engineSha256: digest});
        } finally {
            serveHostEngine = true;
            await context.close();
        }
    });

    it('reacquires and removes quarantined production scratch on an MV3 extension origin', async () => {
        const extension = join(temporaryDirectory, 'mv3');
        const wasm = join(extension, browserWasmPath('evb-pdf-image-combine-host.wasm'));
        await mkdir(dirname(wasm), {recursive: true});
        await mkdir(join(extension, 'fixtures'));
        await Promise.all([
            writeFile(
                join(extension, 'manifest.json'),
                JSON.stringify({
                    name: 'Combine Acceptance',
                    version: '1.0',
                    manifest_version: 3,
                    background: {service_worker: 'background.js'},
                    permissions: ['unlimitedStorage'],
                    content_security_policy: {extension_pages: "script-src 'self' 'wasm-unsafe-eval'; object-src 'self'"},
                }),
            ),
            writeFile(join(extension, 'background.js'), 'chrome.runtime.onInstalled.addListener(() => {});'),
            writeFile(join(extension, 'index.html'), HARNESS_PAGE),
            writeFile(join(extension, 'fixtures', 'tiny.jpg'), fixtures.get('tiny.jpg')!),
            copyFile(join(temporaryDirectory, 'entry.js'), join(extension, 'entry.js')),
            copyFile(join(temporaryDirectory, 'combine-worker.js'), join(extension, 'browserPdfCombine.worker.js')),
            copyFile(join(temporaryDirectory, 'store-worker.js'), join(extension, 'opfsStore.worker.js')),
            copyFile(HOST_WASM, wasm),
        ]);
        const context = await chromium.launchPersistentContext(await mkdtemp(join(temporaryDirectory, 'mv3-profile-')), {
            channel: 'chromium',
            headless: true,
            ignoreDefaultArgs: ['--disable-extensions'],
            args: [`--disable-extensions-except=${extension}`, `--load-extension=${extension}`],
        });
        try {
            const worker = context.serviceWorkers()[0] ?? (await context.waitForEvent('serviceworker', {timeout: 10_000}));
            const page = context.pages()[0]!;
            await page.goto(new URL('index.html', worker.url()).href);
            const call = await acceptanceOn(page);
            const result = await call<Awaited<ReturnType<IAcceptance['productionScratch']>>>('productionScratch', 'quarantine');
            expect(result.error).toContain('AbortError');
            expect(result).toMatchObject({
                beforeRelease: [result.name],
                afterRelease: [],
                sourceIntact: true,
                terminated: true,
                header: '%PDF-',
            });
            expect(result.phases.slice(-2)).toEqual(['reacquired', 'removed']);
        } finally {
            await context.close();
        }
    });

    it('answers unavailable when the host engine is not served, and the in-memory combine still runs', async () => {
        serveHostEngine = false;
        const {context, call} = await openAcceptance();
        try {
            const missing = await call<Awaited<ReturnType<IAcceptance['combineFixtures']>>>(
                'combineFixtures',
                ['02-page.png'],
                'missing.pdf',
            );
            expect(missing.receipt).toMatchObject({status: 'unavailable'});
            expect(missing.receipt.reason).toContain('could not be loaded');
            // It gave up before taking the output: no store file was made.
            expect(missing.output).toBeNull();

            const fallback = await call<Awaited<ReturnType<IAcceptance['combineFixturesInMemory']>>>('combineFixturesInMemory', [
                '02-page.png',
            ]);
            expect(fallback.engineSha256).toBe(sha256(await readFile(ZERO_IMPORT_WASM)));
            expect((await PDFDocument.load(Buffer.from(fallback.base64, 'base64'))).getPageCount()).toBe(1);
        } finally {
            serveHostEngine = true;
            await context.close();
        }
    });
});
