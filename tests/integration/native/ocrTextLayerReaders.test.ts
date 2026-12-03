import {execFile} from 'node:child_process';
import {mkdtemp, readFile, rm, writeFile} from 'node:fs/promises';
import {tmpdir} from 'node:os';
import {join} from 'node:path';
import {performance} from 'node:perf_hooks';
import {promisify} from 'node:util';
import {PDFDict, PDFDocument, PDFName, PDFNumber, PDFRef, StandardFonts, degrees} from 'pdf-lib';
import {getDocument} from 'pdfjs-dist/legacy/build/pdf.mjs';
import {afterAll, afterEach, describe, expect, it} from 'vitest';
import {encodeOcrStructuredPageLayer, type IOcrStructuredPageLayer} from '@contracts/ocrStructuredPageLayer';
import {decodePdfOcrTextVisibilityReport} from '@contracts/pdfOcrTextVisibility';
import {selectOcrPagesForSupersession} from '@electron/features/ocr/pipeline/selectOcrPagesForSupersession';
import {resolveNativePageOpsPath} from '@electron/features/page-ops/public/nativePageOpsPath';
import {createPdfjsNodeDocumentOptions, extractTextWithPdfjs} from '@electron/features/search/pdfjsPageTexts';
import {shutdownPdfPageOpsWorkers} from '@electron/native-tools/pdfPageOpsWorkerClient';
import {runNativeToolCommand} from '@electron/native-tools/runNativeToolCommand';
import {getPdfNativeToolPaths} from '@electron/pdf/nativeToolPaths';
import {ocrPageLayerText} from '@ocr-core/ocrPageLayer';
import {filterOcrLayerPaintedWords} from '@ocr-core/paintedTextBoxes';

const execFileAsync = promisify(execFile);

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

