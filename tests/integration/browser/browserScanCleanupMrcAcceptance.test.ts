import { createHash } from 'node:crypto';
import { browserWasmPath } from '@app/platform/browser/browserWasmAssets';
import { mkdir, mkdtemp, readFile, rm, writeFile } from 'node:fs/promises';
import { createServer, type Server } from 'node:http';
import { join, resolve } from 'node:path';
import { build } from 'esbuild';
import type { Page } from 'playwright';
import { afterAll, beforeAll, describe, expect, it } from 'vitest';
import { createScanCleanupMrcPdf, SCAN_CLEANUP_MRC_FIXTURE, type IScanCleanupMrcFixturePage } from '@tests/helpers/scanCleanupMrcFixture';
import { closeChromiumBrowser, connectOrLaunchChromium } from './browserIntegrationChromium';

/*
 * Browser Scan Cleanup's compact MRC reads and ink calibration in Chromium
 * through the app's real workers: page-ops ops 46/47/49 over a Blob by
 * `FileReaderSync` ranges, and cleanup ops 4/5 on Host A (a plain page) and
 * Host B (a cross-origin isolated page, threaded engine). Both hosts must read
 * the same layers, calibrate the same ink, and name the build they ran.
 */

const SERVED = {
    '/entry.js': 'entry.js',
    '/browserPageOps.worker.ts': 'page-ops-worker.js',
    '/browserScanCleanup.worker.ts': 'scan-cleanup-worker.js',
    '/nativeWasmThread.worker.ts': 'native-wasm-thread-worker.js',
} as const;
const WASM = ['evb-pdf-page-ops', 'evb-scan-cleanup', 'evb-scan-cleanup-threads', 'evb-raster-io'] as const;
const PAGE_COUNT = 15;
const THIN_PAGES = new Set([6, 12]);
const GLOBALS_PAGE = 15;

let temporaryDirectory = '';
const servers: Server[] = [];
const origins = { plain: '', isolated: '' };

const sha256 = (bytes: Uint8Array) => createHash('sha256').update(bytes).digest('hex');

beforeAll(async () => {
    await mkdir(join(process.cwd(), '.devkit'), { recursive: true });
    temporaryDirectory = await mkdtemp(join(process.cwd(), '.devkit/browser-scan-cleanup-mrc-'));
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
        bundle('tests/integration/browser/browserScanCleanupMrcAcceptanceEntry.ts', SERVED['/entry.js']),
        bundle('app/platform/browser-api/browserPageOps.worker.ts', SERVED['/browserPageOps.worker.ts']),
        bundle('app/platform/browser-api/browserScanCleanup.worker.ts', SERVED['/browserScanCleanup.worker.ts']),
        bundle('app/platform/browser/nativeWasmThread.worker.ts', SERVED['/nativeWasmThread.worker.ts']),
    ]);
    const pages = Array.from({ length: PAGE_COUNT }, (_, index): IScanCleanupMrcFixturePage => {
        const pageNumber = index + 1;
        if (pageNumber === GLOBALS_PAGE) {
            return { mask: 'globals' };
        }
        return THIN_PAGES.has(pageNumber) ? { mask: 'thin', maskDecode: 'inverted' } : { mask: 'thick' };
    });
    await writeFile(join(temporaryDirectory, 'fixture.pdf'), (await createScanCleanupMrcPdf(pages)).bytes);
    const files: Record<string, { path: string; type: string }> = {
        ...Object.fromEntries(
            Object.entries(SERVED).map(([url, name]) => [url, { path: join(temporaryDirectory, name), type: 'text/javascript' }]),
        ),
        ...Object.fromEntries(
            WASM.map((name) => [
                browserWasmPath(`${name}.wasm`),
                { path: resolve(process.cwd(), `public/wasm/${name}.wasm`), type: 'application/wasm' },
            ]),
        ),
        '/fixture.pdf': { path: join(temporaryDirectory, 'fixture.pdf'), type: 'application/pdf' },
    };
    for (const isolated of [false, true]) {
        // Isolation headers ride every response, as the hosted Web app and MV3 viewer send them.
        const headers: Record<string, string> = isolated
            ? { 'cross-origin-opener-policy': 'same-origin', 'cross-origin-embedder-policy': 'require-corp' }
            : {};
        const server = createServer((request, response) => {
            const file = files[new URL(request.url ?? '/', 'http://localhost').pathname];
            if (!file) {
                response.writeHead(200, { ...headers, 'content-type': 'text/html' });
                response.end('<!doctype html><title>Scan Cleanup MRC acceptance</title><script type="module" src="/entry.js"></script>');
                return;
            }
            void readFile(file.path).then((body) => {
                response.writeHead(200, { ...headers, 'content-type': file.type });
                response.end(body);
            });
        });
        await new Promise<void>((resolveListen, rejectListen) => {
            server.once('error', rejectListen);
            server.listen(0, '127.0.0.1', resolveListen);
        });
        const address = server.address();
        if (!address || typeof address === 'string') {
            throw new Error('Scan Cleanup MRC acceptance harness did not bind a TCP port');
        }
        servers.push(server);
        origins[isolated ? 'isolated' : 'plain'] = `http://127.0.0.1:${String(address.port)}`;
    }
});

