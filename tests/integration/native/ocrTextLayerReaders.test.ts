import {mkdtemp, rm, writeFile} from 'node:fs/promises';
import {tmpdir} from 'node:os';
import {join} from 'node:path';
import {PDFDocument, PDFName, PDFNumber} from 'pdf-lib';
import {afterAll, afterEach, describe, expect, it} from 'vitest';
import {encodeOcrStructuredPageLayer, type IOcrStructuredPageLayer} from '@contracts/ocrStructuredPageLayer';
import {decodePdfOcrTextVisibilityReport} from '@contracts/pdfOcrTextVisibility';
import {resolveNativePageOpsPath} from '@electron/features/page-ops/public/nativePageOpsPath';
import {extractTextWithPdfjs} from '@electron/features/search/pdfjsPageTexts';
import {shutdownPdfPageOpsWorkers} from '@electron/native-tools/pdfPageOpsWorkerClient';
import {runNativeToolCommand} from '@electron/native-tools/runNativeToolCommand';
import {ocrPageLayerText} from '@ocr-core/ocrPageLayer';

/** A 2550 x 330 raster (8.5 in at 300 DPI) of one line of `words`, each 280 px wide. */
function lineLayer(words: readonly string[], direction: 'ltr' | 'rtl'): IOcrStructuredPageLayer {
    const boxes = words.map((_, index): [number, number, number, number] => {
        const left = direction === 'ltr' ? 100 + index * 320 : 2450 - (index + 1) * 320 + 40;
        return [left, 120, left + 280, 200];
    });
    return {
        rasterWidthPx: 2550,
        rasterHeightPx: 330,
        blocks: [
            {
                lines: [
                    {
                        bbox: [Math.min(...boxes.map((box) => box[0])), 120, Math.max(...boxes.map((box) => box[2])), 200],
                        direction,
                        words: words.map((text, index) => ({
                            text,
                            bbox: boxes[index]!,
                            direction: /[֐-ࣿ]/u.test(text) ? 'rtl' : 'ltr',
                            spaceAfter: index < words.length - 1,
                        })),
                    },
                ],
            },
        ],
    };
}

const PAGES: {layer: IOcrStructuredPageLayer; rotate?: number; cropOffset?: number}[] = [
    {layer: lineLayer(['Searchable', 'layers', 'keep', 'words'], 'ltr')},
    {layer: lineLayer(['הַקְדְשָה', 'וְהַטְהֶרֶה'], 'rtl')},
    {layer: lineLayer(['بِسْمِ', 'كِتَابٌ', 'جَمِيلَة'], 'rtl')},
    {layer: lineLayer(['שלום', 'Viewer', 'עולם'], 'rtl')},
    {layer: lineLayer(['Ἐν', 'ἀρχῇ', 'ἦν'], 'ltr')},
    {layer: lineLayer(['Turned', 'page', 'text'], 'ltr'), rotate: 90},
    {layer: lineLayer(['Cropped', 'page', 'text'], 'ltr'), cropOffset: 36},
];

describe('OCR text layers the page tool writes', () => {
    let tempRoot = '';

    afterEach(async () => {
        if (tempRoot) {
            await rm(tempRoot, {force: true, recursive: true});
            tempRoot = '';
        }
    });

    afterAll(() => {
        shutdownPdfPageOpsWorkers();
    });

    it('read back word for word through PDF.js and the OCR layer reader, pointed right-to-left words whole', async () => {
        tempRoot = await mkdtemp(join(tmpdir(), 'evb-ocr-layer-readers-'));
        const pageOps = resolveNativePageOpsPath();
        expect(pageOps).not.toBeNull();
        // Each layer on a blank page of its raster's size at 300 DPI, as displayed.
        const document = await PDFDocument.create();
        for (const {layer, rotate = 0, cropOffset} of PAGES) {
            const [width, height] = [(layer.rasterWidthPx * 72) / 300, (layer.rasterHeightPx * 72) / 300];
            const [pageWidth, pageHeight] = rotate % 180 === 0 ? [width, height] : [height, width];
            const offset = cropOffset ?? 0;
            const page = document.addPage([pageWidth + offset * 2, pageHeight + offset * 2]);
            if (cropOffset !== undefined) {
                page.setCropBox(offset, offset, pageWidth, pageHeight);
            }
            if (rotate) {
                page.node.set(PDFName.of('Rotate'), PDFNumber.of(rotate));
            }
        }
        const input = join(tempRoot, 'input.pdf');
        const output = join(tempRoot, 'output.pdf');
        await writeFile(input, await document.save());
        const pages = await Promise.all(
            PAGES.map(async ({layer}, index) => {
                const source = join(tempRoot, `page-${index + 1}.layer.json`);
                await writeFile(source, encodeOcrStructuredPageLayer(layer));
                return {pageNumber: index + 1, source};
            }),
        );
        const instructions = join(tempRoot, 'instructions.json');
        await writeFile(instructions, JSON.stringify({pages}));
        await runNativeToolCommand(pageOps!, ['ocr-text-layer', '--input', input, '--output', output, '--instructions-file', instructions], {
            commandLabel: 'evb-pdf-page-ops(ocr-text-layer)',
        });

        const expected = PAGES.map(({layer}) => ocrPageLayerText(layer));
        // PDF.js shows a right-to-left word one code at a time; EVB joins the
        // glyphs of each word, the marks included, and nothing else.
        expect((await extractTextWithPdfjs(output)).map((page) => page.text.replace(/\s+/gu, ' ').trim())).toEqual(expected);

        const pagesFile = join(tempRoot, 'pages.txt');
        await writeFile(pagesFile, `1-${PAGES.length}\n`);
        const {stdout} = await runNativeToolCommand(
            pageOps!,
            ['ocr-text-visibility', '--input', output, '--pages-file', pagesFile, '--with-evb-ocr-text'],
            {commandLabel: 'evb-pdf-page-ops(ocr-text-visibility)'},
        );
        const report = decodePdfOcrTextVisibilityReport(JSON.parse(stdout));
        expect(report.pages.map((page) => page.evbOcrLines?.map((line) => line.text).join('\n'))).toEqual(expected);
        expect(report.pages.every((page) => page.evbOcrLayer && !page.paintedText)).toBe(true);
    });
});
