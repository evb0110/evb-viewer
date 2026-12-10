import {execFileSync} from 'node:child_process';
import {mkdtemp, readFile, rm, writeFile} from 'node:fs/promises';
import {tmpdir} from 'node:os';
import {join} from 'node:path';
import {pathToFileURL} from 'node:url';
import {createCanvas, GlobalFonts} from '@napi-rs/canvas';
import {afterAll, beforeAll, describe, expect, it, vi} from 'vitest';
import {DEFAULT_OCR_RECOGNITION_OPTIONS} from '@contracts/electronApiOcr';
import {encodeOcrStructuredPageLayer} from '@contracts/ocrStructuredPageLayer';
import {selectOcrPagesForSupersession} from '@electron/features/ocr/pipeline/selectOcrPagesForSupersession';
import {prepareOcrPageRaster} from '@electron/features/ocr/pipeline/tryPreprocessOcrImage';
import {writeSearchablePdf} from '@electron/features/ocr/pipeline/writeSearchablePdf';
import {
    extractPdfjsAppendedPageTextBoxes as extractPdfjsAppendedPageTextBoxesInWorker,
    probePdfjsOcrPageBatchInWorker,
} from '@electron/features/search/pdfjsPageTexts';
import * as search from '@electron/features/search/public';
import {getBundledPdfjsSnapshot} from '@electron/pdf/pdfjsAssets';
import {shutdownPdfPageOpsWorkers} from '@electron/native-tools/pdfPageOpsWorkerClient';
import {createTesseractEngine, type TTesseractModuleFactory} from '@ocr-core/tesseractEngine';
import {recognizeOcrPages} from '@ocr-core/recognizeOcrPages';
import {resolveOcrExtractionDpi} from '@ocr-core/ocrRenderDpi';
import {assertOcrPdfSemanticOutput} from '@tests/e2e/electron/helpers/electronApiHelpers';
import {createScannedTextFixturePdf} from '@tests/e2e/electron/helpers/fixtures';
import {resolveExternalPdfOracle} from '@tests/helpers/externalPdfOracle';
import {readHybridScannedFolioWordCounts, writeHybridScannedFolioFixturePdf} from '@tests/helpers/ocrOutputFixtures';
import {installPageOpsQpdfTestLane} from '@tests/helpers/pageOpsQpdfTestLane';
import {installScanCleanupTestLane} from '@tests/helpers/scanCleanupTestLane';
import {loadStagedWasmFixture, resolvePinnedWasmGlue} from '../stagedWasmFixture';

const SCANNED_TEXT = 'Harbor lantern signal';
const SCANNED_FONT = '60px EvbOcrJourneySans';
let root: string;
let scanPath: string;

const readModel = (code: string) => readFile(join('resources/tesseract/tessdata', `${code}.traineddata`));
const recognize = createTesseractEngine({
    loadEngine: async () => {
        const {default: factory} = (await import(pathToFileURL(resolvePinnedWasmGlue('public/wasm/evb-tesseract.mjs')).href)) as {
            default: TTesseractModuleFactory;
        };
        const {module} = loadStagedWasmFixture('public/wasm/evb-tesseract.wasm');
        return {factory, module};
    },
    loadModel: readModel,
});

let uninstallPageOpsQpdfLane: (() => void) | null = null;
let uninstallScanCleanupLane: (() => Promise<void>) | null = null;

