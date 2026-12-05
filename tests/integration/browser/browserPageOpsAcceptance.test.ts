import {mkdir, mkdtemp, readFile, rm} from 'node:fs/promises';
import {createServer, type Server} from 'node:http';
import {join, resolve} from 'node:path';
import {build} from 'esbuild';
import type {Page} from 'playwright';
import {afterAll, beforeAll, describe, expect, it} from 'vitest';
import {closeChromiumBrowser, connectOrLaunchChromium} from './browserIntegrationChromium';

let server: Server;
let origin = '';
let temporaryDirectory = '';

// The page loads the entry as a module; the page-ops and store workers it starts resolve beside it, as in the app.
const SERVED = {
    '/entry.js': 'entry.js',
    '/browserPageOps.worker.ts': 'page-ops-worker.js',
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
        bundle('app/platform/browser/opfsStore.worker.ts', SERVED['/opfsStore.worker.ts']),
    ]);
    const files: Record<string, {path: string; type: string}> = {
        ...Object.fromEntries(
            Object.entries(SERVED).map(([url, name]) => [url, {path: join(temporaryDirectory, name), type: 'text/javascript'}]),
        ),
        '/wasm/evb-pdf-page-ops.wasm': {path: resolve(process.cwd(), 'public/wasm/evb-pdf-page-ops.wasm'), type: 'application/wasm'},
        '/pdf.worker.mjs': {path: resolve(process.cwd(), 'node_modules/pdfjs-dist/build/pdf.worker.mjs'), type: 'text/javascript'},
    };
    server = createServer((request, response) => {
        const file = files[request.url ?? ''];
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
});
