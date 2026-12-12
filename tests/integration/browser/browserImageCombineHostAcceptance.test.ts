import { browserWasmPath } from '@app/platform/browser/browserWasmAssets';
import { execFileSync, spawnSync } from 'node:child_process';
import { createHash } from 'node:crypto';
import { mkdir, mkdtemp, readFile, rm, writeFile } from 'node:fs/promises';
import { createServer, type Server } from 'node:http';
import { join, resolve } from 'node:path';
import { createCanvas } from '@napi-rs/canvas';
import { build } from 'esbuild';
import { PDFDocument } from 'pdf-lib';
import { chromium, type Browser, type BrowserContext, type Page } from 'playwright';
import { afterAll, beforeAll, describe, expect, it } from 'vitest';
import { encodeMultiPageTiffHeader } from '@pdf-core/tiffEncoding';
import { createPdfImageCombineHostWasmRunner, loadPdfImageCombineHostWasmModule } from '@node-runtime/pdfImageCombineHostWasmRunner';
import { resolveExternalPdfOracle } from '@tests/helpers/externalPdfOracle';
import { closeChromiumBrowser, connectOrLaunchChromium } from './browserIntegrationChromium';

const MiB = 1024 * 1024;
const HOST_WASM = resolve(process.cwd(), 'public/wasm/evb-pdf-image-combine-host.wasm');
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
        { width: 140, height: 100, rgba: [40, 120, 210, 255] },
        { width: 100, height: 100, rgba: [30, 160, 80, 255] },
    ];
    const payloads = frames.map(({ width, height, rgba }) => {
        const bytes = Buffer.alloc(width * height * 4);
        for (let offset = 0; offset < bytes.length; offset += 4) {
            bytes.set(rgba, offset);
        }
        return bytes;
    });
    const { header, firstDataOffset, totalByteLength } = encodeMultiPageTiffHeader(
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
        ...Array.from({ length: Math.ceil((megabytes * MiB) / 65537) }, () => segment),
        jpeg.subarray(2),
    ]);
}