beforeAll(async () => {
    uninstallPageOpsQpdfLane = installPageOpsQpdfTestLane();
    uninstallScanCleanupLane = installScanCleanupTestLane();
    expect(GlobalFonts.registerFromPath('scripts/fixtures/ocr-language-fonts/NotoSans-Regular.ttf', 'EvbOcrJourneySans')).toBeTruthy();
    root = await mkdtemp(join(tmpdir(), 'evb-ocr-output-'));
    // Run the desktop PDF.js probe in-process so this contract needs no built Electron worker.
    vi.spyOn(search, 'probePdfjsOcrPageBatches').mockImplementation(async ({pdfPath, batches, maxOutputBytes, signal}) => {
        const results = new Map();
        for (const batch of batches) {
            const {entries, warnings} = await probePdfjsOcrPageBatchInWorker({
                ...batch,
                pdfPath,
                pdfjsAssetRoot: getBundledPdfjsSnapshot().assetRoot,
                maxOutputBytes,
                ...(signal === undefined ? {} : {signal}),
            });
            expect(warnings).toEqual([]);
            for (const [pageNumber, result] of entries) {
                results.set(pageNumber, result);
            }
        }
        return results;
    });
    vi.spyOn(search, 'extractPdfjsAppendedPageTextBoxes').mockImplementation(async ({pdfPath, increment, pageNumbers, signal}) =>
        extractPdfjsAppendedPageTextBoxesInWorker({
            pdfPath,
            pdfjsAssetRoot: getBundledPdfjsSnapshot().assetRoot,
            increment,
            pageNumbers,
            ...(signal === undefined ? {} : {signal}),
        }),
    );
});

afterAll(async () => {
    vi.restoreAllMocks();
    await shutdownPdfPageOpsWorkers();
    await uninstallScanCleanupLane?.();
    uninstallScanCleanupLane = null;
    uninstallPageOpsQpdfLane?.();
    uninstallPageOpsQpdfLane = null;
    await rm(root, {recursive: true, force: true});
    if (scanPath) {
        await rm(scanPath, {force: true});
        scanPath = '';
    }
});

async function writeRecognizedPdf(input: string, sourceDpi: ReadonlyMap<number, number>, sessionId: string) {
    const {path: pdfPageOpsBinary} = loadStagedWasmFixture('public/wasm/evb-pdf-page-ops.wasm');
    const signal = new AbortController().signal;
    const requestedPages = [...sourceDpi.keys()].map((pageNumber) => ({pageNumber, languages: ['eng']}));
    const log = () => undefined;
    const selected = await selectOcrPagesForSupersession({
        sourcePdfPath: input,
        pages: requestedPages,
        supersessionPolicy: 'replace-all',
        pdfPageOpsBinary,
        log,
        signal,
    });
    expect(selected.warnings).toEqual([]);
    const layers: Array<{pageNumber: number; layerPath: string}> = [];
    const poppler = resolveExternalPdfOracle('pdftoppm');
    const results = await recognizeOcrPages({
        pages: selected.pages,
        extractionDpi: resolveOcrExtractionDpi(Math.max(...sourceDpi.values())),
        sourceDpiByPage: sourceDpi,
        options: DEFAULT_OCR_RECOGNITION_OPTIONS,
        lanes: 1,
        signal,
        readModel,
        runEngine: recognize,
        prepareEarlyPrintModels: async () => {},
        renderPage: async (pageNumber, dpi) => {
            // These upright, full-box fixtures use Poppler's same crop box and
            // RGB output at the embedded scan resolution.
            const prefix = join(root, `${sessionId}-${pageNumber}`);
            const page = String(pageNumber);
            execFileSync(poppler, ['-r', String(dpi), '-f', page, '-l', page, '-cropbox', '-singlefile', input, prefix]);
            return prepareOcrPageRaster({renderedPath: `${prefix}.ppm`, pageNumber, dpi, cleanupMode: undefined, log, signal});
        },
        acceptPage: async ({pageNumber, layer}) => {
            const layerPath = join(root, `${sessionId}-${pageNumber}.layer.json`);
            await writeFile(layerPath, encodeOcrStructuredPageLayer(layer));
            layers.push({pageNumber, layerPath});
        },
    });
    expect(results.errors.items).toEqual([]);
    return writeSearchablePdf({
        pdfPageOpsBinary,
        sourcePdfPath: input,
        pages: (async function* () {
            yield* layers;
        })(),
        tempDir: root,
        sessionId,
        signal,
    });
}

