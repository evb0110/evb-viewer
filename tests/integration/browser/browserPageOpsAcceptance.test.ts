import {spawnSync} from 'node:child_process';
import {browserWasmPath} from '@app/platform/browser/browserWasmAssets';
import {mkdir, mkdtemp, readFile, rm, writeFile} from 'node:fs/promises';
import {createServer, type Server} from 'node:http';
import {join, resolve} from 'node:path';
import {build} from 'esbuild';
import {PDFDocument} from 'pdf-lib';
import {chromium, type Page} from 'playwright';
import {afterAll, beforeAll, describe, expect, it} from 'vitest';
import {writeQpdfRangeFixture} from '../qpdfRangeFixture';
import {loadStagedWasmFixture, resolvePinnedWasmGlue} from '../stagedWasmFixture';
import {closeChromiumBrowser, connectOrLaunchChromium} from './browserIntegrationChromium';

let server: Server;
let origin = '';
let temporaryDirectory = '';

// The page loads the entry as a module; the page-ops and store workers it starts resolve beside it, as in the app.
const SERVED = {
    '/entry.js': 'entry.js',
    '/browserPageOps.worker.ts': 'page-ops-worker.js',
    '/browserQpdfEngine.worker.ts': 'qpdf-worker.js',
    '/opfsStore.worker.ts': 'opfs-store-worker.js',
} as const;

beforeAll(async () => {
    await mkdir(join(process.cwd(), '.devkit'), {recursive: true});
    temporaryDirectory = await mkdtemp(join(process.cwd(), '.devkit/browser-page-ops-'));
    const bundle = (entry: string, outfile: string) =>
        build({
            bundle: true,
            entryPoints: [resolve(process.cwd(), entry)],
            format: 'esm',
            outfile: join(temporaryDirectory, outfile),
            platform: 'browser',
            sourcemap: false,
            tsconfig: resolve(process.cwd(), 'tsconfig.json'),
        });
    await Promise.all([
        bundle('tests/integration/browser/browserPageOpsAcceptanceEntry.ts', SERVED['/entry.js']),
        bundle('app/platform/browser-api/browserPageOps.worker.ts', SERVED['/browserPageOps.worker.ts']),
        bundle('app/platform/browser-api/browserQpdfEngine.worker.ts', SERVED['/browserQpdfEngine.worker.ts']),
        bundle('app/platform/browser/opfsStore.worker.ts', SERVED['/opfsStore.worker.ts']),
    ]);
    const files: Record<string, {path: string; type: string}> = {
        ...Object.fromEntries(
            Object.entries(SERVED).map(([url, name]) => [url, {path: join(temporaryDirectory, name), type: 'text/javascript'}]),
        ),
        [browserWasmPath('evb-pdf-page-ops.wasm')]: {
            path: resolve(process.cwd(), 'public/wasm/evb-pdf-page-ops.wasm'),
            type: 'application/wasm',
        },
        [browserWasmPath('evb-qpdf.wasm')]: {path: loadStagedWasmFixture('public/wasm/evb-qpdf.wasm').path, type: 'application/wasm'},
        [browserWasmPath('evb-qpdf.mjs')]: {path: resolvePinnedWasmGlue('public/wasm/evb-qpdf.mjs'), type: 'text/javascript'},
        '/pdf.worker.mjs': {path: resolve(process.cwd(), 'node_modules/pdfjs-dist/build/pdf.worker.mjs'), type: 'text/javascript'},
    };
    server = createServer((request, response) => {
        const file = files[request.url?.split('?')[0] ?? ''];
        if (!file) {
            response.writeHead(200, {'content-type': 'text/html'});
            response.end('<!doctype html><title>Browser page-ops acceptance</title><script type="module" src="/entry.js"></script>');
            return;
        }
        void readFile(file.path).then((body) => {
            response.writeHead(200, {'content-type': file.type});
            response.end(body);
        });
    });
    await new Promise<void>((resolveListen, rejectListen) => {
        server.once('error', rejectListen);
        server.listen(0, '127.0.0.1', resolveListen);
    });
    const address = server.address();
    if (!address || typeof address === 'string') {
        throw new Error('Browser page-ops acceptance harness did not bind a TCP port');
    }
    origin = `http://127.0.0.1:${address.port}`;
});

afterAll(async () => {
    if (server) {
        await new Promise<void>((resolveClose) => server.close(() => resolveClose()));
    }
    await rm(temporaryDirectory, {
        force: true,
        recursive: true,
    });
});

async function openHarness(page: Page) {
    await page.goto(origin);
    await page.waitForFunction(() => Boolean(Reflect.get(globalThis, '__evbLargePageOps')));
}

