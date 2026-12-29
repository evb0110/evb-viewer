import { spawnSync } from 'node:child_process';
import { browserWasmPath } from '@app/platform/browser/browserWasmAssets';
import { mkdir, mkdtemp, open, readFile, rm, writeFile } from 'node:fs/promises';
import { createServer, type Server } from 'node:http';
import { join, resolve } from 'node:path';
import { build } from 'esbuild';
import { PDFDocument } from 'pdf-lib';
import { chromium, type Page } from 'playwright';
import { afterAll, beforeAll, describe, expect, it } from 'vitest';
import { closeChromiumBrowser, connectOrLaunchChromium } from './browserIntegrationChromium';

/** The large variants are sparse on disk: an inert gap crosses 2 GiB, or a single stream declares that extent. */
async function writeRangePdfFixture(path: string, label: string, width: number, extent: 'dense' | 'sparse' | 'stream') {
    const file = await open(path, 'w');
    try {
        let offset = 0;
        const put = async (text: string) => {
            const bytes = Buffer.from(text, 'ascii');
            const { bytesWritten } = await file.write(bytes, 0, bytes.length, offset);
            if (bytesWritten !== bytes.length) {
                throw new Error('Short fixture write');
            }
            offset += bytesWritten;
        };
        await put('%PDF-1.7\n');
        if (extent === 'sparse') {
            offset += 2 ** 31 + 64 * 1024;
        }
        const objects = [
            '<< /Type /Catalog /Pages 2 0 R >>',
            '<< /Type /Pages /Kids [3 0 R] /Count 1 >>',
            `<< /Type /Page /Parent 2 0 R /MediaBox [0 0 ${width} 200] /Resources << /Font << /F1 4 0 R >> >> /Contents 5 0 R >>`,
            '<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>',
        ];
        const offsets: number[] = [];
        for (const [index, object] of objects.entries()) {
            offsets.push(offset);
            await put(`${index + 1} 0 obj\n${object}\nendobj\n`);
        }
        const visible = `BT /F1 12 Tf 20 120 Td (${label}) Tj ET\n`;
        const content = extent === 'dense' ? visible + 'q Q % dense padding\n'.repeat(120_000) : visible;
        offsets.push(offset);
        const streamLength = extent === 'stream' ? 2_254_857_830 : content.length;
        await put(`5 0 obj\n<< /Length ${streamLength} >>\nstream\n`);
        await put(content);
        offset += streamLength - content.length;
        await put('\nendstream\nendobj\n');
        const xrefAt = offset;
        await put(
            `xref\n0 6\n0000000000 65535 f \n${offsets.map((at) => `${String(at).padStart(10, '0')} 00000 n \n`).join('')}` +
                `trailer\n<< /Size 6 /Root 1 0 R >>\nstartxref\n${xrefAt}\n%%EOF\n`,
        );
    } finally {
        await file.close();
    }
}

let server: Server;
let origin = '';
let temporaryDirectory = '';

// The page loads the entry as a module; the engine and store workers it starts resolve beside it, as in the app.
const SERVED = {
    '/entry.js': 'entry.js',
    '/engine.worker.ts': 'engine-worker.js',
    '/opfsStore.worker.ts': 'opfs-store-worker.js',
} as const;