describe('scanned text OCR assembly', () => {
    let output: string;

    beforeAll(async () => {
        scanPath = await createScannedTextFixturePdf(`ocr-output-${process.pid}.pdf`, SCANNED_TEXT, SCANNED_FONT);
        output = await writeRecognizedPdf(scanPath, new Map([[1, 144]]), 'scan');
    });

    it('assembles the full scanned phrase as searchable text', async () => {
        expect(await assertOcrPdfSemanticOutput(output, SCANNED_TEXT)).toContain('lantern');
    });

    it('writes every scanned word with its horizontal ink box and uniform line vertical band within two points', async () => {
        const bbox = execFileSync(resolveExternalPdfOracle('pdftotext'), ['-bbox', output, '-'], {encoding: 'utf8'});
        const boxes = Array.from(bbox.matchAll(/<word ([^>]+)>(.*?)<\/word>/gu));
        expect(boxes.map((match) => match[2])).toEqual(SCANNED_TEXT.split(' '));
        const context = createCanvas(1200, 500).getContext('2d');
        context.font = SCANNED_FONT;
        const words = SCANNED_TEXT.split(' ');
        const wordMetrics = words.map((word) => context.measureText(word));
        const expectedLineYMin = Math.min(...wordMetrics.map((metrics) => (270 - metrics.actualBoundingBoxAscent) / 2));
        const expectedLineYMax = 270 / 2;
        let scanX = 60;
        const actualYBounds: Array<[number, number]> = [];
        for (const [index, word] of words.entries()) {
            const metrics = wordMetrics[index]!;
            const expected = [
                (scanX - metrics.actualBoundingBoxLeft) / 2,
                expectedLineYMin,
                (scanX + metrics.actualBoundingBoxRight) / 2,
                expectedLineYMax,
            ];
            const actualValues: number[] = [];
            for (const [coordinate, key] of ['xMin', 'yMin', 'xMax', 'yMax'].entries()) {
                const actual = Number(new RegExp(`${key}="([^"]+)"`, 'u').exec(boxes[index]![1]!)?.[1]);
                actualValues.push(actual);
                expect(Math.abs(actual - expected[coordinate]!), `${word} ${key}`).toBeLessThan(2);
            }
            actualYBounds.push([actualValues[1]!, actualValues[3]!]);
            scanX += context.measureText(`${word} `).width;
        }
        // All words on the same upright line must share one uniform vertical selection band.
        for (const [yMin, yMax] of actualYBounds.slice(1)) {
            expect(Math.abs(yMin - actualYBounds[0]![0]!)).toBeLessThan(0.05);
            expect(Math.abs(yMax - actualYBounds[0]![1]!)).toBeLessThan(0.05);
        }
    });
});

describe('hybrid OCR assembly', () => {
    let initial: string;
    const sourceDpi = new Map([
        [1, 300],
        [2, 196],
        [3, 203],
    ]);
    const assertExpectedCounts = async (pdf: string) => {
        const {counts, pages} = await readHybridScannedFolioWordCounts(pdf);
        expect(counts, JSON.stringify(pages)).toEqual({
            nativePageKeptOnce: 1,
            folioScanBodyRecognized: 1,
            folioNumberNotDuplicated: 1,
            footnoteScanBodyRecognized: 1,
            footnoteNumberNotDuplicated: 1,
            footnoteTextNotDuplicated: 1,
        });
    };
    beforeAll(async () => {
        const input = await writeHybridScannedFolioFixturePdf(join(root, 'hybrid.pdf'));
        initial = await writeRecognizedPdf(input, sourceDpi, 'initial');
    });

    it('preserves painted folios and footnotes once on the first OCR output', async () => {
        await assertExpectedCounts(initial);
    });

    it('preserves painted folios and footnotes once on the repeated OCR output', async () => {
        const repeated = await writeRecognizedPdf(initial, sourceDpi, 'repeated');
        await assertExpectedCounts(repeated);
    });
});
