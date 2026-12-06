import {execFileSync} from 'node:child_process';
import {browserWasmPath} from '@app/platform/browser/browserWasmAssets';
import {mkdir, mkdtemp, readFile, writeFile, rm} from 'node:fs/promises';
import {createServer, type Server, type ServerResponse} from 'node:http';
import {join, resolve} from 'node:path';
import {build} from 'esbuild';
import {PDFDict, PDFDocument, PDFName, PDFNumber, PDFStream} from 'pdf-lib';
import {afterAll, beforeAll, describe, expect, it} from 'vitest';
import {closeChromiumBrowser, connectOrLaunchChromium} from './browserIntegrationChromium';
import {resolveExternalPdfOracle} from '@tests/helpers/externalPdfOracle';
const PDFJS_ASSET_DIR = resolve(process.cwd(), 'public/pdf');

let server: Server;
let origin = '';
let bundlePath = '';
let boundedBundlePath = '';
let temporaryDirectory = '';
let djvuBytes: Buffer;
let mixedDpiDjvuBytes: Buffer;
let boundaryDjvuBytes: Buffer;
let tiffDjvuBytes: Buffer;
let combineWorkerBytes: Buffer;
let combineWasmBytes: Buffer;

// pdf.js loads its worker and version stamp from the vendored directory; nothing outside it is served.
async function respondWithPdfjsAsset(requestUrl: string, response: ServerResponse) {
    const assetPath = resolve(PDFJS_ASSET_DIR, requestUrl.slice('/pdf/'.length));
    const bytes = assetPath.startsWith(`${PDFJS_ASSET_DIR}/`) ? await readFile(assetPath).catch(() => null) : null;
    if (bytes === null) {
        response.writeHead(404);
        response.end();
        return;
    }
    // A module worker is refused unless its script is served as JavaScript.
    response.writeHead(200, {'content-type': assetPath.endsWith('.mjs') ? 'text/javascript' : 'application/octet-stream'});
    response.end(bytes);
}

