import { execFile } from 'node:child_process';
import { existsSync, statSync, utimesSync, writeFileSync } from 'node:fs';
import { mkdtemp, readdir, readFile, rm, stat, writeFile } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join, resolve } from 'node:path';
import { promisify } from 'node:util';
import {
    PDFDocument,
    PDFName,
    StandardFonts,
} from 'pdf-lib';
import { afterAll, beforeAll, describe, expect, it, vi } from 'vitest';
import type { IPdfOptimizeProgress } from '@contracts/electronApiDocuments';
import { createRequestId } from '@contracts/shared';
import { shutdownPdfPageOpsWorkers } from '@electron/native-tools/pdfPageOpsWorkerClient';
import { runDesktopQpdfWasm, shutdownQpdfWasmWorkers } from '@electron/native-tools/qpdfWasmWorkerClient';
import { readPpmDimensions } from '@evb/scan-cleanup/core/rasterLayerDimensions';
import { createCliRustRenderers } from '@scripts/scanCleanupCliAdapters';
import { resolveExternalPdfOracle } from '@tests/helpers/externalPdfOracle';
import { installPageOpsQpdfTestLane } from '@tests/helpers/pageOpsQpdfTestLane';
import { installPdfImageCombineTestLane } from '@tests/helpers/pdfImageCombineTestLane';
import { installPdfTextTestLane } from '@tests/helpers/pdfTextTestLane';

const execFileAsync = promisify(execFile);
let uninstallPageOpsQpdfLane: (() => void) | null = null;
let uninstallPdfImageCombineLane: (() => void) | null = null;
let uninstallPdfTextLane: (() => void) | null = null;

beforeAll(() => {
    uninstallPageOpsQpdfLane = installPageOpsQpdfTestLane();
    uninstallPdfImageCombineLane = installPdfImageCombineTestLane();
    uninstallPdfTextLane = installPdfTextTestLane();
});

afterAll(async () => {
    await Promise.all([shutdownPdfPageOpsWorkers(), shutdownQpdfWasmWorkers()]);
    uninstallPdfTextLane?.();
    uninstallPdfTextLane = null;
    uninstallPdfImageCombineLane?.();
    uninstallPdfImageCombineLane = null;
    uninstallPageOpsQpdfLane?.();
    uninstallPageOpsQpdfLane = null;
});

vi.mock('@electron/native-tools/qpdfWasmWorkerClient', { spy: true });

const state = vi.hoisted(() => ({ tempRoot: '' }));

vi.mock('electron', () => ({
    app: {
        isPackaged: false,
        isReady: () => true,
        getPath: () => state.tempRoot,
    },
    BrowserWindow: class MockBrowserWindow {},
}));

vi.mock('@electron/utils/appTempDir', () => ({
    getAppTempDir: () => state.tempRoot,
}));