beforeAll(async () => {
    await mkdir(join(process.cwd(), '.devkit'), { recursive: true });
    temporaryDirectory = await mkdtemp(join(process.cwd(), '.devkit/browser-image-combine-host-'));
    const bundle = (entry: string, outfile: string, prelude = '') =>
        build({
            bundle: true,
            entryPoints: [resolve(process.cwd(), entry)],
            format: 'esm',
            outfile: join(temporaryDirectory, outfile),
            platform: 'browser',
            sourcemap: false,
            banner: { js: prelude },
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

    const files: Record<string, { path: string; type: string }> = {
        '/entry.js': { path: join(temporaryDirectory, 'entry.js'), type: 'text/javascript' },
        '/browserPdfCombine.worker.ts': { path: join(temporaryDirectory, 'combine-worker.js'), type: 'text/javascript' },
        '/opfsStore.worker.ts': { path: join(temporaryDirectory, 'store-worker.js'), type: 'text/javascript' },
        [browserWasmPath('evb-pdf-image-combine-host.wasm')]: { path: HOST_WASM, type: 'application/wasm' },
    };
    server = createServer((request, response) => {
        const pathname = (request.url ?? '/').split('?', 1)[0] ?? '/';
        // The isolated page is the hosted app's cross-origin isolated mirror. A worker it starts must answer with an
        // embedder policy of its own, so every response carries one; only that page's document opts into isolation.
        const isolation = {
            'cross-origin-resource-policy': 'same-origin',
            'cross-origin-embedder-policy': 'require-corp',
            ...(pathname === '/isolated' ? { 'cross-origin-opener-policy': 'same-origin' } : {}),
        };
        const fixture = pathname.startsWith('/fixtures/') ? fixtures.get(pathname.slice('/fixtures/'.length)) : undefined;
        if (fixture) {
            response.writeHead(200, { 'content-type': 'application/octet-stream', 'cache-control': 'no-store', ...isolation });
            response.end(fixture);
            return;
        }
        const file = files[pathname];
        if (!file || (pathname === browserWasmPath('evb-pdf-image-combine-host.wasm') && !serveHostEngine)) {
            if (pathname === '/' || pathname === '/isolated') {
                const { ['cross-origin-embedder-policy']: embedderPolicy, ...shared } = isolation;
                response.writeHead(200, {
                    'content-type': 'text/html',
                    ...shared,
                    ...(pathname === '/isolated' ? { 'cross-origin-embedder-policy': embedderPolicy } : {}),
                });
                response.end(HARNESS_PAGE);
                return;
            }
            response.writeHead(404, isolation);
            response.end('Not found');
            return;
        }
        void readFile(file.path).then((body) => {
            response.writeHead(200, { 'content-type': file.type, 'cache-control': 'no-store', ...isolation });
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
    await rm(temporaryDirectory, { force: true, recursive: true });
});

interface IAcceptance {
    reset(): Promise<void>;
    warmHost(): Promise<string>;
    combineFixtures(
        names: string[],
        output: string,
    ): Promise<{
        receipt: { status: string; outputLength?: number; pageCount?: number; wasmMemoryBytes?: number; reason?: string };
        progress: Array<[number, number]>;
        engineSha256: string | null;
        output: { size: number; unlocked: true | string } | null;
        base64: string | null;
    }>;
    combineFixturesInMemory(names: string[]): Promise<{ engineSha256: string | null; base64: string }>;
    combineAggregate(count: number, segments: number): Promise<Record<string, unknown> & { receipt: Record<string, number | string> }>;
    cancelAggregate(
        count: number,
        segments: number,
    ): Promise<{ settled: string; name?: string; unlocked: true | string; releaseMs: number }>;
    timeCombines(names: string[], warm: number): Promise<{ host: number[]; inMemory: number[] }>;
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
        ? await chromium.launchPersistentContext(profile, { headless: true })
        : await browser!.newContext();
    const page = context.pages()[0] ?? (await context.newPage());
    const problems: string[] = [];
    page.on('pageerror', (error) => problems.push(error.message));
    await page.goto(`${origin}${path}`);
    return { page, context, call: await acceptanceOn(page), problems };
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

async function writeEvidence(name: string, data: unknown) {
    const directory = process.env.EVB_HOST_COMBINE_EVIDENCE_DIR;
    if (directory) {
        await mkdir(directory, { recursive: true });
        await writeFile(join(directory, name), `${JSON.stringify(data, null, 2)}\n`);
    }
}

function checkWithIndependentReaders(bytes: Uint8Array, name: string, pageCount: number) {
    const path = join(temporaryDirectory, name);
    return writeFile(path, bytes).then(() => {
        const qpdf = spawnSync('qpdf', ['--check', path], { encoding: 'utf8' });
        if (qpdf.error === undefined) {
            expect(qpdf.status, qpdf.stderr + qpdf.stdout).toBe(0);
        }
        expect(execFileSync(resolveExternalPdfOracle('pdfinfo'), [path], { encoding: 'utf8' })).toMatch(
            new RegExp(`Pages:\\s+${pageCount}\\b`, 'u'),
        );
    });
}

describe('browser file-backed image combine in real Chromium (P3-07b)', () => {
    it.each(['/', '/isolated'])(
        'combines stored images into an OPFS file on the shipped host engine, byte for byte as desktop (%s)',
        async (path) => {
            const { context, call, problems } = await openAcceptance(path);
            try {
                const names = ['01-rotated.jpg', '02-page.png', '03-frames.tif'];
                const combined = await call<Awaited<ReturnType<IAcceptance['combineFixtures']>>>('combineFixtures', names, 'small.pdf');

                expect(combined.receipt).toMatchObject({ status: 'written', pageCount: 4, outputLength: combined.output?.size });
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
                    runner.combineImagesToFile({ inputPaths, outputPath: desktopPath, rotationDegrees: [90, 0, 0] });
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

    it('reports a full store as storage-full, leaving the file empty and unlocked', async () => {
        const { context, page, call } = await openAcceptance();
        const session = await context.newCDPSession(page);
        try {
            await session.send('Storage.overrideQuotaForOrigin', { origin, quotaSize: 4 * MiB });
            const full = await call<Awaited<ReturnType<IAcceptance['combineFixtures']>>>(
                'combineFixtures',
                ['padded.jpg', 'padded.jpg'],
                'full.pdf',
            );
            await writeEvidence('quota.json', full);

            expect(full.receipt).toEqual({ status: 'storage-full' });
            expect(full.output).toEqual({ size: 0, unlocked: true });
        } finally {
            await session.send('Storage.overrideQuotaForOrigin', { origin }).catch(() => undefined);
            await context.close();
        }
    });

    it('runs the in-memory combine on the host engine, and answers unavailable for both when it is not served', async () => {
        const served = await openAcceptance();
        try {
            const inMemory = await served.call<Awaited<ReturnType<IAcceptance['combineFixturesInMemory']>>>('combineFixturesInMemory', [
                '02-page.png',
            ]);
            expect(inMemory.engineSha256).toBe(sha256(await readFile(HOST_WASM)));
            expect((await PDFDocument.load(Buffer.from(inMemory.base64, 'base64'))).getPageCount()).toBe(1);
        } finally {
            await served.context.close();
        }

        serveHostEngine = false;
        const { context, call } = await openAcceptance();
        try {
            const missing = await call<Awaited<ReturnType<IAcceptance['combineFixtures']>>>(
                'combineFixtures',
                ['02-page.png'],
                'missing.pdf',
            );
            expect(missing.receipt).toMatchObject({ status: 'unavailable' });
            expect(missing.receipt.reason).toContain('could not be loaded');
            // It gave up before taking the output: no store file was made.
            expect(missing.output).toBeNull();

            await expect(call('combineFixturesInMemory', ['02-page.png'])).rejects.toThrow('ERR_BROWSER_PDF_COMBINE_WASM_UNAVAILABLE');
        } finally {
            serveHostEngine = true;
            await context.close();
        }
    });
});
