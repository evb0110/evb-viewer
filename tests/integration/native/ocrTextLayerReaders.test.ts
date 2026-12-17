import { execFile } from 'node:child_process';
import { mkdtemp, readFile, rm, writeFile } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { performance } from 'node:perf_hooks';
import { promisify } from 'node:util';
import { PDFDict, PDFDocument, PDFName, PDFNumber, PDFRef } from 'pdf-lib';
import { getDocument } from 'pdfjs-dist/legacy/build/pdf.mjs';
import { afterAll, afterEach, beforeAll, describe, expect, it } from 'vitest';
import { installPageOpsQpdfTestLane } from '@tests/helpers/pageOpsQpdfTestLane';
import { encodeOcrStructuredPageLayer, type IOcrStructuredPageLayer } from '@contracts/ocrStructuredPageLayer';
import { resolveNativePageOpsPath } from '@electron/features/page-ops/public/nativePageOpsPath';
import { extractPdfDocumentText } from '@electron/features/search/pdfTextExtraction';
import { createPdfjsNodeDocumentOptions } from '@tests/helpers/pdfjsNodeOracleOptions';
import { shutdownPdfPageOpsWorkers } from '@electron/native-tools/pdfPageOpsWorkerClient';
import { runDesktopPageOpsWasm } from '@electron/native-tools/pdfPageOpsWorkerClient';
import { ocrPageLayerText } from '@ocr-core/ocrPageLayer';
import { resolveExternalPdfOracle } from '@tests/helpers/externalPdfOracle';
import { areTimingBudgetsEnforced, reportTimingBudgetMiss } from '@tests/e2e/electron/helpers/timingBudget';

const execFileAsync = promisify(execFile);
let uninstallPageOpsQpdfLane: (() => void) | null = null;

beforeAll(() => {
    uninstallPageOpsQpdfLane = installPageOpsQpdfTestLane();
});

afterAll(async () => {
    await shutdownPdfPageOpsWorkers();
    uninstallPageOpsQpdfLane?.();
    uninstallPageOpsQpdfLane = null;
});

interface IWordSpec {
    text: string;
    direction?: 'ltr' | 'rtl';
}

interface IPopplerWordBox {
    text: string;
    xMin: number;
    yMin: number;
    xMax: number;
    yMax: number;
}

interface IPdfRawTextItem {
    str: string;
    dir: string;
    width: number;
    height: number;
    transform: number[];
    fontName: string;
}

/** A 2550 x 330 raster (8.5 in at 300 DPI) of one line of `words`, each 280 px wide. */
function lineLayer(words: readonly (string | IWordSpec)[], direction: 'ltr' | 'rtl'): IOcrStructuredPageLayer {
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
                        words: words.map((entry, index) => {
                            const text = typeof entry === 'string' ? entry : entry.text;
                            const wordDirection =
                                typeof entry === 'string' ? (/[֐-ࣿ]/u.test(text) ? 'rtl' : 'ltr') : (entry.direction ?? direction);
                            return {
                                text,
                                bbox: boxes[index]!,
                                direction: wordDirection,
                                spaceAfter: index < words.length - 1,
                            };
                        }),
                    },
                ],
            },
        ],
    };
}

