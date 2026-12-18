import { browserWasmPath } from '@app/platform/browser/browserWasmAssets';
import { execFileSync, spawnSync } from 'node:child_process';
import { createHash } from 'node:crypto';
import { mkdir, mkdtemp, readFile, rm, writeFile } from 'node:fs/promises';
import { createServer, type Server } from 'node:http';
import { join, resolve } from 'node:path';
import { build } from 'esbuild';
import { PDFDict, PDFDocument, PDFHexString, PDFName, PDFString } from 'pdf-lib';
import { chromium, type Browser, type BrowserContext, type Page } from 'playwright';
import { afterAll, beforeAll, describe, expect, it } from 'vitest';
import { decodeScanCleanupProvenanceStampHex, verifyScanCleanupProvenanceStampHex } from '@evb/scan-cleanup/core/provenanceStamp';
import type { ScanSummary } from '@contracts/engine.generated';
import { resolveExternalPdfOracle } from '@tests/helpers/externalPdfOracle';
import { scanCleanupLosslessFixture } from '@tests/helpers/scanCleanupLosslessFixture';
import type { ILosslessScenarioInput } from './browserScanCleanupLosslessAcceptanceEntry';
import { closeChromiumBrowser, connectOrLaunchChromium } from './browserIntegrationChromium';

const MiB = 1024 * 1024;
const SERVED = {
    '/entry.js': 'entry.js',
    '/engine.worker.ts': 'engine-worker.js',
} as const;

let browser: Browser;
let server: Server;
let temporaryDirectory: string;
let origin: string;
let navigationFixtureBytes: Buffer;
let paddedFixtureBytes: Buffer;
let multipageFixtureBytes: Buffer;

const sha256 = (bytes: Uint8Array) => createHash('sha256').update(bytes).digest('hex');

function smallFixtureBytes() {
    return Buffer.concat(scanCleanupLosslessFixture().segments.map(({ bytes }) => bytes));
}

async function createMultiPageLosslessFixture(pageCount: number) {
    const pdf = await PDFDocument.create();
    for (let pageIndex = 0; pageIndex < pageCount; pageIndex += 1) {
        pdf.addPage([240, 160]).drawText(`Lossless page ${String(pageIndex + 1)}`, { x: 20, y: 80, size: 12 });
    }
    return Buffer.from(await pdf.save({ useObjectStreams: false }));
}

function createPaddedLosslessFixture(paddingBytes: number) {
    // Build a valid PDF with a multi-MiB incompressible RGB image stream referenced by the page
    // so the lossless output exceeds the synthetic CDP origin quota.
    const width = 1024;
    const height = Math.max(1, Math.floor(paddingBytes / (width * 3)));
    const exactBytes = width * height * 3;
    const offsets: number[] = [];
    const chunks: Buffer[] = [];
    let size = 0;
    const put = (text: string) => {
        const buf = Buffer.from(text, 'latin1');
        chunks.push(buf);
        size += buf.byteLength;
    };
    const obj = (id: number, body: string) => {
        offsets[id] = size;
        put(`${String(id)} 0 obj\n${body}\nendobj\n`);
    };
    // Deterministic pseudo-random payload that survives lossless copy as-is.
    const payload = Buffer.allocUnsafe(exactBytes);
    let state = 0x12345678;
    for (let i = 0; i < payload.byteLength; i += 4) {
        state = (Math.imul(state, 1664525) + 1013904223) >>> 0;
        payload.writeUInt32LE(state, i);
    }
    const contentStream = 'q 240 0 0 160 0 0 cm /Im1 Do Q';
    put('%PDF-1.7\n');
    obj(1, '<< /Type /Catalog /Pages 2 0 R >>');
    obj(2, '<< /Type /Pages /Kids [3 0 R] /Count 1 >>');
    obj(3, '<< /Type /Page /Parent 2 0 R /MediaBox [0 0 240 160] /Resources << /XObject << /Im1 5 0 R >> >> /Contents 4 0 R >>');
    offsets[4] = size;
    put(`4 0 obj\n<< /Length ${String(contentStream.length)} >>\nstream\n${contentStream}\nendstream\nendobj\n`);
    offsets[5] = size;
    put(
        `5 0 obj\n<< /Type /XObject /Subtype /Image /Width ${String(width)} /Height ${String(height)} /ColorSpace /DeviceRGB /BitsPerComponent 8 /Length ${String(payload.byteLength)} >>\nstream\n`,
    );
    chunks.push(payload);
    size += payload.byteLength;
    put('\nendstream\nendobj\n');
    const xref = size;
    put(
        `xref\n0 6\n0000000000 65535 f \n${offsets
            .slice(1)
            .map((offset) => `${String(offset).padStart(10, '0')} 00000 n \n`)
            .join('')}trailer\n<< /Size 6 /Root 1 0 R >>\nstartxref\n${String(xref)}\n%%EOF\n`,
    );
    return Buffer.concat(chunks);
}