describe('browser page-ops capability acceptance in Chromium', () => {
    it('records real PageOps worker phases and I/O in the window ring', async () => {
        const browser = await connectOrLaunchChromium();
        try {
            const page = await browser.newPage();
            await openHarness(page);
            const observed = await page.evaluate(async () => Reflect.get(globalThis, '__evbReadPageOpsTelemetry')());
            expect(observed.pageCount).toBe(2);
            expect(observed.resultKeys).toEqual(['data', 'length', 'pageCount', 'status']);
            expect(observed.records).toMatchObject([
                {
                    engine: 'page-ops',
                    host: 'browser',
                    outcome: 'ok',
                    trap: null,
                    phases: {
                        queueMs: expect.any(Number),
                        compileReadyMs: expect.any(Number),
                        instantiateMs: expect.any(Number),
                        executeMs: expect.any(Number),
                        releaseMs: expect.any(Number),
                    },
                },
            ]);
            expect(observed.records[0].io.hostReadCalls).toBeGreaterThan(0);
            expect(observed.records[0].io.hostWriteCalls).toBeGreaterThan(0);
            expect(observed.records[0].io.hostWriteBytes).toBeGreaterThanOrEqual(observed.length);
        } finally {
            await closeChromiumBrowser(browser);
        }
    });

    it('saves, reopens, and remaps outlines and page labels for delete, reorder, and insert', async () => {
        const browser = await connectOrLaunchChromium();
        try {
            const page = await browser.newPage();
            await openHarness(page);
            const results = await page.evaluate(async () => {
                const run = Reflect.get(globalThis, '__evbRunBrowserPageOpsAcceptance');
                if (typeof run !== 'function') {
                    throw new Error('Browser page-ops acceptance entry point was not installed');
                }
                return run();
            });
            expect(results).toEqual([
                {
                    operation: 'delete',
                    resurrectionRegression: false,
                    pageCount: 2,
                    labels: ['1', 'II'],
                    outlineDestinationPage: 2,
                    outlineDestinationWasDeleted: false,
                },
                {
                    operation: 'reorder',
                    resurrectionRegression: false,
                    pageCount: 3,
                    labels: ['II', '1', 'I'],
                    outlineDestinationPage: 1,
                    outlineDestinationWasDeleted: false,
                },
                {
                    // Unlabelled source pages join the destination numbering range.
                    operation: 'insert',
                    resurrectionRegression: false,
                    pageCount: 4,
                    labels: ['1', '2', 'I', 'II'],
                    outlineDestinationPage: 4,
                    outlineDestinationWasDeleted: false,
                },
                {
                    operation: 'delete',
                    resurrectionRegression: true,
                    pageCount: 2,
                    labels: ['1', 'II'],
                    outlineDestinationPage: 0,
                    outlineDestinationWasDeleted: true,
                },
            ]);
            const bookmarks = await page.evaluate(async () => {
                const run = Reflect.get(globalThis, '__evbRunBrowserBookmarkSaveAcceptance');
                if (typeof run !== 'function') {
                    throw new Error('Browser bookmark save entry point was not installed');
                }
                return run();
            });
            expect(bookmarks).toEqual(
                [3, 10_000].map((count) => ({
                    count,
                    reopenedCount: count,
                    renamedTitle: 'Large web saved',
                    unchangedTitles: true,
                })),
            );
            const geometry = await page.evaluate(async () => {
                const run = Reflect.get(globalThis, '__evbRunBrowserIncrementalGeometryAcceptance');
                if (typeof run !== 'function') {
                    throw new Error('Browser incremental geometry entry point was not installed');
                }
                return run();
            });
            expect(geometry).toEqual({
                rotatePreservesPrefix: true,
                cropPreservesPrefix: true,
                removePreservesPrefix: true,
                croppedRotation: 90,
                croppedBox: {
                    x: 8,
                    y: 6,
                    width: 182,
                    height: 90,
                },
                cropRemovedMatchesMedia: true,
            });
            const printAppearances = await page.evaluate(async () => {
                const run = Reflect.get(globalThis, '__evbRunBrowserPrintAppearancesAcceptance');
                if (typeof run !== 'function') {
                    throw new Error('Browser print-appearances acceptance entry point was not installed');
                }
                return run();
            });
            expect(printAppearances).toMatchObject({
                firstPassChanged: true,
                firstPassPageCount: 2,
                prefixPreserved: true,
                secondPassIdentical: true,
                boxes: [
                    [360, 240],
                    [360, 240],
                ],
                page1RedInk: 0,
                page2Ink: 0,
            });
            expect((printAppearances as {page1TextInkInRect: number}).page1TextInkInRect).toBeGreaterThan(200);
            expect((printAppearances as {page1CyanInExplicitAp: number}).page1CyanInExplicitAp).toBeGreaterThan(1_000);
            expect((printAppearances as {composedOmittedCount: number}).composedOmittedCount).toBeGreaterThanOrEqual(1);
        } finally {
            await closeChromiumBrowser(browser);
        }
    }, 120_000);

    it('reads the outline and the page labels each on its own', async () => {
        const browser = await connectOrLaunchChromium();
        try {
            const page = await browser.newPage();
            await openHarness(page);
            const results = await page.evaluate(async () => {
                const run = Reflect.get(globalThis, '__evbRunBrowserCatalogPartsAcceptance');
                if (typeof run !== 'function') {
                    throw new Error('Browser catalog-parts acceptance entry point was not installed');
                }
                return run();
            });
            expect(results).toEqual([
                {
                    broken: 'page labels',
                    bookmarks: ['Chapter'],
                    pageLabels: 'unreadable',
                },
                {
                    broken: 'outline',
                    bookmarks: 'unreadable',
                    pageLabels: ['r'],
                },
            ]);
        } finally {
            await closeChromiumBrowser(browser);
        }
    }, 120_000);

    // The page tool reads and writes files, so a document past the 512 MiB its 32-bit memory once capped is edited
    // whole. Each operation is read back by PDF.js after a reload: page count, order, bookmark and labels.
    it('edits a document larger than 512 MiB with each page-structure operation', async () => {
        // A profile on disk: an off-the-record context keeps its origin private file system in memory.
        const context = await chromium.launchPersistentContext(await mkdtemp(join(temporaryDirectory, 'profile-')), {headless: true});
        try {
            let page = await context.newPage();
            await openHarness(page);
            type TLarge = Record<string, (...args: unknown[]) => Promise<unknown>>;
            const call = (target: Page, name: string, ...args: unknown[]) =>
                target.evaluate(
                    ([scenario, values]) => {
                        const scenarios = Reflect.get(globalThis, '__evbLargePageOps') as TLarge;
                        return scenarios[scenario as string]!(...(values as unknown[]));
                    },
                    [name, args] as const,
                );
            const pageCount = 24;
            const size = (await call(page, 'createFixture', 'large.pdf', pageCount, 25 * 1024 * 1024)) as number;
            expect(size).toBeGreaterThan(512 * 1024 * 1024);
            const widths = Array.from({length: pageCount}, (_, index) => 100 + index);
            const roman = [
                'I',
                'II',
                'III',
                'IV',
                'V',
                'VI',
                'VII',
                'VIII',
                'IX',
                'X',
                'XI',
                'XII',
                'XIII',
                'XIV',
                'XV',
                'XVI',
                'XVII',
                'XVIII',
                'XIX',
                'XX',
                'XXI',
                'XXII',
            ];
            const small = (await call(page, 'storeSmallPdf', 'insert.pdf')) as string;
            const results: Record<string, unknown> = {};
            for (const operation of ['delete', 'reorder', 'insert', 'merge', 'extract'] as const) {
                const ref = (await call(page, 'open', 'large.pdf')) as string;
                const run = (await call(page, 'run', operation, ref, pageCount, operation === 'extract' ? 'extract-out' : small)) as {
                    result: unknown;
                    error?: unknown;
                };
                expect(run.error).toBeUndefined();
                results[operation] = {ref, result: run.result};
            }
            // A reload: the documents are read back from the store by a new page.
            await page.close();
            page = await context.newPage();
            await openHarness(page);
            const inspect = (operation: string) => {
                const {ref, result} = results[operation] as {ref: string; result: {destPath?: string} | string};
                const target = operation === 'merge' ? (result as string) : operation === 'extract' ? 'extract-out.pdf' : ref;
                return call(page, 'inspect', target);
            };
            expect(await inspect('delete')).toMatchObject({
                pageCount: pageCount - 1,
                widths: widths.filter((_, index) => index !== 1),
                outlinePage: 2,
                labels: ['1', ...roman.slice(0, pageCount - 2)],
            });
            expect(await inspect('reorder')).toMatchObject({
                pageCount,
                widths: widths.toReversed(),
                outlinePage: pageCount - 2,
                labels: [...roman.slice(0, pageCount - 2).toReversed(), '2', '1'],
            });
            expect(await inspect('insert')).toMatchObject({
                pageCount: pageCount + 1,
                widths: [100, 999, ...widths.slice(1)],
                outlinePage: 4,
                // Insertion continues the decimal range through the following base page.
                labels: ['1', '2', '3', ...roman.slice(0, pageCount - 2)],
            });
            expect(await inspect('merge')).toMatchObject({
                pageCount: pageCount + 1,
                widths: [...widths, 999],
                outlinePage: 3,
            });
            expect(await inspect('extract')).toMatchObject({
                pageCount: 3,
                widths: [100, 102, 100 + pageCount - 1],
                labels: ['1', 'I', roman[pageCount - 3]],
            });
        } finally {
            await context.close();
        }
    }, 600_000);
});