interface IPdfjsRawTextItem {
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
    const {stdout, stderr} = await execFileAsync(
        pdftotext,
        [...extraArgs, '-f', String(pageNumber), '-l', String(pageNumber), pdfPath, '-'],
        {encoding: 'utf8', timeout: 15_000},
    );
    return {stdout, stderr};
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
        const result = new Map<number, {items: IPdfjsRawTextItem[]; elapsedMs: number}>();
        for (const pageNumber of pageNumbers) {
            const page = await doc.getPage(pageNumber);
            try {
                const startedAt = performance.now();
                const content = await page.getTextContent({
                    includeMarkedContent: true,
                    disableNormalization: true,
                });
                const elapsedMs = performance.now() - startedAt;
                const items: IPdfjsRawTextItem[] = [];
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
                result.set(pageNumber, {items, elapsedMs});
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
    pages: readonly {layer: IOcrStructuredPageLayer; rotate?: number; cropOffset?: number}[],
) {
    const document = await PDFDocument.create();
    for (const {layer, rotate = 0, cropOffset} of pages) {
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
    pageEntries: readonly {pageNumber: number; layer: IOcrStructuredPageLayer}[],
) {
    const pages = await Promise.all(
        pageEntries.map(async ({pageNumber, layer}, index) => {
            const source = join(workDir, `${prefix}-page-${pageNumber}-${index}.layer.json`);
            await writeFile(source, encodeOcrStructuredPageLayer(layer));
            return {pageNumber, source};
        }),
    );
    const instructions = join(workDir, `${prefix}-instructions.json`);
    await writeFile(instructions, JSON.stringify({pages}));
    await runNativeToolCommand(pageOps, ['ocr-text-layer', '--input', inputPath, '--output', outputPath, '--instructions-file', instructions], {
        commandLabel: 'evb-pdf-page-ops(ocr-text-layer)',
    });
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

    it('extracts astral LTR, RTL, Phoenician, mixed BMP+astral, combining marks, and rotated pages through PDF.js, Poppler, and the native OCR reader', async () => {
        tempRoot = await mkdtemp(join(tmpdir(), 'evb-ocr-astral-readers-'));
        const pageOps = resolveNativePageOpsPath();
        expect(pageOps).not.toBeNull();
        const pdftotext = process.env.EVB_PDFTOTEXT_PATH ?? getPdfNativeToolPaths().pdftotext;

        const astralPages: {layer: IOcrStructuredPageLayer; rotate?: number}[] = [
            {layer: lineLayer([{text: 'A🙂Z', direction: 'ltr'}], 'ltr')},
            {layer: lineLayer([{text: 'A\u{10900}🙂Z', direction: 'rtl'}], 'rtl')},
            {layer: lineLayer([{text: '\u{10900}\u{10901}🙂', direction: 'rtl'}], 'rtl')},
            {
                layer: lineLayer(
                    [
                        {text: 'Plain', direction: 'ltr'},
                        {text: 'A🙂Z', direction: 'ltr'},
                        {text: 'Tail', direction: 'ltr'},
                    ],
                    'ltr',
                ),
            },
            {
                layer: lineLayer(
                    [
                        {text: 'e\u{0301}🙂', direction: 'ltr'},
                        {text: 'after', direction: 'ltr'},
                    ],
                    'ltr',
                ),
            },
            {layer: lineLayer([{text: 'שָלוֹם😀', direction: 'rtl'}], 'rtl')},
            {
                layer: lineLayer(
                    [
                        {text: 'Turned', direction: 'ltr'},
                        {text: 'A🙂Z', direction: 'ltr'},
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
            astralPages.map(({layer}, index) => ({pageNumber: index + 1, layer})),
        );

        const expected = astralPages.map(({layer}) => ocrPageLayerText(layer));
        expect((await extractTextWithPdfjs(output)).map((page) => page.text.replace(/\s+/gu, ' ').trim())).toEqual(expected);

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
        expect(ltrPage.elapsedMs).toBeLessThan(100);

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
        expect(rtlPage.elapsedMs).toBeLessThan(100);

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
        const pagesFile = join(tempRoot, 'astral-pages.txt');
        await writeFile(pagesFile, `1-${astralPages.length}\n`);
        const {stdout} = await runNativeToolCommand(
            pageOps!,
            ['ocr-text-visibility', '--input', output, '--pages-file', pagesFile, '--with-evb-ocr-text'],
            {commandLabel: 'evb-pdf-page-ops(ocr-text-visibility)'},
        );
        const report = decodePdfOcrTextVisibilityReport(JSON.parse(stdout));
        expect(report.pages.map((page) => page.evbOcrLines?.map((line) => line.text).join('\n'))).toEqual(expected);
        expect(report.pages.every((page) => page.evbOcrLayer && !page.paintedText && !page.hiddenText && page.uncertain === null)).toBe(true);

        // Verify Poppler pdftotext default, -raw, and -bbox with zero stderr warnings.
        if (pdftotext) {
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
        }
    });

    it('reuses equal companion codebooks across independent incremental appends, isolates distinct codebooks, and removes stale aliases on BMP replacement', async () => {
        tempRoot = await mkdtemp(join(tmpdir(), 'evb-ocr-astral-incremental-'));
        const pageOps = resolveNativePageOpsPath();
        expect(pageOps).not.toBeNull();
        const pdftotext = process.env.EVB_PDFTOTEXT_PATH ?? getPdfNativeToolPaths().pdftotext;

        const basePath = join(tempRoot, 'base.pdf');
        const run1Path = join(tempRoot, 'run1.pdf');
        const run2Path = join(tempRoot, 'run2.pdf');
        const run3Path = join(tempRoot, 'run3.pdf');

        const templateLayer = lineLayer([{text: 'A🙂Z', direction: 'ltr'}], 'ltr');
        const baseBytes = await createBlankPdf(basePath, [{layer: templateLayer}, {layer: templateLayer}, {layer: templateLayer}]);

        // First independent append: page 1 with A🙂Z.
        await applyOcrLayers(pageOps!, tempRoot, 'run1', basePath, run1Path, [
            {pageNumber: 1, layer: lineLayer([{text: 'A🙂Z', direction: 'ltr'}], 'ltr')},
        ]);
        const run1Bytes = await readFile(run1Path);
        expect(Buffer.compare(run1Bytes.subarray(0, baseBytes.length), Buffer.from(baseBytes))).toBe(0);

        // Second independent append:
        // - page 2 has the exact same scalar set in changed order (Z🙂A) -> must reuse page 1's companion font ID;
        // - page 3 has a distinct scalar set with overlapping CIDs (A𐤀🙂Z, RTL) -> must use a distinct font ID.
        await applyOcrLayers(pageOps!, tempRoot, 'run2', run1Path, run2Path, [
            {pageNumber: 2, layer: lineLayer([{text: 'Z🙂A', direction: 'ltr'}], 'ltr')},
            {pageNumber: 3, layer: lineLayer([{text: 'A\u{10900}🙂Z', direction: 'rtl'}], 'rtl')},
        ]);
        const run2Bytes = await readFile(run2Path);
        expect(Buffer.compare(run2Bytes.subarray(0, run1Bytes.length), run1Bytes)).toBe(0);

        const run2Page1Fonts = await readPageFontRefs(run2Path, 1);
        const run2Page2Fonts = await readPageFontRefs(run2Path, 2);
        const run2Page3Fonts = await readPageFontRefs(run2Path, 3);
        const page1Ref = run2Page1Fonts.get('EVBOcr_astral');
        const page2Ref = run2Page2Fonts.get('EVBOcr_astral');
        const page3Ref = run2Page3Fonts.get('EVBOcr_astral');
        expect(page1Ref).toBeDefined();
        expect(page2Ref).toBe(page1Ref);
        expect(page3Ref).toBeDefined();
        expect(page3Ref).not.toBe(page1Ref);

        const expectedRun2 = ['A🙂Z', 'Z🙂A', 'A\u{10900}🙂Z'];
        expect((await extractTextWithPdfjs(run2Path)).map((page) => page.text.replace(/\s+/gu, ' ').trim())).toEqual(expectedRun2);
        if (pdftotext) {
            for (let pageNumber = 1; pageNumber <= 3; pageNumber += 1) {
                const defaultOut = await runPdftotextPage(pdftotext, run2Path, pageNumber);
                expect(defaultOut.stderr).toBe('');
                expect(defaultOut.stdout.replace(/\s+/gu, ' ').trim()).toBe(expectedRun2[pageNumber - 1]);
                const rawOut = await runPdftotextPage(pdftotext, run2Path, pageNumber, ['-raw']);
                expect(rawOut.stderr).toBe('');
                expect(rawOut.stdout.replace(/\s+/gu, ' ').trim()).toBe(expectedRun2[pageNumber - 1]);
            }
        }

        // Third independent append: replace page 1 with BMP-only text -> stale EVBOcr_astral alias removed,
        // while pages 2 and 3 keep their companion fonts and exact text intact.
        await applyOcrLayers(pageOps!, tempRoot, 'run3', run2Path, run3Path, [
            {pageNumber: 1, layer: lineLayer([{text: 'Plain', direction: 'ltr'}], 'ltr')},
        ]);
        const run3Bytes = await readFile(run3Path);
        expect(Buffer.compare(run3Bytes.subarray(0, run2Bytes.length), run2Bytes)).toBe(0);

        const run3Page1Fonts = await readPageFontRefs(run3Path, 1);
        expect([...run3Page1Fonts.keys()]).toEqual(['EVBOcr_f_0_0']);
        expect((await readPageFontRefs(run3Path, 2)).get('EVBOcr_astral')).toBe(page1Ref);
        expect((await readPageFontRefs(run3Path, 3)).get('EVBOcr_astral')).toBe(page3Ref);

        const expectedRun3 = ['Plain', 'Z🙂A', 'A\u{10900}🙂Z'];
        expect((await extractTextWithPdfjs(run3Path)).map((page) => page.text.replace(/\s+/gu, ' ').trim())).toEqual(expectedRun3);
        if (pdftotext) {
            for (let pageNumber = 1; pageNumber <= 3; pageNumber += 1) {
                const defaultOut = await runPdftotextPage(pdftotext, run3Path, pageNumber);
                expect(defaultOut.stderr).toBe('');
                expect(defaultOut.stdout.replace(/\s+/gu, ' ').trim()).toBe(expectedRun3[pageNumber - 1]);
            }
        }

        const pagesFile = join(tempRoot, 'run3-pages.txt');
        await writeFile(pagesFile, '1-3\n');
        const {stdout} = await runNativeToolCommand(
            pageOps!,
            ['ocr-text-visibility', '--input', run3Path, '--pages-file', pagesFile, '--with-evb-ocr-text'],
            {commandLabel: 'evb-pdf-page-ops(ocr-text-visibility)'},
        );
        const report = decodePdfOcrTextVisibilityReport(JSON.parse(stdout));
        expect(report.pages.map((page) => page.evbOcrLines?.map((line) => line.text).join('\n'))).toEqual(expectedRun3);
        expect(report.pages.every((page) => page.evbOcrLayer && !page.paintedText && !page.hiddenText)).toBe(true);
    });

    it('suppresses painted folios on non-square cropped 90-degree and 270-degree hybrid pages using bundled Poppler', async () => {
        const pageOps = resolveNativePageOpsPath();
        const {pdftotext} = getPdfNativeToolPaths();
        expect(pageOps).toBeTruthy();
        expect(pdftotext).toBeTruthy();

        tempRoot = await mkdtemp(join(tmpdir(), 'evb-rotated-hybrid-ocr-'));
        const pdfPath = join(tempRoot, 'cropped-rotated-hybrid.pdf');

        const doc = await PDFDocument.create();
        const font = await doc.embedFont(StandardFonts.Helvetica);
        // 1-bit monochrome scan XObject (120x200 pixels) drawn over ~70% of the 200x350 CropBox.
        const scanStream = doc.context.flateStream(new Uint8Array(Math.ceil(120 / 8) * 200), {
            Type: 'XObject',
            Subtype: 'Image',
            Width: 120,
            Height: 200,
            BitsPerComponent: 1,
            ColorSpace: 'DeviceGray',
        });
        const scanRef = doc.context.register(scanStream);

        for (const rotation of [90, 270] as const) {
            const page = doc.addPage([300, 500]);
            page.setCropBox(20, 30, 200, 350);
            page.setRotation(degrees(rotation));
            page.node.setFontDictionary(PDFName.of('F1'), font.ref);
            page.node.setXObject(PDFName.of('Im0'), scanRef);
            page.node.set(
                PDFName.of('Contents'),
                doc.context.register(doc.context.stream('q 160 0 0 280 40 50 cm /Im0 Do Q\nBT /F1 12 Tf 40 350 Td (88) Tj ET')),
            );
        }
        await writeFile(pdfPath, await doc.save());

        const selection = await selectOcrPagesForSupersession({
            sourcePdfPath: pdfPath,
            pages: [
                {pageNumber: 1, languages: ['eng']},
                {pageNumber: 2, languages: ['eng']},
            ],
            supersessionPolicy: 'missing-only',
            pdftotextBinary: pdftotext!,
            pdfPageOpsBinary: pageOps!,
            tempDir: tempRoot,
            log: () => undefined,
            signal: new AbortController().signal,
        });

        expect(selection.pages.map((page) => page.pageNumber)).toEqual([1, 2]);
        // Displayed 350x200 at 72 DPI:
        // - 90 deg: folio "88" renders at [317..329, 20..33]
        // - 270 deg: folio "88" renders at [21..33, 166..180]
        const filterPage = (pageIndex: number, folioBox: [number, number, number, number]) => {
            const layer: IOcrStructuredPageLayer = {
                rasterWidthPx: 350,
                rasterHeightPx: 200,
                blocks: [
                    {
                        lines: [
                            {
                                bbox: folioBox,
                                direction: 'ltr',
                                words: [{text: '88', bbox: folioBox, direction: 'ltr', spaceAfter: true}],
                            },
                            {
                                bbox: [120, 80, 220, 110],
                                direction: 'ltr',
                                words: [{text: 'Body', bbox: [120, 80, 220, 110], direction: 'ltr', spaceAfter: false}],
                            },
                        ],
                    },
                ],
            };
            return ocrPageLayerText(filterOcrLayerPaintedWords(layer, selection.pages[pageIndex]?.paintedTextBoxes));
        };

        expect(filterPage(0, [318, 20, 329, 33])).toBe('Body');
        expect(filterPage(1, [21, 167, 32, 180])).toBe('Body');
    });

    it('preserves painted folio suppression on repeat OCR even when the prior EVB layer directly overlaps the painted folio', async () => {
        const pageOps = resolveNativePageOpsPath();
        const {pdftotext} = getPdfNativeToolPaths();
        expect(pageOps).toBeTruthy();
        expect(pdftotext).toBeTruthy();

        tempRoot = await mkdtemp(join(tmpdir(), 'evb-repeat-overlap-hybrid-'));
        const basePdfPath = join(tempRoot, 'base-hybrid.pdf');
        const withPriorEvbPath = join(tempRoot, 'with-prior-evb.pdf');
        const repeatWrittenPath = join(tempRoot, 'repeat-written.pdf');

        const doc = await PDFDocument.create();
        const font = await doc.embedFont(StandardFonts.Helvetica);
        const scanStream = doc.context.flateStream(new Uint8Array(Math.ceil(120 / 8) * 200), {
            Type: 'XObject',
            Subtype: 'Image',
            Width: 120,
            Height: 200,
            BitsPerComponent: 1,
            ColorSpace: 'DeviceGray',
        });
        const scanRef = doc.context.register(scanStream);
        const page = doc.addPage([200, 400]);
        page.node.setFontDictionary(PDFName.of('F1'), font.ref);
        page.node.setXObject(PDFName.of('Im0'), scanRef);
        // Painted folio "88" at top-left (x=20..34, y_up=360..372 -> top-down y=28..40 on 200x400).
        page.node.set(
            PDFName.of('Contents'),
            doc.context.register(doc.context.stream('q 160 0 0 300 20 40 cm /Im0 Do Q\nBT /F1 12 Tf 20 360 Td (88) Tj ET')),
        );
        await writeFile(basePdfPath, await doc.save());

        // Write a prior EVB layer that ALSO contains "88" directly overlapping the painted "88".
        const overlappingLayer: IOcrStructuredPageLayer = {
            rasterWidthPx: 200,
            rasterHeightPx: 400,
            blocks: [
                {
                    lines: [
                        {
                            bbox: [20, 28, 34, 40],
                            direction: 'ltr',
                            words: [{text: '88', bbox: [20, 28, 34, 40], direction: 'ltr', spaceAfter: true}],
                        },
                        {
                            bbox: [40, 180, 140, 210],
                            direction: 'ltr',
                            words: [{text: 'Body', bbox: [40, 180, 140, 210], direction: 'ltr', spaceAfter: false}],
                        },
                    ],
                },
            ],
        };
        await applyOcrLayers(pageOps!, tempRoot, 'prior', basePdfPath, withPriorEvbPath, [{pageNumber: 1, layer: overlappingLayer}]);

        // Repeat OCR selection probes the EVB-stripped view so painted "88" survives despite overlapping prior EVB "88".
        const selection = await selectOcrPagesForSupersession({
            sourcePdfPath: withPriorEvbPath,
            pages: [{pageNumber: 1, languages: ['eng']}],
            supersessionPolicy: 'replace-all',
            pdftotextBinary: pdftotext!,
            pdfPageOpsBinary: pageOps!,
            tempDir: tempRoot,
            log: () => undefined,
            signal: new AbortController().signal,
        });
        expect(selection.pages).toHaveLength(1);
        const filteredLayer = filterOcrLayerPaintedWords(overlappingLayer, selection.pages[0]?.paintedTextBoxes);
        expect(ocrPageLayerText(filteredLayer)).toBe('Body');

        await applyOcrLayers(pageOps!, tempRoot, 'repeat', withPriorEvbPath, repeatWrittenPath, [{pageNumber: 1, layer: filteredLayer}]);
        const pdfjsText = (await extractTextWithPdfjs(repeatWrittenPath))[0]?.text ?? '';
        expect(pdfjsText.match(/\b88\b/gu)).toHaveLength(1);
        expect(pdfjsText).toContain('Body');
        const popplerText = (await runPdftotextPage(pdftotext!, repeatWrittenPath, 1)).stdout;
        expect(popplerText.match(/\b88\b/gu)).toHaveLength(1);
        expect(popplerText).toContain('Body');
    });

    it('keeps recognized body text on repeat OCR when painted folio, prior EVB OCR, and foreign hidden OCR coexist', async () => {
        const pageOps = resolveNativePageOpsPath();
        const {pdftotext} = getPdfNativeToolPaths();
        expect(pageOps).toBeTruthy();
        expect(pdftotext).toBeTruthy();

        tempRoot = await mkdtemp(join(tmpdir(), 'evb-repeat-three-layer-hybrid-'));
        const basePdfPath = join(tempRoot, 'three-layer-base.pdf');
        const withPriorEvbPath = join(tempRoot, 'three-layer-with-evb.pdf');
        const repeatWrittenPath = join(tempRoot, 'three-layer-repeat.pdf');

        const doc = await PDFDocument.create();
        const font = await doc.embedFont(StandardFonts.Helvetica);
        const scanStream = doc.context.flateStream(new Uint8Array(Math.ceil(120 / 8) * 200), {
            Type: 'XObject',
            Subtype: 'Image',
            Width: 120,
            Height: 200,
            BitsPerComponent: 1,
            ColorSpace: 'DeviceGray',
        });
        const scanRef = doc.context.register(scanStream);
        const page = doc.addPage([200, 400]);
        page.node.setFontDictionary(PDFName.of('F1'), font.ref);
        page.node.setXObject(PDFName.of('Im0'), scanRef);
        // Painted folio "88" PLUS a foreign hidden 3 Tr "Recognized body" in the scan body area.
        page.node.set(
            PDFName.of('Contents'),
            doc.context.register(
                doc.context.stream(
                    'q 160 0 0 300 20 40 cm /Im0 Do Q\nBT /F1 12 Tf 20 360 Td (88) Tj ET\nBT /F1 14 Tf 3 Tr 40 200 Td (Recognized body) Tj ET',
                ),
            ),
        );
        await writeFile(basePdfPath, await doc.save());

        // Append a prior EVB OCR stream directly (preserving the foreign hidden stream to mirror pre-existing 3-layer files).
        const priorEvbBytes = new Uint8Array(await readFile(basePdfPath));
        const priorDoc = await PDFDocument.load(priorEvbBytes);
        const priorPage = priorDoc.getPage(0);
        const evbStreamRef = priorDoc.context.register(
            priorDoc.context.stream(
                '% EVB_VIEWER_OCR_LAYER_BEGIN\nq\n1 0 0 1 0 0 cm\nBT\n3 Tr\n/F1 12 Tf\n1 0 0 1 20 360 Tm\n(88) Tj\nET\nQ\n% EVB_VIEWER_OCR_LAYER_END\n',
            ),
        );
        const existingContents = priorPage.node.get(PDFName.of('Contents'));
        priorPage.node.set(PDFName.of('Contents'), priorDoc.context.obj([existingContents!, evbStreamRef]));
        await writeFile(withPriorEvbPath, await priorDoc.save());

        const selection = await selectOcrPagesForSupersession({
            sourcePdfPath: withPriorEvbPath,
            pages: [{pageNumber: 1, languages: ['eng']}],
            supersessionPolicy: 'replace-all',
            pdftotextBinary: pdftotext!,
            pdfPageOpsBinary: pageOps!,
            tempDir: tempRoot,
            log: () => undefined,
            signal: new AbortController().signal,
        });
        expect(selection.pages).toHaveLength(1);

        const newLayer: IOcrStructuredPageLayer = {
            rasterWidthPx: 200,
            rasterHeightPx: 400,
            blocks: [
                {
                    lines: [
                        {
                            bbox: [20, 28, 34, 40],
                            direction: 'ltr',
                            words: [{text: '88', bbox: [20, 28, 34, 40], direction: 'ltr', spaceAfter: true}],
                        },
                        {
                            bbox: [40, 186, 150, 204],
                            direction: 'ltr',
                            words: [
                                {text: 'Recognized', bbox: [40, 186, 110, 204], direction: 'ltr', spaceAfter: true},
                                {text: 'body', bbox: [115, 186, 150, 204], direction: 'ltr', spaceAfter: true},
                            ],
                        },
                        {
                            bbox: [40, 240, 100, 258],
                            direction: 'ltr',
                            words: [{text: 'Other', bbox: [40, 240, 100, 258], direction: 'ltr', spaceAfter: false}],
                        },
                    ],
                },
            ],
        };
        const filtered = filterOcrLayerPaintedWords(newLayer, selection.pages[0]?.paintedTextBoxes);
        expect(ocrPageLayerText(filtered)).toBe('Recognized body\nOther');

        await applyOcrLayers(pageOps!, tempRoot, 'three-layer-repeat', withPriorEvbPath, repeatWrittenPath, [
            {pageNumber: 1, layer: filtered},
        ]);
        const popplerText = (await runPdftotextPage(pdftotext!, repeatWrittenPath, 1)).stdout;
        expect(popplerText.match(/\b88\b/gu)).toHaveLength(1);
        expect(popplerText).toContain('Recognized body');
        expect(popplerText).toContain('Other');
        const pdfjsText = (await extractTextWithPdfjs(repeatWrittenPath))[0]?.text ?? '';
        expect(pdfjsText.match(/\b88\b/gu)).toHaveLength(1);
        expect(pdfjsText).toContain('Recognized body');
        expect(pdfjsText).toContain('Other');
    });
});