beforeAll(async () => {
    await mkdir(join(process.cwd(), '.devkit'), {recursive: true});
    temporaryDirectory = await mkdtemp(join(process.cwd(), '.devkit/browser-djvu-finalization-'));
    bundlePath = join(temporaryDirectory, 'browser-djvu-finalization-acceptance.js');
    await build({
        bundle: true,
        entryPoints: [resolve(process.cwd(), 'tests/integration/browser/browserDjvuFinalizationAcceptanceEntry.ts')],
        format: 'esm',
        outfile: bundlePath,
        platform: 'browser',
        sourcemap: false,
        tsconfig: resolve(process.cwd(), 'tsconfig.json'),
    });
    // A small real-file fixture uses the production grouping algorithm at a
    // two-page boundary. The separate metadata test covers the 32-bit limit.
    const realTiffModule = resolve(process.cwd(), 'packages/pdf-core/tiffEncoding.ts');
    const boundedTiffModule = join(temporaryDirectory, 'bounded-tiff.ts');
    await writeFile(
        boundedTiffModule,
        `
        import * as real from ${JSON.stringify(realTiffModule)};
        export * from ${JSON.stringify(realTiffModule)};
        export function splitTiffPageDescriptorsForClassicLimit(pages) {
            return Reflect.get(real, 'splitTiffPageDescriptorsForClassicLimit')(
                pages,
                Reflect.get(real, 'estimateMultiPageTiffByteLength')(pages.slice(0, 2)),
            );
        }
    `,
    );
    const fallbackStageClientModule = join(temporaryDirectory, 'fallback-tiff-stage-client.ts');
    await writeFile(fallbackStageClientModule, 'export async function openBrowserTiffStageClient() { return null; }\n');
    boundedBundlePath = join(temporaryDirectory, 'bounded-browser-export.js');
    await build({
        bundle: true,
        entryPoints: [resolve(process.cwd(), 'tests/integration/browser/browserDjvuFinalizationAcceptanceEntry.ts')],
        format: 'esm',
        outfile: boundedBundlePath,
        platform: 'browser',
        sourcemap: false,
        tsconfig: resolve(process.cwd(), 'tsconfig.json'),
        alias: {
            '@pdf-core/tiffEncoding': boundedTiffModule,
            '@app/platform/browser-api/browserTiffExportWorkerClient': fallbackStageClientModule,
        },
    });
    const workerPath = join(temporaryDirectory, 'browserPdfCombine.worker.ts');
    await build({
        bundle: true,
        entryPoints: [resolve(process.cwd(), 'app/platform/browser-api/browserPdfCombine.worker.ts')],
        format: 'esm',
        outfile: workerPath,
        platform: 'browser',
        sourcemap: false,
        tsconfig: resolve(process.cwd(), 'tsconfig.json'),
    });
    combineWorkerBytes = await readFile(workerPath);
    const saveWorkers = new Map<string, Buffer>();
    for (const name of ['browserDjvuEngine.worker', 'browserQpdfEngine.worker', 'browserPageOps.worker', 'browserTiffExport.worker']) {
        const path = join(temporaryDirectory, `${name}.js`);
        await build({
            bundle: true,
            entryPoints: [resolve(process.cwd(), `app/platform/browser-api/${name}.ts`)],
            format: 'esm',
            outfile: path,
            platform: 'browser',
            tsconfig: resolve(process.cwd(), 'tsconfig.json'),
        });
        saveWorkers.set(`/${name}.ts`, await readFile(path));
    }
    combineWasmBytes = await readFile(resolve(process.cwd(), 'public/wasm/evb-pdf-image-combine-host.wasm'));
    djvuBytes = await readFile(resolve(process.cwd(), 'tests/fixtures/djvu/sources/bitonal-faint-pencil.djvu'));
    mixedDpiDjvuBytes = await readFile(resolve(process.cwd(), 'tests/fixtures/djvu/sources/mixed-dpi.djvu'));
    boundaryDjvuBytes = await readFile(resolve(process.cwd(), 'tests/fixtures/djvu/sources/browser-boundary-501-pages.djvu'));
    tiffDjvuBytes = await readFile(resolve(process.cwd(), 'tests/fixtures/djvu/sources/browser-tiff-5-pages.djvu'));
    const wasmPaths = new Set(
        (
            [
                'evb-djvulibre.mjs',
                'evb-djvulibre.wasm',
                'evb-qpdf.mjs',
                'evb-qpdf.wasm',
                'evb-pdf-page-ops.wasm',
                'evb-raster-io.wasm',
            ] as const
        ).map(browserWasmPath),
    );
    server = createServer((_request, response) => {
        const pathname = new URL(_request.url ?? '/', 'http://localhost').pathname;
        const worker = saveWorkers.get(pathname);
        if (worker) {
            response.writeHead(200, {'content-type': 'text/javascript'});
            response.end(worker);
            return;
        }
        if (wasmPaths.has(pathname)) {
            void readFile(resolve(process.cwd(), 'public', pathname.slice(1))).then(
                (bytes) => {
                    response.writeHead(200, {'content-type': pathname.endsWith('.mjs') ? 'text/javascript' : 'application/wasm'});
                    response.end(bytes);
                },
                () => {
                    response.writeHead(404);
                    response.end();
                },
            );
            return;
        }
        if (_request.url === '/browserPdfCombine.worker.ts') {
            response.writeHead(200, {'content-type': 'text/javascript'});
            response.end(combineWorkerBytes);
            return;
        }
        if (pathname === browserWasmPath('evb-pdf-image-combine-host.wasm')) {
            response.writeHead(200, {'content-type': 'application/wasm'});
            response.end(combineWasmBytes);
            return;
        }
        if (_request.url === '/fixtures/bitonal-faint-pencil.djvu') {
            response.writeHead(200, {'content-type': 'application/octet-stream'});
            response.end(djvuBytes);
            return;
        }
        if (_request.url === '/fixtures/mixed-dpi.djvu') {
            response.writeHead(200, {'content-type': 'application/octet-stream'});
            response.end(mixedDpiDjvuBytes);
            return;
        }
        if (_request.url === '/fixtures/browser-tiff-5-pages.djvu') {
            response.writeHead(200, {'content-type': 'application/octet-stream'});
            response.end(tiffDjvuBytes);
            return;
        }
        if (_request.url === '/fixtures/browser-boundary-501-pages.djvu') {
            response.writeHead(200, {'content-type': 'application/octet-stream'});
            response.end(boundaryDjvuBytes);
            return;
        }
        if (_request.url?.startsWith('/pdf/')) {
            void respondWithPdfjsAsset(_request.url, response);
            return;
        }
        response.writeHead(200, {'content-type': 'text/html'});
        response.end('<!doctype html><title>Browser DjVu finalization acceptance</title>');
    });
    await new Promise<void>((resolveListen, rejectListen) => {
        server.once('error', rejectListen);
        server.listen(0, '127.0.0.1', resolveListen);
    });
    const address = server.address();
    if (!address || typeof address === 'string') {
        throw new Error('Browser DjVu finalization acceptance harness did not bind a TCP port');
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

describe('browser DjVu finalization acceptance in Chromium', () => {
    it('converts a tracked DjVu fixture and reopens the generated PDF', async () => {
        const browser = await connectOrLaunchChromium();
        try {
            const page = await browser.newPage();
            await page.goto(origin);
            await page.addScriptTag({
                path: bundlePath,
                type: 'module',
            });
            // An injected module script runs after it is attached, not before
            // addScriptTag resolves: wait for its entry point to exist.
            await page.waitForFunction(() => typeof Reflect.get(globalThis, '__evbRunBrowserDjvuFinalizationAcceptance') === 'function');
            const result = await page.evaluate(async () => {
                const run = Reflect.get(globalThis, '__evbRunBrowserDjvuFinalizationAcceptance');
                if (typeof run !== 'function') {
                    throw new Error('Browser DjVu finalization acceptance entry point was not installed');
                }
                return run();
            });
            expect(result).toEqual({
                sourceByteLength: 1564,
                openSuccess: true,
                openPageCount: 2,
                openTerminalStatus: 'completed',
                resultSuccess: true,
                terminalStatus: 'completed',
                generatedPdfHeader: '%PDF-',
                reopenedPageCount: 2,
            });
        } finally {
            await closeChromiumBrowser(browser);
        }
    });

    it('preserves direct JPEG bytes and rendered pixels with worker canvas', async () => {
        const browser = await connectOrLaunchChromium();
        try {
            const exports = [];
            for (const useWorkerCanvas of [true, false]) {
                const page = await browser.newPage();
                try {
                    if (!useWorkerCanvas) {
                        await page.route('**/browserDjvuEngine.worker.ts', async (route) => {
                            const response = await route.fetch();
                            await route.fulfill({
                                response,
                                body: `Reflect.set(globalThis, 'OffscreenCanvas', undefined);\n${await response.text()}`,
                            });
                        });
                    }
                    await page.goto(origin);
                    await page.addScriptTag({path: bundlePath, type: 'module'});
                    await page.waitForFunction(() => typeof Reflect.get(globalThis, '__evbInstallDirectDjvuJpegAcceptance') === 'function');
                    await page.evaluate(() => Reflect.get(globalThis, '__evbInstallDirectDjvuJpegAcceptance')());
                    await page.getByRole('button', {name: 'Export direct PDF'}).click();
                    await page.waitForFunction(() => Reflect.get(globalThis, '__evbDirectDjvuJpegResult'));
                    const result = await page.evaluate(() => Reflect.get(globalThis, '__evbDirectDjvuJpegResult'));
                    expect(result.error).toBeUndefined();
                    exports.push(Buffer.from(result.pdf, 'base64'));
                } finally {
                    await page.close();
                }
            }

            const images = [];
            const rasters = [];
            for (const [index, bytes] of exports.entries()) {
                const pdf = await PDFDocument.load(bytes);
                const pages = pdf.getPages();
                expect(pages.map((page) => page.getSize())).toEqual([
                    {width: 122.88, height: 122.88},
                    {width: 640, height: 480},
                ]);
                images.push(
                    pages.map((page, pageIndex) => {
                        const resources = page.node.Resources()!.lookup(PDFName.of('XObject'), PDFDict);
                        const keys = resources.keys();
                        expect(keys).toHaveLength(1);
                        const image = resources.lookup(keys[0]!, PDFStream);
                        expect(image.dict.get(PDFName.of('Filter'))).toBe(PDFName.of('DCTDecode'));
                        expect(['Width', 'Height'].map((key) => image.dict.lookup(PDFName.of(key), PDFNumber).asNumber())).toEqual(
                            pageIndex === 0 ? [256, 256] : [320, 240],
                        );
                        return image.getContents();
                    }),
                );
                const pdfPath = join(temporaryDirectory, `direct-jpeg-${index}.pdf`);
                const prefix = join(temporaryDirectory, `direct-jpeg-${index}`);
                await writeFile(pdfPath, bytes);
                execFileSync(resolveExternalPdfOracle('pdftoppm'), ['-r', '36', pdfPath, prefix]);
                rasters.push(await Promise.all([readFile(`${prefix}-1.ppm`), readFile(`${prefix}-2.ppm`)]));
            }
            expect(images[0]).toEqual(images[1]);
            expect(rasters[0]).toEqual(rasters[1]);
        } finally {
            await closeChromiumBrowser(browser);
        }
    });

    it.each([1, 2, 3])('keeps every image from two overlapping folder exports: run %s', async () => {
        const browser = await connectOrLaunchChromium();
        try {
            const page = await browser.newPage();
            await page.goto(origin);
            await page.addScriptTag({
                path: bundlePath,
                type: 'module',
            });
            await page.waitForFunction(() => typeof Reflect.get(globalThis, '__evbInstallConcurrentFolderAcceptance') === 'function');
            await page.evaluate(() => Reflect.get(globalThis, '__evbInstallConcurrentFolderAcceptance')());
            await page.locator('#concurrent-folder-export').click();
            await page.waitForFunction(() => Boolean(document.querySelector('#concurrent-folder-result')?.textContent));
            const outcome = JSON.parse(await page.locator('#concurrent-folder-result').innerText()) as {
                results: Array<{success: boolean}>;
                savedPages: number;
                files: Array<{
                    name: string;
                    bytesBase64: string;
                    decodable: boolean;
                }>;
            };
            expect(outcome.results.map((result) => result.success)).toEqual([true, true]);
            expect(outcome.savedPages).toBe(2);
            expect(outcome.files.map((file) => file.name)).toEqual([
                'document-pages-001-1.jpg',
                'document-pages-001.jpg',
                'document-pages-002-1.jpg',
                'document-pages-002.jpg',
            ]);
            for (const file of outcome.files) {
                expect(file.decodable).toBe(true);
                expect(Buffer.from(file.bytesBase64, 'base64').byteLength).toBeGreaterThan(100);
            }
        } finally {
            await closeChromiumBrowser(browser);
        }
    });

    it.each(['encode', 'open', 'write', 'replaced', 'nonempty', 'changed-empty', 'abort-unknown', 'close-unknown'])(
        'keeps completed folder images and only cleans a provably empty failed page: %s',
        async (mode) => {
            const browser = await connectOrLaunchChromium();
            try {
                const page = await browser.newPage();
                page.on('pageerror', (error) => console.log('[browser export acceptance]', error.message));
                await page.goto(origin);
                await page.addScriptTag({
                    path: bundlePath,
                    type: 'module',
                });
                await page.waitForFunction(() => typeof Reflect.get(globalThis, '__evbInstallFolderFailureAcceptance') === 'function');
                await page.evaluate((value) => Reflect.get(globalThis, '__evbInstallFolderFailureAcceptance')(value), mode);
                await page.locator('#folder-failure-export').click();
                if (mode === 'encode') {
                    const failedFiles = await page.evaluate(() => Reflect.get(globalThis, '__evbReadFailedFolderImages')());
                    expect(failedFiles.map((file: {name: string}) => file.name)).toEqual(['document-pages-001.jpg']);
                }
                await expect.poll(() => page.locator('#folder-failure-result').textContent()).not.toBe('');
                const outcome = JSON.parse(await page.locator('#folder-failure-result').innerText()) as {
                    error: string;
                    failed: Array<{
                        name: string;
                        bytesBase64: string;
                        decodable: boolean;
                    }>;
                    retried: Array<{
                        name: string;
                        bytesBase64: string;
                        decodable: boolean;
                    }>;
                    retainedOutputs: boolean[];
                };
                expect(outcome.error).not.toBe('');
                const removesEmpty = ['encode', 'open', 'write'].includes(mode);
                expect(outcome.failed.map((file) => file.name)).toEqual(
                    removesEmpty ? ['document-pages-001.jpg'] : ['document-pages-001.jpg', 'document-pages-002.jpg'],
                );
                expect(outcome.failed[0]?.decodable).toBe(true);
                expect(outcome.retainedOutputs.filter(Boolean)).toEqual([]);
                if (mode === 'replaced' || mode === 'nonempty') {
                    expect(Buffer.from(outcome.failed[1]!.bytesBase64, 'base64').toString()).toBe('external revision');
                }
                if (mode === 'close-unknown') {
                    expect(outcome.failed[1]?.decodable).toBe(true);
                }
                if (mode === 'encode') {
                    expect(outcome.retried.map((file) => file.name)).toEqual([
                        'document-pages-001-1.jpg',
                        'document-pages-001.jpg',
                        'document-pages-002.jpg',
                    ]);
                    expect(outcome.retried.every((file) => file.decodable)).toBe(true);
                    expect(outcome.retried.find((file) => file.name === 'document-pages-001.jpg')?.bytesBase64).toBe(
                        outcome.failed[0]!.bytesBase64,
                    );
                }
            } finally {
                await closeChromiumBrowser(browser);
            }
        },
    );
});
