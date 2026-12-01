import {existsSync} from 'node:fs';
import {mkdtemp, readFile, readdir, rm, writeFile} from 'node:fs/promises';
import {tmpdir} from 'node:os';
import {join} from 'node:path';
import {
    closePath,
    fill,
    lineTo,
    moveTo,
    PDFDocument,
    PDFName,
    popGraphicsState,
    pushGraphicsState,
    rgb,
    setFillingRgbColor,
    StandardFonts,
} from 'pdf-lib';
import {afterEach, beforeEach, describe, expect, it} from 'vitest';
import {
    buildPopplerEnv,
    createOcrRasterRenderLimits,
    renderOcrPageBatchToPpm,
    renderPdfPageToPpm,
    resolveOcrRasterRenderKey,
} from '@electron/features/ocr/pipeline/popplerStage';
import type {IOcrPipelinePaths} from '@electron/features/ocr/pipeline/types';
import {getPdfNativeToolPaths} from '@electron/pdf/nativeToolPaths';
import {JobBroker} from '@electron/resources/jobBroker';
import {planOcrRasterBatches} from '@ocr-core/ocrRasterBatches';

// The bundled Poppler of this host; a checkout without staged runtime tools skips these checks.
const popplerPaths = (() => {
    try {
        return getPdfNativeToolPaths();
    } catch {
        return null;
    }
})();
const HAS_BUNDLED_POPPLER = popplerPaths !== null && existsSync(popplerPaths.pdftoppm);
const SCAN_PNG = join(process.cwd(), 'tests/fixtures/electron/greek-sublanguage/ell-registry-200ppi.png');
const DPI = 150;
const GIB = 1024 ** 3;
/** How far Poppler builds may round a page's pixel size from its exact geometry. */
const POPPLER_ROUNDING_PX = 2;

let scratch: string;

/** A scanned page with a red annotation drawn by its appearance stream, between two plain pages. */
async function createAnnotatedScanPdf() {
    const document = await PDFDocument.create();
    const scan = await document.embedPng(await readFile(SCAN_PNG));
    const font = await document.embedFont(StandardFonts.Helvetica);
    for (let index = 0; index < 3; index += 1) {
        const page = document.addPage([scan.width * 0.36, scan.height * 0.36]);
        page.drawImage(scan, {x: 0, y: 0, width: page.getWidth(), height: page.getHeight()});
        page.drawText(`Page ${index + 1}`, {x: 12, y: 12, size: 10, font});
        if (index === 1) {
            const appearance = document.context.formXObject(
                [
                    pushGraphicsState(),
                    setFillingRgbColor(1, 0, 0),
                    moveTo(0, 0),
                    lineTo(120, 0),
                    lineTo(120, 40),
                    lineTo(0, 40),
                    closePath(),
                    fill(),
                    popGraphicsState(),
                ],
                {BBox: [0, 0, 120, 40]},
            );
            const annotation = document.context.register(
                document.context.obj({
                    Type: 'Annot',
                    Subtype: 'Square',
                    Rect: [60, 60, 180, 100],
                    F: 4,
                    AP: {N: document.context.register(appearance)},
                }),
            );
            page.node.set(PDFName.of('Annots'), document.context.obj([annotation]));
        }
    }
    return document.save();
}

/** Pages of different sizes and orientations, one viewed through a crop box. */
async function createMixedSizePdf() {
    const document = await PDFDocument.create();
    const font = await document.embedFont(StandardFonts.Helvetica);
    const sizes: Array<[number, number]> = [
        [612, 792],
        [842, 595],
        [300, 500],
        [612, 792],
    ];
    for (const [index, [width, height]] of sizes.entries()) {
        const page = document.addPage([width, height]);
        page.drawRectangle({x: 20, y: 20, width: width - 40, height: height - 40, borderColor: rgb(0, 0, 0.6), borderWidth: 3});
        page.drawText(`Mixed page ${index + 1}: ${width} x ${height}`, {x: 40, y: height / 2, size: 18, font});
        if (index === 3) {
            page.setCropBox(36, 72, 400, 500);
        }
    }
    return document.save();
}

function pagePointsToInches(document: PDFDocument, pageNumber: number) {
    const {width, height} = document.getPage(pageNumber - 1).getCropBox();
    return {width: width / 72, height: height / 72};
}

