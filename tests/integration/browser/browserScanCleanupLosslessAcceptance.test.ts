import { browserWasmPath } from '@app/platform/browser/browserWasmAssets';
import { execFileSync, spawnSync } from 'node:child_process';
import { createHash } from 'node:crypto';
import { mkdir, mkdtemp, readFile, rm, writeFile } from 'node:fs/promises';
import { createServer, type Server } from 'node:http';
import { join, resolve } from 'node:path';
import { build } from 'esbuild';
import { PDFArray, PDFDict, PDFDocument, PDFHexString, PDFName, PDFNumber, PDFRef, PDFString } from 'pdf-lib';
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

interface IInspectedOutlineNode {
    title: string;
    pageNumber: number | null;
    children: IInspectedOutlineNode[];
}

function decodePdfTextValue(value: unknown): string | null {
    if (value instanceof PDFString || value instanceof PDFHexString) {
        return value.decodeText();
    }
    return null;
}

function formatRomanNumeral(value: number, lowercase: boolean): string {
    const numerals = [
        [1000, 'M'],
        [900, 'CM'],
        [500, 'D'],
        [400, 'CD'],
        [100, 'C'],
        [90, 'XC'],
        [50, 'L'],
        [40, 'XL'],
        [10, 'X'],
        [9, 'IX'],
        [5, 'V'],
        [4, 'IV'],
        [1, 'I'],
    ] as const;
    let remaining = value;
    let out = '';
    for (const [amount, symbol] of numerals) {
        while (remaining >= amount) {
            out += symbol;
            remaining -= amount;
        }
    }
    return lowercase ? out.toLowerCase() : out;
}

function formatAlphaNumeral(value: number, lowercase: boolean): string {
    const zeroBased = value - 1;
    const letter = String.fromCharCode((lowercase ? 97 : 65) + (zeroBased % 26));
    return letter.repeat(Math.floor(zeroBased / 26) + 1);
}

function collectNumberTreePairs(pdf: PDFDocument, node: PDFDict, out: Array<{ startIndex: number; dict: PDFDict }>) {
    const nums = node.lookup(PDFName.of('Nums'));
    if (nums instanceof PDFArray) {
        for (let i = 0; i + 1 < nums.size(); i += 2) {
            const key = pdf.context.lookup(nums.get(i));
            const val = pdf.context.lookup(nums.get(i + 1));
            if (key instanceof PDFNumber && val instanceof PDFDict) {
                out.push({ startIndex: key.asNumber(), dict: val });
            }
        }
    }
    const kids = node.lookup(PDFName.of('Kids'));
    if (kids instanceof PDFArray) {
        for (let i = 0; i < kids.size(); i += 1) {
            const kid = pdf.context.lookup(kids.get(i));
            if (kid instanceof PDFDict) {
                collectNumberTreePairs(pdf, kid, out);
            }
        }
    }
}

function readPageLabels(pdf: PDFDocument): string[] {
    const pageCount = pdf.getPageCount();
    const pageLabelsRoot = pdf.catalog.lookup(PDFName.of('PageLabels'));
    if (!(pageLabelsRoot instanceof PDFDict)) {
        return Array.from({ length: pageCount }, (_, index) => String(index + 1));
    }
    const ranges: Array<{ startIndex: number; dict: PDFDict }> = [];
    collectNumberTreePairs(pdf, pageLabelsRoot, ranges);
    ranges.sort((a, b) => a.startIndex - b.startIndex);

    const labels: string[] = [];
    for (let pageIndex = 0; pageIndex < pageCount; pageIndex += 1) {
        let active: { startIndex: number; dict: PDFDict } | null = null;
        for (const range of ranges) {
            if (range.startIndex <= pageIndex) {
                active = range;
            } else {
                break;
            }
        }
        if (!active) {
            labels.push(String(pageIndex + 1));
            continue;
        }
        const prefix = decodePdfTextValue(active.dict.lookup(PDFName.of('P'))) ?? '';
        const styleObj = active.dict.lookup(PDFName.of('S'));
        const style = styleObj instanceof PDFName ? styleObj.decodeText() : null;
        const startObj = active.dict.lookup(PDFName.of('St'));
        const startNumber = startObj instanceof PDFNumber ? startObj.asNumber() : 1;
        const numberValue = startNumber + (pageIndex - active.startIndex);
        let formatted = '';
        if (style === 'D') {
            formatted = String(numberValue);
        } else if (style === 'R') {
            formatted = formatRomanNumeral(numberValue, false);
        } else if (style === 'r') {
            formatted = formatRomanNumeral(numberValue, true);
        } else if (style === 'A') {
            formatted = formatAlphaNumeral(numberValue, false);
        } else if (style === 'a') {
            formatted = formatAlphaNumeral(numberValue, true);
        }
        labels.push(`${prefix}${formatted}`);
    }
    return labels;
}

