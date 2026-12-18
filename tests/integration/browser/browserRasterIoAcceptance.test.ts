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

const SERVED = {
    '/entry.js': 'entry.js',
    '/engine.worker.ts': 'engine.js',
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
        bundle('app/platform/browser-api/engine.worker.ts', SERVED['/engine.worker.ts']),
    ]);
    const files: Record<string, { path: string; type: string }> = {
        ...Object.fromEntries(
            Object.entries(SERVED).map(([url, name]) => [url, { path: join(temporaryDirectory, name), type: 'text/javascript' }]),
        ),
        [browserWasmPath('evb-engine.wasm')]: { path: resolve(process.cwd(), 'public/wasm/evb-engine.wasm'), type: 'application/wasm' },
    };
    server = createServer((request, response) => {
        const pathname = (request.url ?? '/').split('?', 1)[0] ?? '/';
        const file = files[pathname];
        if (!file) {
            response.writeHead(200, { 'content-type': 'text/html' });
            response.end('<!doctype html><title>Browser raster I/O acceptance</title><script type="module" src="/entry.js"></script>');
            return;
        }
        void readFile(file.path).then((body) => {
            response.writeHead(200, {
                'content-type': file.type,
                'cache-control': 'no-store',
            });
            response.end(body);
        });
    });
    await new Promise<void>((resolveListen, rejectListen) => {
        server.once('error', rejectListen);
        server.listen(0, '127.0.0.1', resolveListen);
    });
    const address = server.address();
    if (!address || typeof address === 'string') {
        throw new Error('Browser raster I/O acceptance harness did not bind a TCP port');
    }
    origin = `http://127.0.0.1:${String(address.port)}`;
});

afterAll(async () => {
    if (server) {
        await new Promise<void>((resolveClose) => server.close(() => resolveClose()));
    }
    await rm(temporaryDirectory, { force: true, recursive: true });
});

describe('browser raster I/O acceptance through evb-engine in real Chromium', () => {
    it('encodes exact Up-filtered PNG with pHYs DPI and staged Deflate multi-page TIFF with dynamic split and cancellation', async () => {
        const browser = await connectOrLaunchChromium();
        try {
            const context = await browser.newContext();
            try {
                const page = await context.newPage();
                await page.goto(origin);
                await page.waitForFunction(() => Boolean(Reflect.get(globalThis, '__evbRasterIoAcceptance')));

                const pngResult = (await page.evaluate(() =>
                    (
                        Reflect.get(globalThis, '__evbRasterIoAcceptance') as {
                            enginePngRoundTrip: () => Promise<{
                                signature: number[];
                                firstFilter: number;
                                hasPhysBeforeIdat: boolean;
                                width: number;
                                height: number;
                                expectedHash: string;
                                decodedHash: string;
                            }>;
                        }
                    ).enginePngRoundTrip(),
                )) as {
                    signature: number[];
                    firstFilter: number;
                    hasPhysBeforeIdat: boolean;
                    width: number;
                    height: number;
                    expectedHash: string;
                    decodedHash: string;
                };

                expect(pngResult).toEqual({
                    signature: [0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a],
                    firstFilter: 2,
                    hasPhysBeforeIdat: true,
                    width: 320,
                    height: 240,
                    expectedHash: pngResult.expectedHash,
                    decodedHash: pngResult.expectedHash,
                });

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
                                splitLimit: number;
                                splitPartSizes: number[];
                                splitExpectedHashes: string[];
                                splitDecodedHashes: string[];
                                cancelErrorName: string;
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
                    splitLimit: number;
                    splitPartSizes: number[];
                    splitExpectedHashes: string[];
                    splitDecodedHashes: string[];
                    cancelErrorName: string;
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

                expect(tiffResult.splitPartSizes.length).toBeGreaterThanOrEqual(2);
                for (const size of tiffResult.splitPartSizes) {
                    expect(size).toBeLessThanOrEqual(tiffResult.splitLimit);
                }
                expect(tiffResult.splitDecodedHashes).toEqual(tiffResult.splitExpectedHashes);

                expect(tiffResult.cancelErrorName).toBe('AbortError');
            } finally {
                await context.close();
            }
        } finally {
            await closeChromiumBrowser(browser);
        }
    });
});