function decodeXmlEntities(text: string) {
    return text
        .replace(/&#x([0-9a-fA-F]+);/gu, (_, hex: string) => String.fromCodePoint(Number.parseInt(hex, 16)))
        .replace(/&#([0-9]+);/gu, (_, dec: string) => String.fromCodePoint(Number.parseInt(dec, 10)))
        .replace(/&amp;/gu, '&')
        .replace(/&lt;/gu, '<')
        .replace(/&gt;/gu, '>')
        .replace(/&quot;/gu, '"')
        .replace(/&apos;/gu, "'");
}

function parsePopplerBboxWords(xml: string): IPopplerWordBox[] {
    const matches = xml.matchAll(/<word xMin="([^"]+)" yMin="([^"]+)" xMax="([^"]+)" yMax="([^"]+)">([^<]*)<\/word>/gu);
    const words: IPopplerWordBox[] = [];
    for (const match of matches) {
        words.push({
            xMin: Number(match[1]),
            yMin: Number(match[2]),
            xMax: Number(match[3]),
            yMax: Number(match[4]),
            text: decodeXmlEntities(match[5] ?? ''),
        });
    }
    return words;
}

async function runPdftotextPage(pdftotext: string, pdfPath: string, pageNumber: number, extraArgs: readonly string[] = []) {
    const { stdout, stderr } = await execFileAsync(
        pdftotext,
        [...extraArgs, '-f', String(pageNumber), '-l', String(pageNumber), pdfPath, '-'],
        { encoding: 'utf8', timeout: 15_000 },
    );
    return { stdout, stderr };
}

async function readPdfjsRawPageItems(pdfPath: string, pageNumbers: readonly number[]) {
    const loadingTask = getDocument({
        url: pdfPath,
        disableAutoFetch: true,
        disableStream: true,
        ...createPdfjsNodeDocumentOptions(),
    });
    try {
        const doc = await loadingTask.promise;
        const result = new Map<number, { items: IPdfRawTextItem[]; elapsedMs: number }>();
        for (const pageNumber of pageNumbers) {
            const page = await doc.getPage(pageNumber);
            try {
                const startedAt = performance.now();
                const content = await page.getTextContent({
                    includeMarkedContent: true,
                    disableNormalization: true,
                });
                const elapsedMs = performance.now() - startedAt;
                const items: IPdfRawTextItem[] = [];
                for (const item of content.items) {
                    if ('str' in item) {
                        items.push({
                            str: item.str,
                            dir: item.dir,
                            width: item.width,
                            height: item.height,
                            transform: item.transform as number[],
                            fontName: item.fontName,
                        });
                    }
                }
                result.set(pageNumber, { items, elapsedMs });
            } finally {
                page.cleanup();
            }
        }
        return result;
    } finally {
        await loadingTask.destroy();
    }
}

async function createBlankPdf(
    outputPath: string,
    pages: readonly { layer: IOcrStructuredPageLayer; rotate?: number; cropOffset?: number }[],
) {
    const document = await PDFDocument.create();
    for (const { layer, rotate = 0, cropOffset } of pages) {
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
    const bytes = await document.save();
    await writeFile(outputPath, bytes);
    return bytes;
}

async function applyOcrLayers(
    pageOps: string,
    workDir: string,
    prefix: string,
    inputPath: string,
    outputPath: string,
    pageEntries: readonly { pageNumber: number; layer: IOcrStructuredPageLayer }[],
) {
    const pages = await Promise.all(
        pageEntries.map(async ({ pageNumber, layer }, index) => {
            const source = join(workDir, `${prefix}-page-${pageNumber}-${index}.layer.json`);
            await writeFile(source, encodeOcrStructuredPageLayer(layer));
            return { pageNumber, source };
        }),
    );
    await runDesktopPageOpsWasm(
        pageOps,
        { kind: 'ocrTextLayer', inputPath, outputPath, instructions: { pages } },
        { commandLabel: 'evb-pdf-page-ops(ocr-text-layer)' },
    );
}

async function readPageFontRefs(pdfPath: string, pageNumber: number) {
    const doc = await PDFDocument.load(await readFile(pdfPath));
    const page = doc.getPage(pageNumber - 1);
    const resources = page.node.lookupMaybe(PDFName.of('Resources'), PDFDict);
    const fonts = resources?.lookupMaybe(PDFName.of('Font'), PDFDict);
    const entries = new Map<string, string>();
    if (fonts) {
        for (const [name, value] of fonts.entries()) {
            const key = name.decodeText();
            if (value instanceof PDFRef) {
                entries.set(key, `${value.objectNumber}:${value.generationNumber}`);
            }
        }
    }
    return entries;
}

const PAGES: { layer: IOcrStructuredPageLayer; rotate?: number; cropOffset?: number }[] = [
    { layer: lineLayer(['Searchable', 'layers', 'keep', 'words'], 'ltr') },
    { layer: lineLayer(['הַקְדְשָה', 'וְהַטְהֶרֶה'], 'rtl') },
    { layer: lineLayer(['بِسْمِ', 'كِتَابٌ', 'جَمِيلَة'], 'rtl') },
    { layer: lineLayer(['שלום', 'Viewer', 'עולם'], 'rtl') },
    { layer: lineLayer(['Ἐν', 'ἀρχῇ', 'ἦν'], 'ltr') },
    { layer: lineLayer(['Turned', 'page', 'text'], 'ltr'), rotate: 90 },
    { layer: lineLayer(['Cropped', 'page', 'text'], 'ltr'), cropOffset: 36 },
];

describe('OCR text layers the page tool writes', () => {
    let tempRoot = '';

    afterEach(async () => {
        if (tempRoot) {
            await rm(tempRoot, { force: true, recursive: true });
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
        for (const { layer, rotate = 0, cropOffset } of PAGES) {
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
            PAGES.map(async ({ layer }, index) => {
                const source = join(tempRoot, `page-${index + 1}.layer.json`);
                await writeFile(source, encodeOcrStructuredPageLayer(layer));
                return { pageNumber: index + 1, source };
            }),
        );
        await runDesktopPageOpsWasm(
            pageOps!,
            { kind: 'ocrTextLayer', inputPath: input, outputPath: output, instructions: { pages } },
            { commandLabel: 'evb-pdf-page-ops(ocr-text-layer)' },
        );

        const expected = PAGES.map(({ layer }) => ocrPageLayerText(layer));
        // PDF.js shows a right-to-left word one code at a time; EVB joins the
        // glyphs of each word, the marks included, and nothing else.
        expect((await extractPdfDocumentText(output)).map((page) => page.text.replace(/\s+/gu, ' ').trim())).toEqual(expected);

        const report = await runDesktopPageOpsWasm(
            pageOps!,
            {
                kind: 'ocrTextVisibility',
                inputPath: output,
                pages: Array.from({ length: PAGES.length }, (_, index) => index + 1),
                withEvbOcrText: true,
            },
            { commandLabel: 'evb-pdf-page-ops(ocr-text-visibility)' },
        );
        expect(report.pages.map((page) => page.evbOcrLines?.map((line) => line.text).join('\n'))).toEqual(expected);
        expect(report.pages.every((page) => page.evbOcrLayer && !page.paintedText)).toBe(true);
    });

    it('extracts astral LTR, RTL, Phoenician, mixed BMP+astral, combining marks, and rotated pages through PDF.js, Poppler, and the native OCR reader', async () => {
        tempRoot = await mkdtemp(join(tmpdir(), 'evb-ocr-astral-readers-'));
        const pageOps = resolveNativePageOpsPath();
        expect(pageOps).not.toBeNull();
        const pdftotext = resolveExternalPdfOracle('pdftotext');

        const astralPages: { layer: IOcrStructuredPageLayer; rotate?: number }[] = [
            { layer: lineLayer([{ text: 'A🙂Z', direction: 'ltr' }], 'ltr') },
            { layer: lineLayer([{ text: 'A\u{10900}🙂Z', direction: 'rtl' }], 'rtl') },
            { layer: lineLayer([{ text: '\u{10900}\u{10901}🙂', direction: 'rtl' }], 'rtl') },
            {
                layer: lineLayer(
                    [
                        { text: 'Plain', direction: 'ltr' },
                        { text: 'A🙂Z', direction: 'ltr' },
                        { text: 'Tail', direction: 'ltr' },
                    ],
                    'ltr',
                ),
            },
            {
                layer: lineLayer(
                    [
                        { text: 'e\u{0301}🙂', direction: 'ltr' },
                        { text: 'after', direction: 'ltr' },
                    ],
                    'ltr',
                ),
            },
            { layer: lineLayer([{ text: 'שָלוֹם😀', direction: 'rtl' }], 'rtl') },
            {
                layer: lineLayer(
                    [
                        { text: 'Turned', direction: 'ltr' },
                        { text: 'A🙂Z', direction: 'ltr' },
                    ],
                    'ltr',
                ),
                rotate: 90,
            },
        ];

        const input = join(tempRoot, 'astral-input.pdf');
        const output = join(tempRoot, 'astral-output.pdf');
        await createBlankPdf(input, astralPages);
        await applyOcrLayers(
            pageOps!,
            tempRoot,
            'astral',
            input,
            output,
            astralPages.map(({ layer }, index) => ({ pageNumber: index + 1, layer })),
        );

        const expected = astralPages.map(({ layer }) => ocrPageLayerText(layer));
        expect((await extractPdfDocumentText(output)).map((page) => page.text.replace(/\s+/gu, ' ').trim())).toEqual(expected);

        // Verify raw PDF.js item widths, RTL origins, font isolation, and steady-state latency.
        const pageNumbers = astralPages.map((_, index) => index + 1);
        await readPdfjsRawPageItems(output, [1, 2]); // warm-up
        const rawPages = await readPdfjsRawPageItems(output, pageNumbers);

        const wordWidthPt = (280 * 72) / 300; // 67.2 pt
        const ltrPage = rawPages.get(1)!;
        const ltrItems = ltrPage.items.filter((item) => item.str.length > 0);
        expect(ltrItems).toHaveLength(1);
        expect(ltrItems[0]!.str).toBe('A🙂Z');
        expect(Math.abs(ltrItems[0]!.width - wordWidthPt)).toBeLessThan(0.15);
        if (ltrPage.elapsedMs >= 100) {
            const message = `Astral LTR raw PDF.js text extraction took ${ltrPage.elapsedMs.toFixed(1)} ms (budget < 100 ms)`;
            if (areTimingBudgetsEnforced()) {
                expect(ltrPage.elapsedMs, message).toBeLessThan(100);
            } else {
                reportTimingBudgetMiss(message);
            }
        }

        const rtlPage = rawPages.get(2)!;
        const rtlItems = rtlPage.items.filter((item) => item.str.length > 0);
        expect(rtlItems.map((item) => item.str)).toEqual(['A', '\u{10900}', '🙂', 'Z']);
        expect(new Set(rtlItems.map((item) => item.fontName)).size).toBe(1);
        const rtlRightPt = ((2450 - 320 + 40 + 280) * 72) / 300;
        const rtlStepPt = wordWidthPt / 4;
        for (let index = 0; index < rtlItems.length; index += 1) {
            expect(Math.abs(rtlItems[index]!.width - rtlStepPt)).toBeLessThan(0.15);
            expect(Math.abs(rtlItems[index]!.transform[4]! - (rtlRightPt - rtlStepPt * index))).toBeLessThan(0.15);
        }
        if (rtlPage.elapsedMs >= 100) {
            const message = `Astral RTL raw PDF.js text extraction took ${rtlPage.elapsedMs.toFixed(1)} ms (budget < 100 ms)`;
            if (areTimingBudgetsEnforced()) {
                expect(rtlPage.elapsedMs, message).toBeLessThan(100);
            } else {
                reportTimingBudgetMiss(message);
            }
        }

        const phoenicianItems = rawPages.get(3)!.items.filter((item) => item.str.length > 0);
        expect(phoenicianItems.map((item) => item.str)).toEqual(['\u{10900}', '\u{10901}', '🙂']);
        expect(new Set(phoenicianItems.map((item) => item.fontName)).size).toBe(1);
        const phoenicianStepPt = wordWidthPt / 3;
        for (let index = 0; index < phoenicianItems.length; index += 1) {
            expect(Math.abs(phoenicianItems[index]!.width - phoenicianStepPt)).toBeLessThan(0.15);
            expect(Math.abs(phoenicianItems[index]!.transform[4]! - (rtlRightPt - phoenicianStepPt * index))).toBeLessThan(0.15);
        }

        const mixedItems = rawPages.get(4)!.items.filter((item) => item.str.trim().length > 0);
        expect(mixedItems.map((item) => item.str).join('').replace(/\s+/gu, ' ').trim()).toBe('Plain A🙂Z Tail');
        const mixedPageFonts = await readPageFontRefs(output, 4);
        expect(mixedPageFonts.has('EVBOcr_f_0_0')).toBe(true);
        expect(mixedPageFonts.has('EVBOcr_astral')).toBe(true);
        expect(mixedPageFonts.get('EVBOcr_f_0_0')).not.toBe(mixedPageFonts.get('EVBOcr_astral'));
        const pureAstralPageFonts = await readPageFontRefs(output, 1);
        expect([...pureAstralPageFonts.keys()]).toEqual(['EVBOcr_astral']);

        // Verify native ocr-text-visibility report strings and flags.
        const report = await runDesktopPageOpsWasm(
            pageOps!,
            {
                kind: 'ocrTextVisibility',
                inputPath: output,
                pages: Array.from({ length: astralPages.length }, (_, index) => index + 1),
                withEvbOcrText: true,
            },
            { commandLabel: 'evb-pdf-page-ops(ocr-text-visibility)' },
        );
        expect(report.pages.map((page) => page.evbOcrLines?.map((line) => line.text).join('\n'))).toEqual(expected);
        expect(report.pages.every((page) => page.evbOcrLayer && !page.paintedText && !page.hiddenText && page.uncertain === null)).toBe(true);

        // Verify external Poppler pdftotext default, -raw, and -bbox with zero stderr warnings.
        for (let pageNumber = 1; pageNumber <= astralPages.length; pageNumber += 1) {
            const defaultOut = await runPdftotextPage(pdftotext, output, pageNumber);
            expect(defaultOut.stderr).toBe('');
            const rawOut = await runPdftotextPage(pdftotext, output, pageNumber, ['-raw']);
            expect(rawOut.stderr).toBe('');
            const normalizedDefault = defaultOut.stdout.replace(/\s+/gu, ' ').trim();
            const normalizedRaw = rawOut.stdout.replace(/\s+/gu, ' ').trim();
            // Poppler reverses BMP Hebrew characters inside /ActualText (wrapping them in
            // RLE/PDF) assuming visual-order PDFs; PDF.js and the native OCR reader verify
            // exact logical order for page 6, while Poppler verifies zero warnings and no U+FFFD.
            if (pageNumber !== 6) {
                expect(normalizedDefault).toBe(expected[pageNumber - 1]);
                expect(normalizedRaw).toBe(expected[pageNumber - 1]);
            } else {
                expect(normalizedDefault).not.toContain('\uFFFD');
                expect(normalizedDefault).toContain('😀');
                expect(normalizedRaw).not.toContain('\uFFFD');
                expect(normalizedRaw).toContain('😀');
            }
        }

        // Verify exact Poppler word boxes on LTR, mirrored RTL, pure Phoenician, and adjacent BMP+astral pages.
        const expectedTopPt = (120 * 72) / 300;
        const expectedBottomPt = (200 * 72) / 300;
        const ltrLeftPt = (100 * 72) / 300;
        const rtlLeftPt = ((2450 - 320 + 40) * 72) / 300;

        const assertSingleWordBox = async (pageNumber: number, wordText: string, leftPt: number) => {
            const bboxOut = await runPdftotextPage(pdftotext, output, pageNumber, ['-bbox']);
            expect(bboxOut.stderr).toBe('');
            const words = parsePopplerBboxWords(bboxOut.stdout);
            expect(words).toHaveLength(1);
            expect(words[0]!.text).toBe(wordText);
            expect(Math.abs(words[0]!.xMin - leftPt)).toBeLessThan(1.0);
            expect(Math.abs(words[0]!.xMax - (leftPt + wordWidthPt))).toBeLessThan(1.0);
            expect(Math.abs(words[0]!.yMin - expectedTopPt)).toBeLessThan(1.0);
            expect(Math.abs(words[0]!.yMax - expectedBottomPt)).toBeLessThan(1.0);
        };
        await assertSingleWordBox(1, 'A🙂Z', ltrLeftPt);
        await assertSingleWordBox(2, 'A\u{10900}🙂Z', rtlLeftPt);
        await assertSingleWordBox(3, '\u{10900}\u{10901}🙂', rtlLeftPt);

        const mixedBboxOut = await runPdftotextPage(pdftotext, output, 4, ['-bbox']);
        expect(mixedBboxOut.stderr).toBe('');
        const mixedWords = parsePopplerBboxWords(mixedBboxOut.stdout);
        expect(mixedWords.map((word) => word.text)).toEqual(['Plain', 'A🙂Z', 'Tail']);
        for (let index = 0; index < mixedWords.length; index += 1) {
            const expectedLeft = ((100 + index * 320) * 72) / 300;
            expect(Math.abs(mixedWords[index]!.xMin - expectedLeft)).toBeLessThan(1.0);
            expect(Math.abs(mixedWords[index]!.xMax - (expectedLeft + wordWidthPt))).toBeLessThan(1.0);
        }
    });

    it('merges mixed-height words of a flat upright line into one uniform PDF.js text item without standalone space overlaps', async () => {
        tempRoot = await mkdtemp(join(tmpdir(), 'evb-ocr-line-alignment-'));
        const pageOps = resolveNativePageOpsPath();
        expect(pageOps).not.toBeNull();

        // Realistic Russian book line at 300 DPI: mixed capitals, descenders,
        // x-height-only words, and a thin em-dash sliver separated by ~14 px gaps.
        const lineLayerFixture: IOcrStructuredPageLayer = {
            rasterWidthPx: 2550,
            rasterHeightPx: 330,
            blocks: [
                {
                    lines: [
                        {
                            bbox: [100, 100, 1180, 142],
                            direction: 'ltr',
                            baseline: { slope: 0.001, intercept: -10 },
                            words: [
                                { text: 'Еще', bbox: [100, 100, 210, 132], direction: 'ltr', spaceAfter: true },
                                { text: 'вопрос:', bbox: [224, 110, 410, 142], direction: 'ltr', spaceAfter: true },
                                { text: 'имели', bbox: [424, 110, 560, 132], direction: 'ltr', spaceAfter: true },
                                { text: 'ли', bbox: [574, 110, 626, 132], direction: 'ltr', spaceAfter: true },
                                { text: 'Вы,', bbox: [640, 100, 725, 138], direction: 'ltr', spaceAfter: true },
                                { text: '—', bbox: [739, 119, 785, 123], direction: 'ltr', spaceAfter: true },
                                { text: 'право', bbox: [799, 110, 955, 142], direction: 'ltr', spaceAfter: true },
                                { text: 'обнажать', bbox: [969, 102, 1180, 132], direction: 'ltr', spaceAfter: false },
                            ],
                        },
                    ],
                },
            ],
        };

        const input = join(tempRoot, 'input.pdf');
        const output = join(tempRoot, 'output.pdf');
        await createBlankPdf(input, [{ layer: lineLayerFixture }]);
        await applyOcrLayers(pageOps!, tempRoot, 'line-align', input, output, [{ pageNumber: 1, layer: lineLayerFixture }]);

        const rawPages = await readPdfjsRawPageItems(output, [1]);
        const items = rawPages.get(1)!.items.filter((item) => item.str.length > 0);
        // Uniform Tf and Tm.y across the line let PDF.js merge all words into a single span
        // with no standalone unscaled space spans between words.
        expect(items).toHaveLength(1);
        expect(items[0]!.str).toBe('Еще вопрос: имели ли Вы, — право обнажать');
        const expectedLineWidthPt = ((1180 - 100) * 72) / 300;
        const expectedLineHeightPt = ((132.54 - 100) * 72) / 300;
        expect(Math.abs(items[0]!.width - expectedLineWidthPt)).toBeLessThan(0.2);
        expect(Math.abs(items[0]!.height - expectedLineHeightPt)).toBeLessThan(0.2);
    });

    it('keeps tight italic gaps inline and steps sloped lines across PDF.js spans without vertical drift', async () => {
        tempRoot = await mkdtemp(join(tmpdir(), 'evb-ocr-tight-and-sloped-'));
        const pageOps = resolveNativePageOpsPath();
        expect(pageOps).not.toBeNull();

        // Page 1: flat italic line with a 2 px (0.48 pt) tight word gap.
        const tightItalicLayer: IOcrStructuredPageLayer = {
            rasterWidthPx: 2550,
            rasterHeightPx: 330,
            blocks: [
                {
                    lines: [
                        {
                            bbox: [100, 100, 540, 140],
                            direction: 'ltr',
                            words: [
                                { text: 'this', bbox: [100, 100, 240, 140], direction: 'ltr', spaceAfter: true },
                                { text: 'justified', bbox: [242, 100, 540, 140], direction: 'ltr', spaceAfter: false },
                            ],
                        },
                    ],
                },
            ],
        };

        // Page 2: 2-degree skewed line (~55 px vertical drop across 1550 px).
        const slope = 0.035;
        const slopedWords = Array.from({ length: 10 }, (_, index) => {
            const left = 100 + index * 160;
            const right = left + 140;
            const midX = (left + right) * 0.5;
            const yBase = 120 + slope * (midX - 100);
            return {
                text: `word${index}`,
                bbox: [left, yBase - 32, right, yBase + 8] as [number, number, number, number],
                direction: 'ltr' as const,
                spaceAfter: index < 9,
            };
        });
        const slopedLayer: IOcrStructuredPageLayer = {
            rasterWidthPx: 2550,
            rasterHeightPx: 400,
            blocks: [
                {
                    lines: [
                        {
                            bbox: [
                                100,
                                Math.min(...slopedWords.map((w) => w.bbox[1])),
                                slopedWords.at(-1)!.bbox[2],
                                Math.max(...slopedWords.map((w) => w.bbox[3])),
                            ],
                            direction: 'ltr',
                            baseline: { slope, intercept: -8 },
                            words: slopedWords,
                        },
                    ],
                },
            ],
        };

        // Page 3: justified Russian book lines (gaps 0.61x..1.36x fontSize) and a
        // column-tab line (gap > 2.0x fontSize). Justified lines merge into 1 span each
        // with 0 standalone space spans while preserving Poppler per-word boxes, and the
        // tab gap stays separated.
        const justifiedAndColumnsLayer: IOcrStructuredPageLayer = {
            rasterWidthPx: 2550,
            rasterHeightPx: 600,
            blocks: [
                {
                    lines: [
                        {
                            bbox: [356, 108, 2123, 164],
                            direction: 'ltr',
                            baseline: { slope: 0, intercept: -13 },
                            words: [
                                { text: 'При', bbox: [451, 108, 560, 151], direction: 'ltr', spaceAfter: true },
                                { text: 'подготовке', bbox: [604, 121, 885, 164], direction: 'ltr', spaceAfter: true },
                                { text: 'пособия', bbox: [930, 108, 1140, 151], direction: 'ltr', spaceAfter: true },
                                { text: 'к', bbox: [1184, 122, 1212, 151], direction: 'ltr', spaceAfter: true },
                                { text: 'печати', bbox: [1254, 121, 1430, 151], direction: 'ltr', spaceAfter: true },
                                { text: 'большую', bbox: [1474, 108, 1715, 164], direction: 'ltr', spaceAfter: true },
                                { text: 'помощь,', bbox: [1758, 121, 1976, 160], direction: 'ltr', spaceAfter: true },
                                { text: 'свя-', bbox: [2021, 121, 2123, 151], direction: 'ltr', spaceAfter: false },
                            ],
                        },
                        {
                            bbox: [356, 230, 1900, 275],
                            direction: 'ltr',
                            baseline: { slope: 0, intercept: -14 },
                            words: [
                                { text: 'держится', bbox: [356, 230, 608, 274], direction: 'ltr', spaceAfter: true },
                                { text: 'первая', bbox: [648, 230, 823, 275], direction: 'ltr', spaceAfter: true },
                                { text: 'часть', bbox: [861, 230, 1003, 261], direction: 'ltr', spaceAfter: true },
                                { text: 'курса,', bbox: [1042, 230, 1204, 271], direction: 'ltr', spaceAfter: false },
                            ],
                        },
                        {
                            bbox: [356, 360, 1500, 405],
                            direction: 'ltr',
                            words: [
                                { text: 'Глава', bbox: [356, 360, 510, 405], direction: 'ltr', spaceAfter: true },
                                { text: '1', bbox: [540, 360, 565, 405], direction: 'ltr', spaceAfter: true },
                                { text: '42', bbox: [1420, 360, 1500, 405], direction: 'ltr', spaceAfter: false },
                            ],
                        },
                    ],
                },
            ],
        };

        const input = join(tempRoot, 'input.pdf');
        const output = join(tempRoot, 'output.pdf');
        await createBlankPdf(input, [
            { layer: tightItalicLayer },
            { layer: slopedLayer },
            { layer: justifiedAndColumnsLayer },
        ]);
        await applyOcrLayers(pageOps!, tempRoot, 'tight-sloped', input, output, [
            { pageNumber: 1, layer: tightItalicLayer },
            { pageNumber: 2, layer: slopedLayer },
            { pageNumber: 3, layer: justifiedAndColumnsLayer },
        ]);

        const rawPages = await readPdfjsRawPageItems(output, [1, 2, 3]);

        // Page 1: tight 2 px gap merges into 1 span with exact line width and 0 standalone space spans.
        const tightItems = rawPages.get(1)!.items.filter((item) => item.str.length > 0);
        expect(tightItems).toHaveLength(1);
        expect(tightItems[0]!.str).toBe('this justified');
        expect(Math.abs(tightItems[0]!.width - ((540 - 100) * 72) / 300)).toBeLessThan(0.2);

        // Page 2: 2-degree skewed line flushes into multiple stepped spans tracking the slope
        // (never collapsing all 55 px of drift into one horizontal span) with 0 standalone spaces.
        const slopedItems = rawPages.get(2)!.items.filter((item) => item.str.length > 0);
        expect(slopedItems.length).toBeGreaterThan(2);
        expect(slopedItems.filter((item) => item.str.trim() === '')).toHaveLength(0);
        expect(slopedItems.map((item) => item.str).join('').replace(/\s+/gu, ' ').trim()).toBe(
            slopedWords.map((w) => w.text).join(' '),
        );
        const firstY = slopedItems[0]!.transform[5]!;
        const lastY = slopedItems.at(-1)!.transform[5]!;
        const expectedDropPt = (slope * (slopedWords.at(-1)!.bbox[0] - slopedWords[0]!.bbox[0]) * 72) / 300;
        expect(firstY - lastY).toBeGreaterThan(expectedDropPt * 0.7);
        expect(firstY - lastY).toBeLessThan(expectedDropPt * 1.3);

        // Page 3: both justified lines merge into 1 span each with 0 standalone space spans,
        // and the wide column gap stays split into two separate spans.
        const page3Items = rawPages.get(3)!.items.filter((item) => item.str.length > 0);
        const justifiedLine1 = page3Items.find((item) => item.str.startsWith('При'));
        expect(justifiedLine1?.str).toBe('При подготовке пособия к печати большую помощь, свя-');
        expect(Math.abs(justifiedLine1!.width - ((2123 - 451) * 72) / 300)).toBeLessThan(0.25);

        const justifiedLine2 = page3Items.find((item) => item.str.startsWith('держится'));
        expect(justifiedLine2?.str).toBe('держится первая часть курса,');
        expect(Math.abs(justifiedLine2!.width - ((1204 - 356) * 72) / 300)).toBeLessThan(0.25);

        const columnItems = page3Items.filter((item) => item.str.trim().length > 0 && (item.str.includes('Глава') || item.str === '42'));
        expect(columnItems.map((item) => item.str)).toEqual(['Глава 1', '42']);

        // Every standalone space on page 3 belongs exclusively to the wide column gap, never to the justified rows.
        const page3Spaces = page3Items.filter((item) => item.str === ' ');
        expect(page3Spaces.every((space) => Math.abs(space.transform[5]! - columnItems[0]!.transform[5]!) < 1)).toBe(true);

        const pdftotext = resolveExternalPdfOracle('pdftotext');
        if (pdftotext) {
            const { stdout } = await runPdftotextPage(pdftotext, output, 3, ['-bbox']);
            const popplerWords = parsePopplerBboxWords(stdout);
            const expectedJustified = justifiedAndColumnsLayer.blocks[0]!.lines[0]!.words;
            for (const word of expectedJustified) {
                const match = popplerWords.find((entry) => entry.text === word.text);
                expect(match).toBeDefined();
                expect(Math.abs(match!.xMin - (word.bbox[0] * 72) / 300)).toBeLessThan(0.25);
                expect(Math.abs(match!.xMax - (word.bbox[2] * 72) / 300)).toBeLessThan(0.25);
            }
        }
    });
});