function collectNameTreeDests(pdf: PDFDocument, node: PDFDict, map: Map<string, unknown>) {
    const names = node.lookup(PDFName.of('Names'));
    if (names instanceof PDFArray) {
        for (let i = 0; i + 1 < names.size(); i += 2) {
            const key = decodePdfTextValue(pdf.context.lookup(names.get(i)));
            if (key !== null) {
                map.set(key, names.get(i + 1));
            }
        }
    }
    const kids = node.lookup(PDFName.of('Kids'));
    if (kids instanceof PDFArray) {
        for (let i = 0; i < kids.size(); i += 1) {
            const kid = pdf.context.lookup(kids.get(i));
            if (kid instanceof PDFDict) {
                collectNameTreeDests(pdf, kid, map);
            }
        }
    }
}

function readNamedDestinations(pdf: PDFDocument): Map<string, unknown> {
    const map = new Map<string, unknown>();
    const destsDict = pdf.catalog.lookup(PDFName.of('Dests'));
    if (destsDict instanceof PDFDict) {
        for (const [key, value] of destsDict.entries()) {
            map.set(key.decodeText(), value);
        }
    }
    const namesDict = pdf.catalog.lookup(PDFName.of('Names'));
    if (namesDict instanceof PDFDict) {
        const destsTree = namesDict.lookup(PDFName.of('Dests'));
        if (destsTree instanceof PDFDict) {
            collectNameTreeDests(pdf, destsTree, map);
        }
    }
    return map;
}

function resolveDestinationPageNumber(
    pdf: PDFDocument,
    rawDest: unknown,
    pageNumberByRef: Map<string, number>,
    namedDests: Map<string, unknown>,
    depth = 0,
): number | null {
    if (rawDest === undefined || rawDest === null || depth > 8) {
        return null;
    }
    const resolved = rawDest instanceof PDFRef ? pdf.context.lookup(rawDest) : rawDest;
    if (resolved instanceof PDFArray && resolved.size() > 0) {
        const pageRef = resolved.get(0);
        if (pageRef instanceof PDFRef) {
            return pageNumberByRef.get(pageRef.toString()) ?? null;
        }
        return null;
    }
    if (resolved instanceof PDFDict) {
        return resolveDestinationPageNumber(pdf, resolved.get(PDFName.of('D')), pageNumberByRef, namedDests, depth + 1);
    }
    const nameKey = resolved instanceof PDFName ? resolved.decodeText() : decodePdfTextValue(resolved);
    if (nameKey !== null && namedDests.has(nameKey)) {
        return resolveDestinationPageNumber(pdf, namedDests.get(nameKey), pageNumberByRef, namedDests, depth + 1);
    }
    return null;
}

function readOutlineTree(pdf: PDFDocument): IInspectedOutlineNode[] {
    const outlines = pdf.catalog.lookup(PDFName.of('Outlines'));
    if (!(outlines instanceof PDFDict)) {
        return [];
    }
    const pageNumberByRef = new Map<string, number>();
    pdf.getPages().forEach((page, index) => {
        pageNumberByRef.set(page.ref.toString(), index + 1);
    });
    const namedDests = readNamedDestinations(pdf);
    const visited = new Set<string>();

    const walkSiblings = (firstRef: unknown): IInspectedOutlineNode[] => {
        const nodes: IInspectedOutlineNode[] = [];
        let cursor = firstRef;
        while (cursor !== undefined && cursor !== null) {
            const refKey = cursor instanceof PDFRef ? cursor.toString() : null;
            if (refKey && visited.has(refKey)) {
                break;
            }
            if (refKey) {
                visited.add(refKey);
            }
            const item = cursor instanceof PDFRef ? pdf.context.lookup(cursor) : cursor;
            if (!(item instanceof PDFDict)) {
                break;
            }
            const title = decodePdfTextValue(item.lookup(PDFName.of('Title'))) ?? '';
            let rawDest: unknown = item.get(PDFName.of('Dest'));
            if (rawDest === undefined) {
                const action = item.lookup(PDFName.of('A'));
                if (action instanceof PDFDict) {
                    const subtype = action.lookup(PDFName.of('S'));
                    if (subtype instanceof PDFName && subtype.decodeText() === 'GoTo') {
                        rawDest = action.get(PDFName.of('D'));
                    }
                }
            }
            nodes.push({
                title,
                pageNumber: resolveDestinationPageNumber(pdf, rawDest, pageNumberByRef, namedDests),
                children: walkSiblings(item.get(PDFName.of('First'))),
            });
            cursor = item.get(PDFName.of('Next'));
        }
        return nodes;
    };

    return walkSiblings(outlines.get(PDFName.of('First')));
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
            expect(readPageLabels(losslessPdf)).toEqual(['i', 'ii', '1']);
            expect(readOutlineTree(losslessPdf)).toEqual([
                { title: 'first', pageNumber: 1, children: [] },
                { title: 'removed', pageNumber: 2, children: [] },
                {
                    title: 'Third named destination',
                    pageNumber: 3,
                    children: [{ title: 'Body chapter', pageNumber: 3, children: [] }],
                },
            ]);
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
            expect(readPageLabels(rasterPdf)).toEqual(['i', '1']);
            expect(readOutlineTree(rasterPdf)).toEqual([
                { title: 'first', pageNumber: 1, children: [] },
                { title: 'removed', pageNumber: null, children: [] },
                {
                    title: 'Third named destination',
                    pageNumber: 2,
                    children: [{ title: 'Body chapter', pageNumber: 2, children: [] }],
                },
            ]);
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