beforeAll(async () => {
    await mkdir('.devkit', { recursive: true });
    temporaryDirectory = await mkdtemp('.devkit/browser-scan-cleanup-lossless-');
    const files = new Map<string, { path: string; contentType: string }>();
    await Promise.all(
        Object.entries({
            '/entry.js': 'tests/integration/browser/browserScanCleanupLosslessAcceptanceEntry.ts',
            '/engine.worker.ts': 'app/platform/browser-api/engine.worker.ts',
        }).map(async ([url, entry]) => {
            const outfile = join(temporaryDirectory, SERVED[url as keyof typeof SERVED]);
            await build({
                bundle: true,
                entryPoints: [resolve(entry)],
                format: 'esm',
                outfile,
                platform: 'browser',
                tsconfig: resolve('tsconfig.json'),
            });
            files.set(url, { path: outfile, contentType: 'text/javascript' });
        }),
    );
    files.set(browserWasmPath('evb-engine.wasm'), {
        path: resolve('public/wasm/evb-engine.wasm'),
        contentType: 'application/wasm',
    });

    navigationFixtureBytes = Buffer.from(
        (await readFile(resolve('tests/fixtures/release/scan-cleanup-navigation.pdf.hex'), 'utf8')).replace(/\s/gu, ''),
        'hex',
    );
    paddedFixtureBytes = createPaddedLosslessFixture(6 * MiB);
    multipageFixtureBytes = await createMultiPageLosslessFixture(4);

    const fixtures = new Map<string, Buffer>([
        ['/fixtures/navigation.pdf', navigationFixtureBytes],
        ['/fixtures/padded.pdf', paddedFixtureBytes],
        ['/fixtures/multipage.pdf', multipageFixtureBytes],
    ]);

    server = createServer((request, response) => {
        const pathname = new URL(request.url ?? '/', 'http://localhost').pathname;
        if (pathname === '/') {
            response.writeHead(200, { 'content-type': 'text/html' });
            response.end('<!doctype html><title>Scan Cleanup Lossless acceptance</title><script type="module" src="/entry.js"></script>');
            return;
        }
        const fixture = fixtures.get(pathname);
        if (fixture) {
            response.writeHead(200, { 'content-type': 'application/pdf', 'cache-control': 'no-store' });
            response.end(fixture);
            return;
        }
        const file = files.get(pathname);
        if (!file) {
            response.writeHead(404).end();
            return;
        }
        void readFile(file.path).then(
            (bytes) => response.writeHead(200, { 'content-type': file.contentType, 'cache-control': 'no-store' }).end(bytes),
            (error: Error) => response.writeHead(500).end(error.message),
        );
    });
    await new Promise<void>((onListen, onError) => {
        server.once('error', onError);
        server.listen(0, '127.0.0.1', onListen);
    });
    const address = server.address();
    if (!address || typeof address === 'string') {
        throw new Error('The Lossless Scan Cleanup harness did not bind a port');
    }
    origin = `http://127.0.0.1:${String(address.port)}`;
    browser = await connectOrLaunchChromium();
});

afterAll(async () => {
    if (browser) {
        await closeChromiumBrowser(browser);
    }
    if (server) {
        await new Promise<void>((close) => server.close(() => close()));
    }
    if (temporaryDirectory) {
        await rm(temporaryDirectory, { recursive: true, force: true });
    }
});

interface IScenarioResult {
    size?: number;
    base64?: string;
    summary?: ScanSummary | null;
    resolvedPlanSha256?: string | null;
    progress: Array<[number, number]>;
    wholeMainThreadReads: number[];
    outputFile: { size: number; unlocked: true | string } | null;
    error?: { name: string; message: string };
}

interface ILosslessHarness {
    reset(): Promise<void>;
    estimate(): Promise<{ usage?: number; quota?: number }>;
    convert(input: ILosslessScenarioInput): Promise<IScenarioResult>;
}