vi.mock('@electron/pdf/pdfRasterHost', async (importOriginal) => {
    const actual = await importOriginal<typeof import('@electron/pdf/pdfRasterHost')>();
    return {
        ...actual,
        openPdfRasterJob: async (options: { sourcePath: string; scratchRoot?: string }) => {
            const renderers = createCliRustRenderers(resolve('.'));
            const stageDir = await mkdtemp(join(options.scratchRoot ?? state.tempRoot, 'opt-raster-mock-'));
            const dummyPaths = { pdftoppmBinary: 'pdf-raster-host', qpdfBinary: 'qpdf' };
            let counter = 0;
            return {
                renderPage: async (req: {
                    page: number;
                    dpi: number;
                    userUnit?: number;
                    channels: 1 | 3;
                    annotations: 'disable' | 'enable';
                }) => {
                    counter += 1;
                    const ppmPath = join(stageDir, `page-${String(req.page)}-${String(counter)}.ppm`);
                    await renderers.renderPagePpm(
                        dummyPaths,
                        () => {},
                        req.page,
                        options.sourcePath,
                        ppmPath,
                        req.dpi * (req.userUnit ?? 1),
                        undefined,
                        undefined,
                        undefined,
                        undefined,
                        undefined,
                        req.annotations === 'disable' ? 'exclude' : 'include',
                    );
                    if (req.channels === 1) {
                        const raw = await readFile(ppmPath);
                        let newlines = 0;
                        let headerEnd = 0;
                        while (headerEnd < raw.length && newlines < 3) {
                            if (raw[headerEnd] === 0x0a) {
                                newlines += 1;
                            }
                            headerEnd += 1;
                        }
                        const dims = raw.subarray(0, headerEnd).toString('ascii').split(/\s+/u);
                        const width = Number(dims[1]);
                        const height = Number(dims[2]);
                        const grayHeader = Buffer.from(`P5\n${String(width)} ${String(height)}\n255\n`, 'ascii');
                        const gray = Buffer.allocUnsafe(grayHeader.length + width * height);
                        grayHeader.copy(gray, 0);
                        for (let i = 0, src = headerEnd, dst = grayHeader.length; i < width * height; i += 1, src += 3, dst += 1) {
                            gray[dst] = Math.round(0.299 * raw[src]! + 0.587 * raw[src + 1]! + 0.114 * raw[src + 2]!);
                        }
                        const pgmPath = join(stageDir, `page-${String(req.page)}-${String(counter)}.pgm`);
                        await writeFile(pgmPath, gray);
                        await rm(ppmPath, { force: true });
                        return { outputPath: pgmPath, bytes: gray.byteLength, width, height, channels: 1 as const };
                    }
                    const [ppmStat, dims] = await Promise.all([stat(ppmPath), readPpmDimensions(ppmPath)]);
                    return { outputPath: ppmPath, bytes: ppmStat.size, width: dims.width, height: dims.height, channels: 3 as const };
                },
                close: async (closeOptions?: { keepStagedOutputs?: boolean }) => {
                    await renderers.dispose();
                    if (!closeOptions?.keepStagedOutputs) {
                        await rm(stageDir, { recursive: true, force: true }).catch(() => undefined);
                    }
                },
                cleanupStagedOutputs: async () => {
                    await rm(stageDir, { recursive: true, force: true }).catch(() => undefined);
                },
            };
        },
    };
});

const SCAN_FIXTURE = resolve('tests/fixtures/optimize-searchable-ccitt.pdf');
const TYPESET_PHOTO_FIXTURE = resolve('tests/fixtures/optimize-typeset-photo.pdf');

async function extractText(pdfPath: string) {
    const pdftotext = resolveExternalPdfOracle('pdftotext');
    const { stdout } = await execFileAsync(pdftotext, [pdfPath, '-']);
    return stdout;
}

/**
 * Page layout:
 * 1: born-digital text (ineligible)
 * 2: searchable scan page 1 (eligible)
 * 3: born-digital text (ineligible)
 * 4: searchable scan page 2 (eligible)
 * 5: typeset page with large photo (ineligible for page replacement, eligible for image recompression)
 */
async function createMixedScanPhotoPdf() {
    const scanDoc = await PDFDocument.load(await readFile(SCAN_FIXTURE));
    const photoDoc = await PDFDocument.load(await readFile(TYPESET_PHOTO_FIXTURE));
    const mixed = await PDFDocument.create();
    const font = await mixed.embedFont(StandardFonts.Helvetica);
    const addTextPage = (label: string) => {
        const page = mixed.addPage([612, 792]);
        page.drawText(label, {
            x: 72,
            y: 700,
            size: 12,
            font,
        });
    };
    addTextPage('MIXED-DIGITAL-PAGE-ONE');
    const [scan1, scan2] = await mixed.copyPages(scanDoc, [0, 1]);
    mixed.addPage(scan1!);
    addTextPage('MIXED-DIGITAL-PAGE-THREE');
    mixed.addPage(scan2!);
    const [photoPage] = await mixed.copyPages(photoDoc, [0]);
    mixed.addPage(photoPage!);
    return mixed.save();
}

let mixedScanPhotoPdf: Uint8Array;

beforeAll(async () => {
    mixedScanPhotoPdf = await createMixedScanPhotoPdf();
});

