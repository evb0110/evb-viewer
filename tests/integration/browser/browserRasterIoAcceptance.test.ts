import { browserWasmPath } from '@app/platform/browser/browserWasmAssets';
import { mkdir, mkdtemp, readFile, rm } from 'node:fs/promises';
import { createServer, type Server } from 'node:http';
import { join, resolve } from 'node:path';
import { build } from 'esbuild';
import { afterAll, beforeAll, describe, expect, it } from 'vitest';
import { closeChromiumBrowser, connectOrLaunchChromium } from './browserIntegrationChromium';

let server: Server;
let origin = '';
let temporaryDirectory = '';
let wasmResponseGate: Promise<void> | null = null;
let wasmRequestCount = 0;

const SERVED = {
    '/entry.js': 'entry.js',
    '/browserScanCleanup.worker.ts': 'scan-cleanup-worker.js',
    '/browserTiffExport.worker.ts': 'tiff-export-worker.js',
} as const;

beforeAll(async () => {
    await mkdir(join(process.cwd(), '.devkit'), { recursive: true });
    temporaryDirectory = await mkdtemp(join(process.cwd(), '.devkit/browser-raster-io-'));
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
        bundle('tests/integration/browser/browserRasterIoAcceptanceEntry.ts', SERVED['/entry.js']),
        bundle('app/platform/browser-api/browserScanCleanup.worker.ts', SERVED['/browserScanCleanup.worker.ts']),
        bundle('app/platform/browser-api/browserTiffExport.worker.ts', SERVED['/browserTiffExport.worker.ts']),
    ]);
    const files: Record<string, { path: string; type: string }> = {
        ...Object.fromEntries(
            Object.entries(SERVED).map(([url, name]) => [url, { path: join(temporaryDirectory, name), type: 'text/javascript' }]),
        ),
        [browserWasmPath('evb-raster-io.wasm')]: {
            path: resolve(process.cwd(), 'public/wasm/evb-raster-io.wasm'),
            type: 'application/wasm',
        },
    };
    server = createServer((request, response) => {
        const pathname = (request.url ?? '/').split('?', 1)[0] ?? '/';
        const file = files[pathname];
        if (!file) {
            response.writeHead(200, { 'content-type': 'text/html' });
            response.end('<!doctype html><title>Browser raster I/O acceptance</title><script type="module" src="/entry.js"></script>');
            return;
        }
        const send = () =>
            void readFile(file.path).then((body) => {
                response.writeHead(200, {
                    'content-type': file.type,
                    'cache-control': 'no-store',
                });
                response.end(body);
            });
        if (pathname === browserWasmPath('evb-raster-io.wasm')) {
            wasmRequestCount += 1;
            if (wasmResponseGate !== null) {
                void wasmResponseGate.then(send);
                return;
            }
        }
        send();
    });
    await new Promise<void>((resolveListen, rejectListen) => {
        server.once('error', rejectListen);
        server.listen(0, '127.0.0.1', resolveListen);
    });
    const address = server.address();
    if (!address || typeof address === 'string') {
        throw new Error('Browser raster I/O acceptance harness did not bind a TCP port');
    }
    origin = `http://127.0.0.1:${address.port}`;
});

afterAll(async () => {
    if (server) {
        await new Promise<void>((resolveClose) => server.close(() => resolveClose()));
    }
    await rm(temporaryDirectory, { force: true, recursive: true });
});