async function expectBatchMatchesSinglePages(pdfBytes: Uint8Array) {
    const sourcePdfPath = join(scratch, 'source.pdf');
    await writeFile(sourcePdfPath, pdfBytes);
    const document = await PDFDocument.load(pdfBytes);
    const paths: IOcrPipelinePaths = {
        tessdataPath: scratch,
        pdftoppmBinary: popplerPaths!.pdftoppm,
        tempDir: scratch,
        ...(popplerPaths!.popplerDataDir === undefined ? {} : {popplerDataDir: popplerPaths!.popplerDataDir}),
        ...(popplerPaths!.popplerFontConfigDir === undefined ? {} : {popplerFontConfigDir: popplerPaths!.popplerFontConfigDir}),
    };
    const popplerEnv = buildPopplerEnv(paths);
    const signal = new AbortController().signal;
    const pages = Array.from({length: document.getPageCount()}, (_, index) => {
        const pageNumber = index + 1;
        const limits = createOcrRasterRenderLimits(pagePointsToInches(document, pageNumber), DPI);
        return {pageNumber, limits, renderKey: resolveOcrRasterRenderKey(limits, DPI), rasterBytes: 0};
    });
    // Every page renders with the same switches, so all of them form one batch.
    expect(planOcrRasterBatches(pages).map((batch) => batch.map((page) => page.pageNumber))).toEqual([
        pages.map((page) => page.pageNumber),
    ]);

    const single = new Map<number, Buffer>();
    for (const page of pages) {
        const outputPath = join(scratch, `single-${page.pageNumber}.ppm`);
        await renderPdfPageToPpm(
            paths,
            () => undefined,
            page.pageNumber,
            sourcePdfPath,
            outputPath,
            DPI,
            popplerEnv,
            signal,
            undefined,
            page.limits,
        );
        single.set(page.pageNumber, await readFile(outputPath));
    }
    const targets = pages.map((page) => ({
        pageNumber: page.pageNumber,
        limits: page.limits,
        outputPath: join(scratch, `batch-${page.pageNumber}.ppm`),
    }));
    await renderOcrPageBatchToPpm({
        paths,
        log: () => undefined,
        sourcePdfPath,
        dpi: DPI,
        popplerEnv,
        targets,
        brokerOwnerId: 'ocr:batch-parity',
        signal,
        broker: new JobBroker({cpuTokens: 2, estimatedResidentBytes: 4 * GIB, nativeProcesses: 2, ioWeight: 4}),
    });
    for (const target of targets) {
        const batched = await readFile(target.outputPath);
        expect(batched.subarray(0, 32).toString('latin1')).toMatch(/^P6\n\d+ \d+\n255\n/u);
        expect(batched.equals(single.get(target.pageNumber)!), `page ${target.pageNumber} differs`).toBe(true);
    }
    // The batch's own scratch directory is gone once its pages moved into place.
    expect((await readdir(scratch)).filter((name) => name.startsWith('pdftoppm-batch-'))).toEqual([]);
    return {single, pages};
}

describe.runIf(HAS_BUNDLED_POPPLER)('OCR Poppler raster batches against the bundled pdftoppm', () => {
    beforeEach(async () => {
        scratch = await mkdtemp(join(tmpdir(), 'evb-ocr-poppler-batch-'));
    });

    afterEach(async () => {
        await rm(scratch, {recursive: true, force: true});
    });

    it('renders an annotated scan byte-identically to single-page renders, annotation appearance included', async () => {
        const {single} = await expectBatchMatchesSinglePages(await createAnnotatedScanPdf());
        // The annotation's red appearance is painted into the page OCR reads.
        const annotated = single.get(2)!;
        const header = /^P6\n(\d+) (\d+)\n255\n/u.exec(annotated.subarray(0, 32).toString('latin1'))!;
        let red = 0;
        for (let offset = header[0].length; offset + 2 < annotated.byteLength; offset += 3) {
            if (annotated[offset] === 255 && annotated[offset + 1] === 0 && annotated[offset + 2] === 0) {
                red += 1;
            }
        }
        expect(red).toBeGreaterThan(1_000);
    });

    it('renders pages of mixed sizes and a cropped page byte-identically and within their own limits', async () => {
        const {single, pages} = await expectBatchMatchesSinglePages(await createMixedSizePdf());
        for (const page of pages) {
            const header = /^P6\n(\d+) (\d+)\n/u.exec(single.get(page.pageNumber)!.subarray(0, 32).toString('latin1'))!;
            // Poppler versions round a page's last pixel row or column differently (1651 rows on Linux, 1650 on macOS).
            expect(Math.abs(Number(header[1]) - page.limits.expectedWidthPx), `page ${page.pageNumber} width`).toBeLessThanOrEqual(
                POPPLER_ROUNDING_PX,
            );
            expect(Math.abs(Number(header[2]) - page.limits.expectedHeightPx), `page ${page.pageNumber} height`).toBeLessThanOrEqual(
                POPPLER_ROUNDING_PX,
            );
        }
        expect(new Set(pages.map((page) => page.limits.expectedWidthPx)).size).toBeGreaterThan(2);
    });
});