describe('desktop PDF optimization with source-only page preflight', () => {
    beforeAll(async () => {
        state.tempRoot = await mkdtemp(join(tmpdir(), 'evb-pdf-optimize-test-'));
        process.env.EVB_PDF_IMAGE_COMBINE_ENABLE = '1';
    });

    afterAll(async () => {
        shutdownPdfPageOpsWorkers();
        await shutdownQpdfWasmWorkers();
        if (state.tempRoot) {
            await rm(state.tempRoot, {
                recursive: true,
                force: true,
            });
        }
    });

    it('advances progress cleanly and leaves text-only PDFs untouched without saving a larger copy', async () => {
        const { optimizePdfToFile } = await import('@electron/features/documents/main/pdfOptimization');
        const inputPath = join(state.tempRoot, 'text-only-12.pdf');
        const outputPath = join(state.tempRoot, 'text-only-12-out.pdf');
        const pdf = await PDFDocument.create();
        const font = await pdf.embedFont(StandardFonts.Helvetica);
        for (let pageNumber = 1; pageNumber <= 12; pageNumber += 1) {
            const page = pdf.addPage([612, 792]);
            page.drawText(`Born-digital text page ${pageNumber}`, {
                x: 72,
                y: 700,
                size: 12,
                font,
            });
        }
        await writeFile(inputPath, await pdf.save());
        const originalBytes = await readFile(inputPath);

        const events: IPdfOptimizeProgress[] = [];
        const result = await optimizePdfToFile(
            inputPath,
            outputPath,
            { preset: 'balancedScanned' },
            {
                requestId: createRequestId('opt-text'),
                onProgress: (progress) => events.push(progress),
            },
        );

        expect(result.outcome).toBe('not-smaller');
        expect(result.optimizedPages).toBe(0);
        expect(result.pageCount).toBe(12);
        expect(existsSync(outputPath)).toBe(false);
        expect(await readFile(inputPath)).toEqual(originalBytes);

        // Progress percents must be monotonically non-decreasing and reach 100%.
        for (let i = 1; i < events.length; i += 1) {
            expect(events[i]!.percent).toBeGreaterThanOrEqual(events[i - 1]!.percent);
        }
        expect(events.some((e) => e.phase === 'rendering' && e.processed === 12 && e.total === 12)).toBe(true);
        expect(events.some((e) => e.phase === 'assembling' && e.processed === 12 && e.total === 12)).toBe(true);
        expect(events.at(-1)?.phase).toBe('complete');
        expect(events.at(-1)?.percent).toBe(100);
    });

    it('optimizes sparse eligible scan pages and embedded photos together in one mixed document', async () => {
        const { optimizePdfToFile } = await import('@electron/features/documents/main/pdfOptimization');
        const inputPath = join(state.tempRoot, 'mixed-sparse.pdf');
        const outputPath = join(state.tempRoot, 'mixed-sparse-out.pdf');
        await writeFile(inputPath, mixedScanPhotoPdf);
        const originalSize = (await stat(inputPath)).size;

        const events: IPdfOptimizeProgress[] = [];
        const result = await optimizePdfToFile(
            inputPath,
            outputPath,
            { preset: 'blackAndWhite' },
            {
                requestId: createRequestId('opt-mixed'),
                onProgress: (progress) => events.push(progress),
            },
        );

        expect(result.outcome).toBe('saved');
        expect(result.pageCount).toBe(5);
        // Both sparse scan pages (2 and 4) replaced + photo page (5) recompressed = 3 optimized pages.
        expect(result.optimizedPages).toBe(3);
        expect(existsSync(outputPath)).toBe(true);
        expect((await stat(outputPath)).size).toBeLessThan(originalSize * 0.5);

        const text = await extractText(outputPath);
        expect(text).toContain('MIXED-DIGITAL-PAGE-ONE');
        expect(text).toContain('Synthetic searchable scan page 1');
        expect(text).toContain('MIXED-DIGITAL-PAGE-THREE');
        expect(text).toContain('Synthetic searchable scan page 2');
        expect(text).toContain('A typeset book with a photograph');

        for (let i = 1; i < events.length; i += 1) {
            expect(events[i]!.percent).toBeGreaterThanOrEqual(events[i - 1]!.percent);
        }
        expect(events.at(-1)?.phase).toBe('complete');
    });

});

