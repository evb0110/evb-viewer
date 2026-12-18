import { browserWasmPath } from '@app/platform/browser/browserWasmAssets';
import { execFileSync, spawnSync } from 'node:child_process';
import { createHash } from 'node:crypto';
import { mkdir, mkdtemp, readFile, rm, writeFile } from 'node:fs/promises';
import { createServer, type Server } from 'node:http';
import { join, resolve } from 'node:path';
import { build } from 'esbuild';
import { PDFDict, PDFDocument, PDFHexString, PDFName, PDFRawStream, PDFString } from 'pdf-lib';
import type { Page } from 'playwright';
import { afterAll, beforeAll, describe, expect, it } from 'vitest';
import type { JsonValue, ScanSummary } from '@contracts/engine.generated';
import { verifyScanCleanupProvenanceStampHex } from '@evb/scan-cleanup/core/provenanceStamp';
import { resolveExternalPdfOracle } from '@tests/helpers/externalPdfOracle';
import { createScanCleanupMrcPdf, type IScanCleanupMrcFixturePage } from '@tests/helpers/scanCleanupMrcFixture';
import { closeChromiumBrowser, connectOrLaunchChromium } from './browserIntegrationChromium';

/*
 * Browser Scan Cleanup's compact MRC detection, preview, ink-calibrated B&W
 * conversion, Auto compact preservation, and threshold behavior in real
 * Chromium through the unified Rust document engine (`evb-engine.wasm` on a
 * plain page and `evb-engine-threads.wasm` on a cross-origin isolated page).
 */

const SERVED = {
    '/entry.js': 'entry.js',
    '/engine.worker.ts': 'engine-worker.js',
    '/nativeWasmThread.worker.ts': 'native-wasm-thread-worker.js',
} as const;
const WASM = ['evb-engine', 'evb-engine-threads'] as const;
const PNG_MAGIC = [0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a];
const PAGE_COUNT = 15;
const THIN_PAGES = new Set([6, 12]);
const GLOBALS_PAGE = 15;