function runExternalPdfOracle(executable: string, args: string[]) {
    const result = spawnSync(executable, args, {encoding: 'utf8', env: {...process.env, LC_ALL: 'C'}});
    // As in the WASM parity lane, the semantic assertions still run on hosts without the external tools.
    if ((result.error as NodeJS.ErrnoException | undefined)?.code === 'ENOENT') {
        return undefined;
    }
    expect(result.error).toBeUndefined();
    expect(result.status, result.stderr || result.stdout).toBe(0);
    return result.stdout;
}

it('rewrites dense and sparse file-backed inputs through the real Browser qpdf worker and OPFS', async () => {
    const dense = join(temporaryDirectory, 'dense-input.pdf');
    const sparse = join(temporaryDirectory, 'sparse-input.pdf');
    const oversized = join(temporaryDirectory, 'oversized-stream-input.pdf');
    await Promise.all([
        writeQpdfRangeFixture(dense, 'Dense page', 211, 'dense'),
        writeQpdfRangeFixture(sparse, 'Sparse page', 223, 'sparse'),
        writeQpdfRangeFixture(oversized, 'Refused page', 227, 'stream'),
    ]);

    const context = await chromium.launchPersistentContext(await mkdtemp(join(temporaryDirectory, 'qpdf-profile-')), {headless: true});
    try {
        const page = await context.newPage();
        await openHarness(page);
        await page.evaluate(() => {
            const input = document.createElement('input');
            input.id = 'qpdf-inputs';
            input.type = 'file';
            input.multiple = true;
            document.body.append(input);
        });
        await page.locator('#qpdf-inputs').setInputFiles([dense, sparse, oversized]);
        interface IQpdfBrowserEvidence {
            inputSizes: number[];
            exits: number[];
            pageCount: string;
            refusal: {code: string; message: string};
            refusedSize: number;
            denseFromBytes: number[];
            denseFromBlob: number[];
            assembled: number[];
            assembledAfterFailure: number[];
            recovered: number[];
        }
        const evidence = await page.evaluate(async (): Promise<IQpdfBrowserEvidence> => {
            const run = Reflect.get(globalThis, '__evbRunBrowserQpdfAcceptance');
            return run();
        });
        expect(evidence.inputSizes[0]).toBeGreaterThan(32 * 64 * 1024);
        expect(evidence.inputSizes[1]).toBeGreaterThan(2 ** 31);
        expect(evidence.inputSizes[2]).toBeGreaterThan(2 ** 31);
        expect(evidence.exits).toEqual([0, 0, 0, 0, 0]);
        expect(evidence.pageCount).toBe('1\n');
        expect(evidence.refusal).toMatchObject({
            code: 'too-large',
            message: expect.stringContaining('error decoding stream data for object 5 0'),
        });
        expect(evidence.refusedSize).toBe(0);
        expect(evidence.assembledAfterFailure).toEqual(evidence.assembled);

        const outputs = [
            ['dense-bytes', evidence.denseFromBytes, [211], 'Dense page'],
            ['dense-blob', evidence.denseFromBlob, [211], 'Dense page'],
            ['assembled', evidence.assembled, [211, 223], 'Dense page\nSparse page'],
            ['recovered', evidence.recovered, [211], 'Dense page'],
        ] as const;
        for (const [name, bytes, widths, expectedText] of outputs) {
            const data = Uint8Array.from(bytes);
            const pdf = await PDFDocument.load(data);
            expect(pdf.getPages().map((leaf) => leaf.getWidth())).toEqual(widths);
            const path = join(temporaryDirectory, `${name}.pdf`);
            await writeFile(path, data);
            runExternalPdfOracle('qpdf', ['--check', path]);
            const extracted = runExternalPdfOracle('pdftotext', [path, '-']);
            if (extracted !== undefined) {
                expect(
                    extracted
                        .trim()
                        .split(/\s*\f\s*/u)
                        .join('\n'),
                ).toBe(expectedText);
            }
        }
    } finally {
        await context.close();
    }
});
