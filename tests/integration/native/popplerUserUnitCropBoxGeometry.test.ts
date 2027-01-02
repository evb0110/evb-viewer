import { mkdir, mkdtemp, readFile, rm, writeFile } from 'node:fs/promises';
import { join } from 'node:path';
import * as pdfjsLib from 'pdfjs-dist/legacy/build/pdf.mjs';
import * as v from 'valibot';
import { afterEach, beforeEach, describe, expect, it } from 'vitest';
import { encodeOcrStructuredPageLayer } from '@contracts/ocrStructuredPageLayer';
import { resolvePdfRasterDimensions } from '@tests/helpers/pdfRasterTestGeometry';
import { runEngine } from '@scripts/lib/runEngine';
import { buildCroppedFixturePdf, EXACT_PAGE_GEOMETRY_TABLE_SCHEMA } from '@tests/helpers/croppedPdfFixture';
import { extractPdfDocumentText } from '@tests/helpers/enginePdf';

describe('Poppler UserUnit and canonical CropBox geometry (WS-14a)', () => {
    let tempDir = '';

    beforeEach(async () => {
        await mkdir(join(process.cwd(), '.devkit'), { recursive: true });
        tempDir = await mkdtemp(join(process.cwd(), '.devkit', 'ws14a-integration-'));
    });

    afterEach(async () => {
        if (tempDir) {
            await rm(tempDir, { force: true, recursive: true });
            tempDir = '';
        }
    });

    it('matches PDF.js OCR raster pixel grids on UserUnit, rotated, disjoint, and partial-crop pages and writes readable OCR text layers', async () => {
        const ocrPdf = await buildCroppedFixturePdf(join(tempDir, 'ocr-matrix.pdf'), [
            {
                mediaBox: [0, 0, 200, 200],
                userUnit: 2,
            },
            {
                mediaBox: [0, 0, 200, 300],
                rotation: 90,
                userUnit: 2,
            },
            {
                mediaBox: [0, 0, 200, 200],
                cropBox: [250, 250, 400, 400],
            },
            {
                mediaBox: [-100, -50, 200, 250],
                cropBox: [-64, -14, 164, 178],
                rotation: 90,
            },
        ]);

        const geometryTable = v.parse(
            EXACT_PAGE_GEOMETRY_TABLE_SCHEMA,
            (await runEngine({ kind: 'pdf-operation', options: { operation: 'readPageSizes' } }, [ocrPdf])).report.data,
        );
        expect(geometryTable.pageCount).toBe(4);
        const loadingTask = pdfjsLib.getDocument({ data: new Uint8Array(await readFile(ocrPdf)) });
        const pdfjsDoc = await loadingTask.promise;
        const dpi = 144;
        const renderedSizes: Array<{ width: number; height: number }> = [];

        try {
            for (const pageNumber of [1, 2, 3, 4]) {
                const pageGeometry = geometryTable.pages.find((entry) => entry.pageNumber === pageNumber);
                expect(pageGeometry).toBeDefined();
                const dims = resolvePdfRasterDimensions(pageGeometry!, dpi);

                const pdfjsPage = await pdfjsDoc.getPage(pageNumber);
                const viewport = pdfjsPage.getViewport({ scale: dpi / 72 });
                const pdfjsSize = {
                    width: Math.max(1, Math.ceil(viewport.width)),
                    height: Math.max(1, Math.ceil(viewport.height)),
                };

                const desktopSize = {
                    width: dims.widthPx,
                    height: dims.heightPx,
                };
                renderedSizes.push(desktopSize);
                expect(desktopSize).toEqual(pdfjsSize);
                pdfjsPage.cleanup();
            }
        } finally {
            await loadingTask.destroy();
        }

        // Write an OCR text layer onto page 1 (UserUnit=2, 800x800 physical raster at 144 DPI) and verify readback.
        const layerPath = join(tempDir, 'page-1.layer.json');
        await writeFile(
            layerPath,
            encodeOcrStructuredPageLayer({
                rasterWidthPx: renderedSizes[0]!.width,
                rasterHeightPx: renderedSizes[0]!.height,
                blocks: [
                    {
                        lines: [
                            {
                                bbox: [80, 80, 420, 140],
                                direction: 'ltr',
                                words: [
                                    { text: 'UserUnit', bbox: [80, 80, 240, 140], direction: 'ltr', spaceAfter: true },
                                    { text: 'Aligned', bbox: [260, 80, 420, 140], direction: 'ltr', spaceAfter: false },
                                ],
                            },
                        ],
                    },
                ],
            }),
        );
        const searchablePdfPath = join(tempDir, 'ws14a-ocr-write-merged.pdf');
        await runEngine(
            {
                kind: 'pdf-operation',
                options: {
                    operation: 'ocrTextLayer',
                    afterPage: 1,
                    payload: { pages: [{ pageNumber: 1, source: 0 }] },
                },
            },
            [ocrPdf, layerPath],
            { outputPath: searchablePdfPath },
        );
        const extracted = await extractPdfDocumentText(searchablePdfPath);
        expect(extracted[0]!.text.replace(/\s+/gu, ' ').trim()).toBe('UserUnit Aligned');
    });
});