describe('desktop PDF optimization through the append-extent pilot', () => {
    beforeAll(async () => {
        state.tempRoot = await mkdtemp(join(tmpdir(), 'evb-pdf-optimize-extents-'));
        process.env.EVB_PDF_IMAGE_COMBINE_ENABLE = '1';
    });

    afterAll(async () => {
        shutdownPdfPageOpsWorkers();
        await shutdownQpdfWasmWorkers();
        await rm(state.tempRoot, { recursive: true, force: true });
    });

    /** Each appended revision draws a fresh random trailer `/ID`; mask its hex digits so equal bytes compare equal. */
    function withoutIds(bytes: Uint8Array) {
        return Buffer.from(bytes)
            .toString('latin1')
            .replace(/\/ID\s*\[\s*<[0-9A-Fa-f]*>\s*<[0-9A-Fa-f]*>\s*\]/gu, (match) => match.replace(/[0-9A-Fa-f](?=[0-9A-Fa-f]*>)/gu, '0'));
    }

    async function leftoverScratch() {
        return (await readdir(state.tempRoot)).filter((name) => name.startsWith('pdfExport-scope-'));
    }

    it.each([false, true])('publishes the same Optimize result as full scratch copies (linearize %s)', async (linearize) => {
        const { optimizePdfToFile } = await import('@electron/features/documents/main/pdfOptimization');
        const inputPath = join(state.tempRoot, `extents-${String(linearize)}.pdf`);
        await writeFile(inputPath, mixedScanPhotoPdf);
        const input = await readFile(inputPath);
        const run = (appendExtents: 'off' | 'simulate-clone-miss') =>
            optimizePdfToFile(
                inputPath,
                join(state.tempRoot, `extents-${String(linearize)}-${appendExtents}.pdf`),
                { preset: 'blackAndWhite', settings: { linearize } },
                { requestId: createRequestId(`opt-extents-${appendExtents}`), appendExtents },
            );
        const control = await run('off');
        vi.mocked(runDesktopQpdfWasm).mockClear();
        const pilot = await run('simulate-clone-miss');

        const finalInput = vi
            .mocked(runDesktopQpdfWasm)
            .mock.calls.find(([, options]) => options?.commandLabel === 'qpdf(pdf-optimize-final)')?.[1]?.appendExtentInput;
        // Base, then one sealed tail for the scan replacement and one for the photo recompression.
        expect(finalInput?.segments).toHaveLength(3);
        const [base, ...tails] = finalInput!.segments;
        expect(base!.path).toBe(inputPath);
        for (const tail of tails) {
            expect(Number(tail.witness.size)).toBeLessThan(input.byteLength / 4);
            expect(existsSync(tail.path)).toBe(false);
        }

        expect(pilot).toEqual({ ...control, path: expect.anything() });
        expect(pilot.outcome).toBe('saved');
        expect(pilot.diagnostics?.linearizeRequested).toBe(linearize);
        const [controlBytes, pilotBytes] = await Promise.all([
            readFile(join(state.tempRoot, `extents-${String(linearize)}-off.pdf`)),
            readFile(join(state.tempRoot, `extents-${String(linearize)}-simulate-clone-miss.pdf`)),
        ]);
        expect(withoutIds(pilotBytes)).toEqual(withoutIds(controlBytes));
        expect(await extractText(join(state.tempRoot, `extents-${String(linearize)}-simulate-clone-miss.pdf`))).toContain(
            'Synthetic searchable scan page 2',
        );
        expect(await readFile(inputPath)).toEqual(input);
        expect(await leftoverScratch()).toEqual([]);
    });

    it.each(['compressingImages', 'optimizing', 'validating'] as const)(
        'leaves the destination and scratch untouched when the input changes or the run is canceled at %s',
        async (phase) => {
            const { optimizePdfToFile } = await import('@electron/features/documents/main/pdfOptimization');
            const inputPath = join(state.tempRoot, `fence-${phase}.pdf`);
            const outputPath = join(state.tempRoot, `fence-${phase}-out.pdf`);
            await writeFile(inputPath, mixedScanPhotoPdf);
            const seconds = 1_700_000_000;
            utimesSync(inputPath, seconds, seconds);
            const input = await readFile(inputPath);
            await writeFile(outputPath, 'existing destination');

            const drift = optimizePdfToFile(
                inputPath,
                outputPath,
                { preset: 'blackAndWhite' },
                {
                    requestId: createRequestId(`opt-drift-${phase}`),
                    appendExtents: 'simulate-clone-miss',
                    onProgress: (progress) => {
                        if (progress.phase === phase && statSync(inputPath).mtimeMs === seconds * 1000) {
                            // Same bytes and the same mtime: only the change time and the held descriptor see it.
                            writeFileSync(inputPath, input);
                            utimesSync(inputPath, seconds + 1, seconds + 1);
                            utimesSync(inputPath, seconds, seconds);
                        }
                    },
                },
            );
            await expect(drift).rejects.toThrow('changed on disk');

            const controller = new AbortController();
            const canceled = optimizePdfToFile(
                inputPath,
                outputPath,
                { preset: 'blackAndWhite' },
                {
                    requestId: createRequestId(`opt-cancel-${phase}`),
                    appendExtents: 'simulate-clone-miss',
                    signal: controller.signal,
                    onProgress: (progress) => {
                        if (progress.phase === phase) {
                            controller.abort(new DOMException('Canceled Optimize', 'AbortError'));
                        }
                    },
                },
            );
            await expect(canceled).rejects.toMatchObject({ name: 'AbortError' });
            expect(await readFile(outputPath, 'utf8')).toBe('existing destination');
            expect(await leftoverScratch()).toEqual([]);

            await expect(
                optimizePdfToFile(
                    inputPath,
                    outputPath,
                    { preset: 'blackAndWhite' },
                    { requestId: createRequestId(`opt-healthy-${phase}`), appendExtents: 'simulate-clone-miss' },
                ),
            ).resolves.toMatchObject({ outcome: 'saved' });
            expect(await readFile(inputPath)).toEqual(input);
        },
    );

    it('refuses PDF/A without opt-in and strips PDF/A conformance while preserving other XMP metadata when removePdfa is true', async () => {
        const { optimizePdfToFile } = await import('@electron/features/documents/main/pdfOptimization');
        const { analyzePdfConformanceFile } = await import('@electron/features/documents/main/pdfConformance');
        const { scanPdfMarkerEvidence } = await import('@pdf-core/pdfConformanceHelpers');

        const pdf = await PDFDocument.load(mixedScanPhotoPdf);
        const xmp = new TextEncoder().encode(
            '<?xpacket begin="" id="W5M0MpCehiHzreSzNTczkc9d"?>' +
                '<x:xmpmeta xmlns:x="adobe:ns:meta/">' +
                '<rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#">' +
                '<rdf:Description rdf:about="" xmlns:dc="http://purl.org/dc/elements/1.1/">' +
                '<dc:title>Archive Scan</dc:title>' +
                '</rdf:Description>' +
                '<rdf:Description rdf:about="" xmlns:pdfaid="http://www.aiim.org/pdfa/ns/id/">' +
                '<pdfaid:part>3</pdfaid:part><pdfaid:conformance>B</pdfaid:conformance>' +
                '</rdf:Description>' +
                '</rdf:RDF></x:xmpmeta><?xpacket end="w"?>',
        );
        const metadataStream = pdf.context.stream(xmp, {
            Type: 'Metadata',
            Subtype: 'XML',
        });
        pdf.catalog.set(PDFName.of('Metadata'), pdf.context.register(metadataStream));

        const inputPath = join(state.tempRoot, 'pdfa-archive.pdf');
        const outputPath = join(state.tempRoot, 'pdfa-archive-optimized.pdf');
        await writeFile(inputPath, await pdf.save());
        const originalBytes = await readFile(inputPath);

        const before = await analyzePdfConformanceFile(inputPath);
        expect(before.pdfaLevel).toBe('PDF/A-3B');

        await expect(
            optimizePdfToFile(inputPath, outputPath, { preset: 'balancedScanned' }, { requestId: createRequestId('opt-pdfa-refused') }),
        ).rejects.toThrow(/PDF\/A-3B PDF/u);
        expect(existsSync(outputPath)).toBe(false);

        const result = await optimizePdfToFile(
            inputPath,
            outputPath,
            { preset: 'balancedScanned', removePdfa: true },
            { requestId: createRequestId('opt-pdfa-allowed') },
        );
        expect(result.outcome).toBe('saved');
        expect(result.path).toBe(outputPath);
        expect(existsSync(outputPath)).toBe(true);
        expect(await readFile(inputPath)).toEqual(originalBytes);

        const after = await analyzePdfConformanceFile(outputPath);
        expect(after.pdfaLevel).toBeNull();

        const outputBytes = await readFile(outputPath);
        expect(scanPdfMarkerEvidence(outputBytes).pdfaLevel).toBeNull();
        expect(new TextDecoder('latin1').decode(outputBytes)).toContain('<dc:title>Archive Scan</dc:title>');
    });
});