async function openHarnessPage(context: BrowserContext) {
    const page = context.pages()[0] ?? (await context.newPage());
    const problems: string[] = [];
    page.on('pageerror', (error) => problems.push(error.message));
    await page.goto(origin);
    await page.waitForFunction(() => Boolean(Reflect.get(globalThis, '__runScanCleanupLossless')));
    await page.evaluate(() => (Reflect.get(globalThis, '__runScanCleanupLossless') as ILosslessHarness).reset());
    return { page, problems };
}

async function runConvert(page: Page, input: ILosslessScenarioInput) {
    return page.evaluate((payload) => (Reflect.get(globalThis, '__runScanCleanupLossless') as ILosslessHarness).convert(payload), input);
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
    return file;
}

function readProvenanceHex(pdf: PDFDocument) {
    const info = pdf.context.lookup(pdf.context.trailerInfo.Info, PDFDict);
    const raw = info.get(PDFName.of('EVBScanCleanup'));
    if (!(raw instanceof PDFHexString || raw instanceof PDFString)) {
        throw new Error('Expected a Scan Cleanup provenance stamp in the PDF Info dictionary');
    }
    return raw.decodeText();
}

describe('Lossless Scan Cleanup through evb-engine in Chromium', () => {
    it.each([
        { store: 'opfs', outputName: 'small.pdf' },
        { store: 'memory', outputName: null },
    ])('rewrites and stamps a Lossless PDF ($store)', async ({ store, outputName }) => {
        const context = await browser.newContext();
        try {
            const { page, problems } = await openHarnessPage(context);
            const result = await runConvert(page, { fixture: 'small', outputName });

            expect(problems).toEqual([]);
            expect(result.error).toBeUndefined();
            expect(result.wholeMainThreadReads).toEqual([]);
            expect(result.summary).toMatchObject({ inputPages: 1, outputPages: 1 });
            expect(result.progress.at(-1)).toEqual([1, 1]);
            const bytes = Buffer.from(result.base64!, 'base64');
            expect(result.size).toBe(bytes.byteLength);
            if (outputName !== null) {
                expect(result.outputFile).toEqual({ size: bytes.byteLength, unlocked: true });
            } else {
                expect(result.outputFile).toBeNull();
            }

            const file = await checkWithIndependentReaders(bytes, `lossless-${store}.pdf`, 1);
            const extractedText = execFileSync(resolveExternalPdfOracle('pdftotext'), [file, '-'], { encoding: 'utf8' });
            expect(extractedText).toContain('Range-backed text');

            const pdf = await PDFDocument.load(bytes);
            expect(pdf.getPages().map((pdfPage) => pdfPage.getSize())).toEqual([{ width: 240, height: 160 }]);
            const hex = readProvenanceHex(pdf);
            const sourceSha256 = sha256(smallFixtureBytes());
            expect(verifyScanCleanupProvenanceStampHex(hex, { expectedSourceSha256: sourceSha256 }).status).toBe('valid');
            const stamp = decodeScanCleanupProvenanceStampHex(hex);
            expect(stamp.resolvedPlanSha256).toBe(result.resolvedPlanSha256);
            expect(stamp).toMatchObject({
                sourceSha256,
                effectiveOptions: {
                    perSourcePage: [{ sourcePage: 1, options: { qualityPath: 'lossless', preserveOriginalQuality: true } }],
                },
                buildIds: {
                    coreSchemaId: 'urn:evb:scan-cleanup:stamp:v1',
                    coreBuildId: 'evb-scan-job-v1',
                    assemblerBackend: 'native-pdf-page-ops',
                    transportMode: 'source-preserved',
                    nativeBinarySha256s: {},
                },
            });
        } finally {
            await context.close();
        }
    });

    it('preserves bookmarks and page labels in lossless output and raster page exclusion', async () => {
        const context = await browser.newContext();
        try {
            const { page, problems } = await openHarnessPage(context);

            const lossless = await runConvert(page, {
                fixture: 'navigation',
                outputName: 'navigation-lossless.pdf',
                settings: { preserveOriginalQuality: true, layoutMode: 'force-single' },
            });
            expect(lossless.error).toBeUndefined();
            expect(lossless.summary).toMatchObject({ inputPages: 3, outputPages: 3 });
            const losslessBytes = Buffer.from(lossless.base64!, 'base64');
            await checkWithIndependentReaders(losslessBytes, 'navigation-lossless.pdf', 3);
            const losslessPdf = await PDFDocument.load(losslessBytes);
            expect(losslessPdf.catalog.lookup(PDFName.of('Outlines'))).toBeDefined();
            expect(losslessPdf.catalog.lookup(PDFName.of('PageLabels'))).toBeDefined();
            expect(
                verifyScanCleanupProvenanceStampHex(readProvenanceHex(losslessPdf), {
                    expectedSourceSha256: sha256(navigationFixtureBytes),
                }).status,
            ).toBe('valid');

            const rasterExcluded = await runConvert(page, {
                fixture: 'navigation',
                outputName: 'navigation-excluded.pdf',
                settings: {
                    preserveOriginalQuality: false,
                    layoutMode: 'force-single',
                    outputMode: 'auto',
                    pageOverrides: {
                        '2': {
                            rotationDegrees: 0,
                            layoutOverride: 'auto',
                            excluded: true,
                            manualSplit: null,
                        },
                    },
                },
            });
            expect(rasterExcluded.error).toBeUndefined();
            expect(rasterExcluded.summary).toMatchObject({ inputPages: 3, outputPages: 2, excludedPages: 1 });
            const rasterBytes = Buffer.from(rasterExcluded.base64!, 'base64');
            await checkWithIndependentReaders(rasterBytes, 'navigation-excluded.pdf', 2);
            const rasterPdf = await PDFDocument.load(rasterBytes);
            expect(rasterPdf.catalog.lookup(PDFName.of('Outlines'))).toBeDefined();
            expect(rasterPdf.catalog.lookup(PDFName.of('PageLabels'))).toBeDefined();
            expect(
                verifyScanCleanupProvenanceStampHex(readProvenanceHex(rasterPdf), {
                    expectedSourceSha256: sha256(navigationFixtureBytes),
                }).status,
            ).toBe('valid');
            expect(problems).toEqual([]);
        } finally {
            await context.close();
        }
    });

    it('reports OPFS QuotaExceededError cleanly, leaving the output file empty and unlocked, and succeeds once space returns', async () => {
        const profile = await mkdtemp(join(temporaryDirectory, 'profile-'));
        const context = await chromium.launchPersistentContext(profile, { headless: true });
        try {
            const { page, problems } = await openHarnessPage(context);
            const estimate = await page.evaluate(() =>
                (Reflect.get(globalThis, '__runScanCleanupLossless') as ILosslessHarness).estimate(),
            );
            const cdp = await context.newCDPSession(page);
            try {
                // Allow the engine worker to open the file but fail before writing the 6 MiB lossless PDF.
                await cdp.send('Storage.overrideQuotaForOrigin', { origin, quotaSize: (estimate.usage ?? 0) + 1 * MiB });
                const failed = await runConvert(page, { fixture: 'padded', outputName: 'quota.pdf' });
                expect(failed.error).toMatchObject({ name: 'QuotaExceededError' });
                expect(failed.outputFile).toEqual({ size: 0, unlocked: true });
            } finally {
                await cdp.send('Storage.overrideQuotaForOrigin', { origin }).catch(() => undefined);
                await cdp.detach();
            }

            const recovered = await runConvert(page, { fixture: 'padded', outputName: 'quota.pdf' });
            expect(recovered.error).toBeUndefined();
            expect(recovered.outputFile).toEqual({ size: recovered.size, unlocked: true });
            await checkWithIndependentReaders(Buffer.from(recovered.base64!, 'base64'), 'quota-recovered.pdf', 1);
            expect(problems).toEqual([]);
        } finally {
            await context.close();
            await rm(profile, { recursive: true, force: true });
        }
    });

    it('terminates a canceled conversion worker and leaves the OPFS output file unlocked', async () => {
        const context = await browser.newContext();
        try {
            const { page, problems } = await openHarnessPage(context);
            const canceled = await runConvert(page, {
                fixture: 'multipage',
                outputName: 'canceled.pdf',
                abortAfterProgress: 1,
            });
            expect(canceled.error).toMatchObject({ name: 'AbortError' });
            expect(canceled.progress.length).toBeGreaterThanOrEqual(1);
            expect(canceled.outputFile?.unlocked).toBe(true);
            expect(problems).toEqual([]);
        } finally {
            await context.close();
        }
    });
});