let temporaryDirectory = '';
let fixtureBytes: Uint8Array;
const servers: Server[] = [];
const origins = { plain: '', isolated: '' };
const fetchedWasm: Record<'plain' | 'isolated', string[]> = { plain: [], isolated: [] };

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
        bundle('app/platform/browser-api/engine.worker.ts', SERVED['/engine.worker.ts']),
        bundle('app/platform/browser/nativeWasmThread.worker.ts', SERVED['/nativeWasmThread.worker.ts']),
    ]);
    // The JBIG2 masks encode PBM ink as 1 (black). In PDF DeviceGray /SMask,
    // JBIG2Decode maps 1 -> 0 (transparent), so /Decode [1 0] selects dark ink
    // over the light paper background (verified against Poppler pdftoppm).
    const pages = Array.from({ length: PAGE_COUNT }, (_, index): IScanCleanupMrcFixturePage => {
        const pageNumber = index + 1;
        const mask = pageNumber === GLOBALS_PAGE ? 'globals' : THIN_PAGES.has(pageNumber) ? 'thin' : 'thick';
        return { mask, maskDecode: 'inverted' };
    });
    fixtureBytes = (await createScanCleanupMrcPdf(pages)).bytes;
    await writeFile(join(temporaryDirectory, 'fixture.pdf'), fixtureBytes);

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
    const wasmByPath = new Map<string, string>(WASM.map((name) => [browserWasmPath(`${name}.wasm`), `${name}.wasm`]));

    for (const isolated of [false, true]) {
        const hostKey = isolated ? 'isolated' : 'plain';
        // Isolation headers ride every response, as the hosted Web app and MV3 viewer send them.
        const headers: Record<string, string> = isolated
            ? { 'cross-origin-opener-policy': 'same-origin', 'cross-origin-embedder-policy': 'require-corp' }
            : {};
        const server = createServer((request, response) => {
            const pathname = new URL(request.url ?? '/', 'http://localhost').pathname;
            const wasmName = wasmByPath.get(pathname);
            if (wasmName) {
                fetchedWasm[hostKey].push(wasmName);
            }
            const file = files[pathname];
            if (!file) {
                response.writeHead(200, { ...headers, 'content-type': 'text/html' });
                response.end('<!doctype html><title>Scan Cleanup MRC acceptance</title><script type="module" src="/entry.js"></script>');
                return;
            }
            void readFile(file.path).then((body) => {
                response.writeHead(200, { ...headers, 'content-type': file.type, 'cache-control': 'no-store' });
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
        origins[hostKey] = `http://127.0.0.1:${String(address.port)}`;
    }
});

afterAll(async () => {
    await Promise.all(servers.map((server) => new Promise<void>((resolveClose) => server.close(() => resolveClose()))));
    await rm(temporaryDirectory, { force: true, recursive: true });
});

interface IMrcAcceptanceResult {
    crossOriginIsolated: boolean;
    detectionCount: number;
    detectedPages: Array<{
        pageNumber: number;
        classification: string;
        recommendedOutputMode: string | null;
        sourceDpi: number | null;
    }>;
    preview: {
        totalPages: number;
        rawWidthPx: number;
        rawHeightPx: number;
        outputCount: number;
        rawHeader: number[];
        firstOutputHeader: number[];
    };
    bw: {
        base64: string;
        summary: ScanSummary | null;
        resolvedPlanSha256: string | null;
        diagnostics: JsonValue[];
        ms: number;
    };
    auto: {
        base64: string;
        summary: ScanSummary | null;
        resolvedPlanSha256: string | null;
        diagnostics: JsonValue[];
    };
    threshold: {
        thinBase64: string;
        thickBase64: string;
        thinPlanSha256: string | null;
        thickPlanSha256: string | null;
    };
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
    return result as IMrcAcceptanceResult;
}

async function checkWithIndependentReaders(bytes: Uint8Array, name: string, expectedPages: number) {
    const file = join(temporaryDirectory, name);
    await writeFile(file, bytes);
    const qpdf = spawnSync('qpdf', ['--check', file], { encoding: 'utf8' });
    if (qpdf.error === undefined) {
        expect(qpdf.status, qpdf.stderr + qpdf.stdout).toBe(0);
    }
    const info = execFileSync(resolveExternalPdfOracle('pdfinfo'), [file], { encoding: 'utf8' });
    expect(info).toMatch(new RegExp(`Pages:\\s+${String(expectedPages)}\\b`, 'u'));
}

function readProvenanceHex(pdf: PDFDocument) {
    const info = pdf.context.lookup(pdf.context.trailerInfo.Info, PDFDict);
    const raw = info.get(PDFName.of('EVBScanCleanup'));
    if (!(raw instanceof PDFHexString || raw instanceof PDFString)) {
        throw new Error('Expected EVBScanCleanup provenance stamp in PDF Info dictionary');
    }
    return raw.decodeText();
}

function collectPageImageBits(pdf: PDFDocument) {
    return pdf.getPages().map((page) => {
        const xobjects = page.node.Resources()?.lookup(PDFName.of('XObject'));
        const bits: Array<string | null> = [];
        if (xobjects instanceof PDFDict) {
            for (const ref of xobjects.values()) {
                const stream = pdf.context.lookup(ref);
                if (stream instanceof PDFRawStream && stream.dict.lookup(PDFName.of('Subtype'))?.toString() === '/Image') {
                    bits.push(stream.dict.lookup(PDFName.of('BitsPerComponent'))?.toString() ?? null);
                }
            }
        }
        return bits;
    });
}

describe('browser Scan Cleanup compact MRC detection, calibration, preservation and threshold in Chromium', () => {
    it('runs compact MRC detection, preview, B&W calibration, Auto preservation and threshold controls through evb-engine on plain and isolated origins', async () => {
        const browser = await connectOrLaunchChromium();
        try {
            const plainContext = await browser.newContext();
            let plain: IMrcAcceptanceResult;
            try {
                plain = await runAcceptance(await plainContext.newPage(), origins.plain);
            } finally {
                await plainContext.close();
            }

            const isolatedContext = await browser.newContext();
            let isolated: IMrcAcceptanceResult;
            try {
                isolated = await runAcceptance(await isolatedContext.newPage(), origins.isolated);
            } finally {
                await isolatedContext.close();
            }

            const sourceSha256 = sha256(fixtureBytes);
            expect(plain.crossOriginIsolated).toBe(false);
            expect(isolated.crossOriginIsolated).toBe(true);
            expect(fetchedWasm.plain).toContain('evb-engine.wasm');
            expect(fetchedWasm.plain).not.toContain('evb-engine-threads.wasm');
            expect(fetchedWasm.isolated).toContain('evb-engine-threads.wasm');

            for (const [host, result] of [
                ['plain', plain],
                ['isolated', isolated],
            ] as const) {
                expect(result.detectionCount).toBe(PAGE_COUNT);
                expect(result.detectedPages.map((entry) => entry.pageNumber)).toEqual(
                    Array.from({ length: PAGE_COUNT }, (_, index) => index + 1),
                );
                expect(result.detectedPages.every((entry) => entry.sourceDpi === 300)).toBe(true);

                expect(result.preview).toMatchObject({
                    totalPages: PAGE_COUNT,
                    outputCount: 1,
                    rawHeader: PNG_MAGIC,
                    firstOutputHeader: PNG_MAGIC,
                });
                expect(result.preview.rawWidthPx).toBeGreaterThan(0);
                expect(result.preview.rawHeightPx).toBeGreaterThan(0);

                // B&W conversion covers pages 1..14 trusted MRC ink calibration + page 15 /JBIG2Globals fallback.
                expect(result.bw.summary).toMatchObject({ inputPages: PAGE_COUNT, outputPages: PAGE_COUNT });
                expect(result.bw.diagnostics).toHaveLength(PAGE_COUNT);
                for (const row of result.bw.diagnostics) {
                    expect(row).toMatchObject({
                        semanticMode: 'bw',
                        representation: 'bilevel',
                        sourceDpi: 300,
                        sourceBackgroundDpi: 150,
                    });
                }
                const bwBytes = Buffer.from(result.bw.base64, 'base64');
                await checkWithIndependentReaders(bwBytes, `mrc-bw-${host}.pdf`, PAGE_COUNT);
                const bwPdf = await PDFDocument.load(bwBytes);
                expect(verifyScanCleanupProvenanceStampHex(readProvenanceHex(bwPdf), { expectedSourceSha256: sourceSha256 }).status).toBe(
                    'valid',
                );
                const pageImageBits = collectPageImageBits(bwPdf);
                expect(pageImageBits).toHaveLength(PAGE_COUNT);
                for (const bits of pageImageBits) {
                    expect(bits.length).toBeGreaterThan(0);
                    expect(bits.every((value) => value === '1')).toBe(true);
                }

                // Auto mode preserves compact MRC without ballooning output size.
                expect(result.auto.summary).toMatchObject({ inputPages: PAGE_COUNT, outputPages: PAGE_COUNT });
                const autoBytes = Buffer.from(result.auto.base64, 'base64');
                await checkWithIndependentReaders(autoBytes, `mrc-auto-${host}.pdf`, PAGE_COUNT);
                const autoPdf = await PDFDocument.load(autoBytes);
                expect(verifyScanCleanupProvenanceStampHex(readProvenanceHex(autoPdf), { expectedSourceSha256: sourceSha256 }).status).toBe(
                    'valid',
                );

                // B&W thickness/threshold adjustment changes the resolved plan and output stream.
                const thinBytes = Buffer.from(result.threshold.thinBase64, 'base64');
                const thickBytes = Buffer.from(result.threshold.thickBase64, 'base64');
                await checkWithIndependentReaders(thinBytes, `mrc-thin-${host}.pdf`, 1);
                await checkWithIndependentReaders(thickBytes, `mrc-thick-${host}.pdf`, 1);
                expect(result.threshold.thinPlanSha256).not.toBe(result.threshold.thickPlanSha256);
                expect(sha256(thinBytes)).not.toBe(sha256(thickBytes));
            }

            // Serial and threaded engine builds produce identical detection and plan outcomes.
            expect(isolated.detectedPages).toEqual(plain.detectedPages);
            expect(isolated.bw.resolvedPlanSha256).toBe(plain.bw.resolvedPlanSha256);
            expect(isolated.auto.resolvedPlanSha256).toBe(plain.auto.resolvedPlanSha256);
        } finally {
            await closeChromiumBrowser(browser);
        }
    });
});