beforeAll(async () => {
    await mkdir(join(process.cwd(), '.devkit'), { recursive: true });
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
        bundle('app/platform/browser-api/engine.worker.ts', SERVED['/engine.worker.ts']),
        bundle('app/platform/browser/opfsStore.worker.ts', SERVED['/opfsStore.worker.ts']),
    ]);
    const files: Record<string, { path: string; type: string }> = {
        ...Object.fromEntries(
            Object.entries(SERVED).map(([url, name]) => [url, { path: join(temporaryDirectory, name), type: 'text/javascript' }]),
        ),
        [browserWasmPath('evb-engine.wasm')]: { path: resolve(process.cwd(), 'public/wasm/evb-engine.wasm'), type: 'application/wasm' },
        '/pdf.worker.mjs': { path: resolve(process.cwd(), 'node_modules/pdfjs-dist/build/pdf.worker.mjs'), type: 'text/javascript' },
    };
    server = createServer((request, response) => {
        const file = files[request.url?.split('?')[0] ?? ''];
        if (!file) {
            response.writeHead(200, { 'content-type': 'text/html' });
            response.end('<!doctype html><title>Browser page-ops acceptance</title><script type="module" src="/entry.js"></script>');
            return;
        }
        void readFile(file.path).then((body) => {
            response.writeHead(200, { 'content-type': file.type });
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
    it('rereads an equal-length replacement with the same file name through the document engine', async () => {
        const browser = await connectOrLaunchChromium();
        try {
            const page = await browser.newPage();
            await openHarness(page);
            await page.evaluate(() => {
                const input = document.createElement('input');
                input.type = 'file';
                document.body.append(input);
            });
            const pdf = await PDFDocument.create();
            const sheet = pdf.addPage([612, 792]);
            const original = Buffer.from(await pdf.save({ useObjectStreams: false }));
            sheet.setMediaBox(0, 0, 510, 792);
            const replacement = Buffer.from(await pdf.save({ useObjectStreams: false }));
            expect(replacement.length).toBe(original.length);
            for (const [buffer, width] of [
                [original, 612],
                [replacement, 510],
            ] as const) {
                const input = page.locator('input[type=file]');
                await input.setInputFiles({ name: 'same.pdf', mimeType: 'application/pdf', buffer });
                const result = await input.evaluate((element: HTMLInputElement) =>
                    Reflect.get(globalThis, '__evbReadViewerSession')(element.files![0]),
                );
                expect(result.first).toMatchObject({ kind: 'page', view: [0, 0, width, 792] });
                expect(result.second).toEqual(result.first);
            }
        } finally {
            await closeChromiumBrowser(browser);
        }
    });

    it('runs real pageStructure edits through the document engine worker', async () => {
        const browser = await connectOrLaunchChromium();
        try {
            const page = await browser.newPage();
            await openHarness(page);
            const observed = await page.evaluate(async () => Reflect.get(globalThis, '__evbReadPageOpsStructure')());
            expect(observed.pageCount).toBe(2);
            expect(observed.byteLength).toBe(observed.length);
            expect(observed.length).toBeGreaterThan(0);
            expect(observed.resultKeys).toEqual(['data', 'length', 'pageCount', 'status']);
        } finally {
            await closeChromiumBrowser(browser);
        }
    });

    it('undoes, redoes, reopens, and remaps outlines and page labels for a picked file whose first edit is delete, reorder, or insert', async () => {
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
                    undonePageCount: 3,
                    pageCount: 2,
                    labels: ['1', 'II'],
                    outlineDestinationPage: 2,
                    outlineDestinationWasDeleted: false,
                },
                {
                    operation: 'reorder',
                    resurrectionRegression: false,
                    undonePageCount: 3,
                    pageCount: 3,
                    labels: ['II', '1', 'I'],
                    outlineDestinationPage: 1,
                    outlineDestinationWasDeleted: false,
                },
                {
                    // Unlabelled source pages join the destination numbering range.
                    operation: 'insert',
                    resurrectionRegression: false,
                    undonePageCount: 3,
                    pageCount: 4,
                    labels: ['1', '2', 'I', 'II'],
                    outlineDestinationPage: 4,
                    outlineDestinationWasDeleted: false,
                },
                {
                    operation: 'delete',
                    resurrectionRegression: true,
                    undonePageCount: 3,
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
            expect((printAppearances as { page1TextInkInRect: number }).page1TextInkInRect).toBeGreaterThan(200);
            expect((printAppearances as { page1CyanInExplicitAp: number }).page1CyanInExplicitAp).toBeGreaterThan(1_000);
            expect((printAppearances as { composedOmittedCount: number }).composedOmittedCount).toBeGreaterThanOrEqual(1);
        } finally {
            await closeChromiumBrowser(browser);
        }
    });
});

function runExternalPdfOracle(executable: string, args: string[]) {
    const result = spawnSync(executable, args, { encoding: 'utf8', env: { ...process.env, LC_ALL: 'C' } });
    // As in the WASM parity lane, the semantic assertions still run on hosts without the external tools.
    if ((result.error as NodeJS.ErrnoException | undefined)?.code === 'ENOENT') {
        return undefined;
    }
    expect(result.error).toBeUndefined();
    expect(result.status, result.stderr || result.stdout).toBe(0);
    return result.stdout;
}

it('rewrites dense and sparse file-backed inputs through the real browser document engine and OPFS', async () => {
    const dense = join(temporaryDirectory, 'dense-input.pdf');
    const sparse = join(temporaryDirectory, 'sparse-input.pdf');
    const oversized = join(temporaryDirectory, 'oversized-stream-input.pdf');
    await Promise.all([
        writeRangePdfFixture(dense, 'Dense page', 211, 'dense'),
        writeRangePdfFixture(sparse, 'Sparse page', 223, 'sparse'),
        writeRangePdfFixture(oversized, 'Refused page', 227, 'stream'),
    ]);

    const context = await chromium.launchPersistentContext(await mkdtemp(join(temporaryDirectory, 'structure-profile-')), {
        headless: true,
    });
    try {
        const page = await context.newPage();
        await openHarness(page);
        await page.evaluate(() => {
            const input = document.createElement('input');
            input.id = 'structure-inputs';
            input.type = 'file';
            input.multiple = true;
            document.body.append(input);
        });
        await page.locator('#structure-inputs').setInputFiles([dense, sparse, oversized]);
        interface IStructureBrowserEvidence {
            inputSizes: number[];
            boot: { pageCount: number; warnings: string[] };
            validation: { isValid: boolean; tool: string };
            originalSize: number;
            optimized: string;
            signatures: boolean[];
            refusal: { code: string; message: string };
            refusedSize: number;
            denseFromBytes: string;
            denseFromBlob: string;
            assembled: string;
            assembledAfterFailure: string;
            recovered: string;
        }
        const evidence = await page.evaluate(async (): Promise<IStructureBrowserEvidence> => {
            const run = Reflect.get(globalThis, '__evbRunBrowserStructureAcceptance');
            return run();
        });
        expect(evidence.inputSizes[0]).toBeGreaterThan(32 * 64 * 1024);
        expect(evidence.inputSizes[1]).toBeGreaterThan(2 ** 31);
        expect(evidence.inputSizes[2]).toBeGreaterThan(2 ** 31);
        expect(evidence.boot).toEqual({ pageCount: 1, warnings: [] });
        expect(evidence.signatures).toEqual([false, true]);
        expect(evidence.validation).toMatchObject({ isValid: true, tool: 'native' });
        expect(evidence.refusal).toEqual({
            code: 'too-large',
            message: expect.stringMatching(/exceeds the \d+-byte admission ceiling/iu),
        });
        expect(evidence.refusedSize).toBe(0);
        expect(evidence.assembledAfterFailure).toEqual(evidence.assembled);

        expect(Buffer.byteLength(evidence.optimized, 'base64')).toBeLessThan(evidence.originalSize);
        const outputs = [
            ['lossless', evidence.optimized, [301], 'Lossless frontier'],
            ['dense-bytes', evidence.denseFromBytes, [211], 'Dense page'],
            ['dense-blob', evidence.denseFromBlob, [211], 'Dense page'],
            ['assembled', evidence.assembled, [211, 223], 'Dense page\nSparse page'],
            ['recovered', evidence.recovered, [211], 'Dense page'],
        ] as const;
        for (const [name, bytes, widths, expectedText] of outputs) {
            const data = Buffer.from(bytes, 'base64');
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
