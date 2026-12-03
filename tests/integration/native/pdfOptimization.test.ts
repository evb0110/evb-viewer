import {execFile} from 'node:child_process';
import {existsSync} from 'node:fs';
import {mkdtemp, readFile, rm, stat, writeFile} from 'node:fs/promises';
import {tmpdir} from 'node:os';
import {join, resolve} from 'node:path';
import {promisify} from 'node:util';
import {PDFDocument, StandardFonts} from 'pdf-lib';
import {afterAll, beforeAll, describe, expect, it, vi} from 'vitest';
import type {IPdfOptimizeProgress} from '@contracts/electronApiDocuments';
import {createRequestId} from '@contracts/shared';
import {shutdownPdfPageOpsWorkers} from '@electron/native-tools/pdfPageOpsWorkerClient';
import {createCliPdfjsRenderers} from '@scripts/scanCleanupCliAdapters';
import {resolveExternalPdfOracle} from '@tests/helpers/externalPdfOracle';

const execFileAsync = promisify(execFile);

const state = vi.hoisted(() => ({tempRoot: ''}));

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
        openPdfRasterJob: async (options: {sourcePath: string; scratchRoot?: string}) => {
            const renderers = createCliPdfjsRenderers(resolve('.'));
            const stageDir = await mkdtemp(join(options.scratchRoot ?? state.tempRoot, 'opt-raster-mock-'));
            const dummyPaths = {pdftoppmBinary: 'pdf-raster-host', qpdfBinary: 'qpdf'};
            let counter = 0;
            return {
                renderPage: async (req: {page: number; dpi: number; channels: 1 | 3; annotations: 'disable' | 'enable'}) => {
                    counter += 1;
                    const ppmPath = join(stageDir, `page-${String(req.page)}-${String(counter)}.ppm`);
                    await renderers.renderPagePpm(
                        dummyPaths,
                        () => {},
                        req.page,
                        options.sourcePath,
                        ppmPath,
                        req.dpi,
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
                        await rm(ppmPath, {force: true});
                        return {outputPath: pgmPath, bytes: gray.byteLength, width, height, channels: 1 as const};
                    }
                    const ppmStat = await stat(ppmPath);
                    return {outputPath: ppmPath, bytes: ppmStat.size, width: 0, height: 0, channels: 3 as const};
                },
                close: async (closeOptions?: {keepStagedOutputs?: boolean}) => {
                    await renderers.dispose();
                    if (!closeOptions?.keepStagedOutputs) {
                        await rm(stageDir, {recursive: true, force: true}).catch(() => undefined);
                    }
                },
                cleanupStagedOutputs: async () => {
                    await rm(stageDir, {recursive: true, force: true}).catch(() => undefined);
                },
            };
        },
    };
});

const SCAN_FIXTURE = resolve('tests/fixtures/optimize-searchable-ccitt.pdf');
const TYPESET_PHOTO_FIXTURE = resolve('tests/fixtures/optimize-typeset-photo.pdf');

async function extractText(pdfPath: string) {
    const pdftotext = resolveExternalPdfOracle('pdftotext');
    const {stdout} = await execFileAsync(pdftotext, [pdfPath, '-']);
    return stdout;
}

async function listImageDimensions(pdfPath: string) {
    const pdfimages = resolveExternalPdfOracle('pdfimages');
    const {stdout} = await execFileAsync(pdfimages, ['-list', pdfPath]);
    return stdout
        .split('\n')
        .filter((line) => /^\s*\d+\s+\d+\s+image\s/u.test(line))
        .map((line) => {
            const fields = line.trim().split(/\s+/u);
            return [Number(fields[3]), Number(fields[4])];
        });
}

describe('desktop PDF optimization with source-only page preflight', () => {
    beforeAll(async () => {
        state.tempRoot = await mkdtemp(join(tmpdir(), 'evb-pdf-optimize-test-'));
        process.env.EVB_PDF_IMAGE_COMBINE_ENABLE = '1';
    });

    afterAll(async () => {
        shutdownPdfPageOpsWorkers();
        if (state.tempRoot) {
            await rm(state.tempRoot, {
                recursive: true,
                force: true,
            });
        }
    });

    it('advances progress cleanly and leaves text-only PDFs untouched without saving a larger copy', async () => {
        const {optimizePdfToFile} = await import('@electron/features/documents/main/pdfOptimization');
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
            {preset: 'balancedScanned'},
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

    it('still recompresses embedded photos on skipped typeset text pages while preserving text', async () => {
        const {optimizePdfToFile} = await import('@electron/features/documents/main/pdfOptimization');
        const outputPath = join(state.tempRoot, 'typeset-photo-out.pdf');
        const originalSize = (await stat(TYPESET_PHOTO_FIXTURE)).size;
        const originalText = await extractText(TYPESET_PHOTO_FIXTURE);

        const result = await optimizePdfToFile(
            TYPESET_PHOTO_FIXTURE,
            outputPath,
            {preset: 'balancedScanned'},
            {requestId: createRequestId('opt-photo')},
        );

        expect(result.outcome).toBe('saved');
        expect(result.optimizedPages).toBe(1);
        expect(existsSync(outputPath)).toBe(true);
        expect((await stat(outputPath)).size).toBeLessThanOrEqual(originalSize * 0.6);
        expect(await extractText(outputPath)).toBe(originalText);
        expect(await listImageDimensions(outputPath)).toEqual([[400, 300]]);
    });

    it('optimizes sparse eligible scan pages and embedded photos together in one mixed document', async () => {
        const {optimizePdfToFile} = await import('@electron/features/documents/main/pdfOptimization');
        const inputPath = join(state.tempRoot, 'mixed-sparse.pdf');
        const outputPath = join(state.tempRoot, 'mixed-sparse-out.pdf');
        const scanDoc = await PDFDocument.load(await readFile(SCAN_FIXTURE));
        const photoDoc = await PDFDocument.load(await readFile(TYPESET_PHOTO_FIXTURE));

        // Page layout:
        // 1: born-digital text (ineligible)
        // 2: searchable scan page 1 (eligible)
        // 3: born-digital text (ineligible)
        // 4: searchable scan page 2 (eligible)
        // 5: typeset page with large photo (ineligible for page replacement, eligible for image recompression)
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
        mixed.addPage(scan1);
        addTextPage('MIXED-DIGITAL-PAGE-THREE');
        mixed.addPage(scan2);
        const [photoPage] = await mixed.copyPages(photoDoc, [0]);
        mixed.addPage(photoPage);
        await writeFile(inputPath, await mixed.save());
        const originalSize = (await stat(inputPath)).size;

        const events: IPdfOptimizeProgress[] = [];
        const result = await optimizePdfToFile(
            inputPath,
            outputPath,
            {preset: 'blackAndWhite'},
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