describe('browser raster I/O WASM acceptance in real Chromium (W06-1 and W06-3)', () => {
    it('runs W06-1 instant Canvas fallback on delayed Wasm delivery then Wasm fast PNG once ready, and W06-3 OPFS-staged Deflate TIFF + dynamic split + K1 cancellation', async () => {
        const browser = await connectOrLaunchChromium();
        try {
            // 1. W06-1: deterministic HTTP gate holds Wasm response until cold Canvas encode returns,
            //    then releases Wasm and verifies the warm encode uses Rust Wasm.
            const gate = Promise.withResolvers<void>();
            wasmResponseGate = gate.promise;
            wasmRequestCount = 0;
            const pngContext = await browser.newContext();
            try {
                const page = await pngContext.newPage();
                await page.goto(origin);
                await page.waitForFunction(() => Boolean(Reflect.get(globalThis, '__evbRasterIoAcceptance')));
                const coldResult = (await page.evaluate(() =>
                    (
                        Reflect.get(globalThis, '__evbRasterIoAcceptance') as {
                            startColdPreviewPngWhileWasmHeld: () => Promise<{
                                coldColorType: number;
                                expectedHash: string;
                                coldHash: string;
                                coldPngBytes: number;
                            }>;
                        }
                    ).startColdPreviewPngWhileWasmHeld(),
                )) as {
                    coldColorType: number;
                    expectedHash: string;
                    coldHash: string;
                    coldPngBytes: number;
                };

                // Cold encode returned BEFORE the held Wasm HTTP response was released,
                // proving it took the browser's Canvas encoder without waiting on Wasm.
                expect(coldResult.coldColorType).toBe(6);
                expect(coldResult.coldHash).toBe(coldResult.expectedHash);

                // Release the Wasm HTTP response and verify warm encode switches to Rust Wasm.
                wasmResponseGate = null;
                gate.resolve();
                const warmResult = (await page.evaluate(() =>
                    (
                        Reflect.get(globalThis, '__evbRasterIoAcceptance') as {
                            finishWarmPreviewPngAfterWasmReleased: () => Promise<{
                                warmFilter: number;
                                warmHash: string;
                                warmPngBytes: number;
                            }>;
                        }
                    ).finishWarmPreviewPngAfterWasmReleased(),
                )) as {
                    warmFilter: number;
                    warmHash: string;
                    warmPngBytes: number;
                };

                expect(wasmRequestCount).toBeGreaterThanOrEqual(1);
                expect(warmResult.warmFilter).toBe(2);
                expect(warmResult.warmHash).toBe(coldResult.expectedHash);
            } finally {
                wasmResponseGate = null;
                gate.resolve();
                await pngContext.close();
            }

            // 2. W06-3: real Chromium OPFS FileSystemSyncAccessHandle staging, Deflate multi-page TIFF, dynamic split,
            //    K1 cancel cleanup, and abandoned session reclamation while preserving locked active siblings.
            wasmResponseGate = null;
            const tiffContext = await browser.newContext();
            try {
                const page = await tiffContext.newPage();
                await page.goto(origin);
                await page.waitForFunction(() => Boolean(Reflect.get(globalThis, '__evbRasterIoAcceptance')));
                const tiffResult = (await page.evaluate(() =>
                    (
                        Reflect.get(globalThis, '__evbRasterIoAcceptance') as {
                            stagedMultiPageDeflateTiffAndSplit: () => Promise<{
                                uncompressedBytes: number;
                                compressedBytes: number;
                                expected1: string;
                                expected2: string;
                                decodedSinglePart: Array<{
                                    width: number;
                                    height: number;
                                    compression: number;
                                    predictor: number;
                                    extraSamples: number;
                                    resolutionUnit: number;
                                    dpiX: number;
                                    dpiY: number;
                                    stripCount: number;
                                    rgbaHash: string;
                                }>;
                                remainingAfterSingle: string[];
                                splitLimit: number;
                                splitPartSizes: number[];
                                splitExpectedHashes: string[];
                                splitDecodedHashes: string[];
                                remainingAfterSplit: string[];
                                cancelErrorName: string;
                                remainingAfterCancel: string[];
                            }>;
                        }
                    ).stagedMultiPageDeflateTiffAndSplit(),
                )) as {
                    uncompressedBytes: number;
                    compressedBytes: number;
                    expected1: string;
                    expected2: string;
                    decodedSinglePart: Array<{
                        width: number;
                        height: number;
                        compression: number;
                        predictor: number;
                        extraSamples: number;
                        resolutionUnit: number;
                        dpiX: number;
                        dpiY: number;
                        stripCount: number;
                        rgbaHash: string;
                    }>;
                    remainingAfterSingle: string[];
                    splitLimit: number;
                    splitPartSizes: number[];
                    splitExpectedHashes: string[];
                    splitDecodedHashes: string[];
                    remainingAfterSplit: string[];
                    cancelErrorName: string;
                    remainingAfterCancel: string[];
                };

                expect(tiffResult.compressedBytes).toBeLessThan(tiffResult.uncompressedBytes);
                expect(tiffResult.decodedSinglePart).toHaveLength(2);
                expect(tiffResult.decodedSinglePart[0]).toMatchObject({
                    width: 500,
                    height: 300,
                    compression: 8,
                    predictor: 2,
                    extraSamples: 2,
                    resolutionUnit: 2,
                    dpiX: 240,
                    dpiY: 360,
                    stripCount: 5,
                    rgbaHash: tiffResult.expected1,
                });
                expect(tiffResult.decodedSinglePart[1]).toMatchObject({
                    width: 41,
                    height: 29,
                    compression: 8,
                    predictor: 2,
                    extraSamples: 2,
                    resolutionUnit: 2,
                    dpiX: 150,
                    dpiY: 300,
                    stripCount: 1,
                    rgbaHash: tiffResult.expected2,
                });
                expect(tiffResult.remainingAfterSingle).toEqual([]);

                expect(tiffResult.splitPartSizes.length).toBeGreaterThanOrEqual(2);
                for (const size of tiffResult.splitPartSizes) {
                    expect(size).toBeLessThanOrEqual(tiffResult.splitLimit);
                }
                expect(tiffResult.splitDecodedHashes).toEqual(tiffResult.splitExpectedHashes);
                expect(tiffResult.remainingAfterSplit).toEqual([]);

                expect(tiffResult.cancelErrorName).toBe('AbortError');
                expect(tiffResult.remainingAfterCancel).toEqual([]);

                const reclaimResult = (await page.evaluate(() =>
                    (
                        Reflect.get(globalThis, '__evbRasterIoAcceptance') as {
                            reclaimAbandonedOpfsSessionWhilePreservingActiveSibling: () => Promise<{
                                activeSessionId: string;
                                secondSessionId: string;
                                thirdSessionId: string;
                                entriesAfterSecondOpen: string[];
                                entriesAfterThirdOpen: string[];
                                expectedHash: string;
                                decodedActiveHash: string;
                            }>;
                        }
                    ).reclaimAbandonedOpfsSessionWhilePreservingActiveSibling(),
                )) as {
                    activeSessionId: string;
                    secondSessionId: string;
                    thirdSessionId: string;
                    entriesAfterSecondOpen: string[];
                    entriesAfterThirdOpen: string[];
                    expectedHash: string;
                    decodedActiveHash: string;
                };

                expect(reclaimResult.entriesAfterSecondOpen).not.toContain('session-abandoned-crash');
                expect(reclaimResult.entriesAfterSecondOpen).toContain(reclaimResult.activeSessionId);
                expect(reclaimResult.entriesAfterSecondOpen).toContain(reclaimResult.secondSessionId);
                expect(reclaimResult.entriesAfterThirdOpen).toContain(reclaimResult.activeSessionId);
                expect(reclaimResult.entriesAfterThirdOpen).toContain(reclaimResult.thirdSessionId);
                expect(reclaimResult.decodedActiveHash).toBe(reclaimResult.expectedHash);
            } finally {
                await tiffContext.close();
            }
        } finally {
            await closeChromiumBrowser(browser);
        }
    });
});