afterAll(async () => {
    await Promise.all(servers.map((server) => new Promise<void>((resolveClose) => server.close(() => resolveClose()))));
    await rm(temporaryDirectory, { force: true, recursive: true });
});

interface IAcceptanceResult {
    crossOriginIsolated: boolean;
    planned: number[];
    accepted: number[];
    digests: Record<string, { selection: string; background: string; foreground: string }>;
    preview: { selectionEncoding: string; foreground: string; backgroundDpi: number; foregroundDpi: number } | null;
    roles: string[];
    engineSha256s: string[];
    priorStatus: string | null;
    pageInkConsistencies: unknown[];
    calibrationMs: number;
}

async function runAcceptance(page: Page, origin: string) {
    const errors: string[] = [];
    page.on('pageerror', (error) => errors.push(error.message));
    await page.goto(origin);
    await page.waitForFunction(() => typeof Reflect.get(globalThis, '__evbRunScanCleanupMrcAcceptance') === 'function');
    const result = await page.evaluate(
        async (pageCount) =>
            (Reflect.get(globalThis, '__evbRunScanCleanupMrcAcceptance') as (count: number) => Promise<unknown>)(pageCount),
        PAGE_COUNT,
    );
    expect(errors).toEqual([]);
    return result as IAcceptanceResult;
}

describe('browser Scan Cleanup compact MRC reads and ink calibration in Chromium', () => {
    it('reads the same layers and calibrates the same ink on Host A and Host B, naming the build that ran', async () => {
        const browser = await connectOrLaunchChromium();
        try {
            const results: Record<'plain' | 'isolated', IAcceptanceResult> = {} as never;
            for (const host of ['plain', 'isolated'] as const) {
                const context = await browser.newContext();
                try {
                    results[host] = await runAcceptance(await context.newPage(), origins[host]);
                } finally {
                    await context.close();
                }
            }
            const evidence = join(process.cwd(), '.devkit/browser-integration/scan-cleanup-mrc');
            await mkdir(evidence, { recursive: true });
            await writeFile(join(evidence, 'acceptance.json'), JSON.stringify(results, null, 2));

            const expectedPages = Array.from({ length: PAGE_COUNT - 1 }, (_, index) => index + 1);
            for (const host of ['plain', 'isolated'] as const) {
                const result = results[host];
                // The globals page is never planned; every other page's layers are read.
                expect(result.planned).toEqual(expectedPages);
                expect(result.accepted).toEqual(expectedPages);
                for (const pageNumber of expectedPages) {
                    const digest = result.digests[String(pageNumber)]!;
                    expect(digest.foreground).toBe(sha256(SCAN_CLEANUP_MRC_FIXTURE.foreground));
                    expect(digest.selection).toBe(
                        sha256(THIN_PAGES.has(pageNumber) ? SCAN_CLEANUP_MRC_FIXTURE.thinMask : SCAN_CLEANUP_MRC_FIXTURE.thickMask),
                    );
                }
                expect(result.preview).toEqual({
                    selectionEncoding: 'raster',
                    foreground: sha256(SCAN_CLEANUP_MRC_FIXTURE.foreground),
                    backgroundDpi: 150,
                    foregroundDpi: 300,
                });
                expect(result.priorStatus).toBe('calibrated');
                expect(result.engineSha256s).toHaveLength(1);
            }
            expect(results.plain.crossOriginIsolated).toBe(false);
            expect(results.plain.roles).toEqual(['scanCleanup']);
            expect(results.isolated.crossOriginIsolated).toBe(true);
            expect(results.isolated.roles).toEqual(['scanCleanupThreads']);
            expect(results.isolated.engineSha256s[0]).not.toBe(results.plain.engineSha256s[0]);
            // Both builds read identical layers and reach the identical prior and per-page samples.
            expect(results.isolated.digests).toEqual(results.plain.digests);
            expect(results.isolated.pageInkConsistencies).toEqual(results.plain.pageInkConsistencies);
            expect(results.plain.pageInkConsistencies.every((consistency) => consistency !== undefined && consistency !== null)).toBe(true);
        } finally {
            await closeChromiumBrowser(browser);
        }
    });
});
