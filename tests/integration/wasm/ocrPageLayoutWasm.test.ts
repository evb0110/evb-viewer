import { expect, it, onTestFinished } from 'vitest';
import {
    analyzeBrowserOcrPageLayout,
    analyzeBrowserOcrTableGrid,
    detectBrowserOcrOrientation,
} from '@app/platform/browser-api/browserScanCleanupWasm';
import { BROWSER_SCAN_CLEANUP_WASM_PATH } from '@app/platform/browser/browserToolWasmPaths';
import { decodeOcrLayoutRoleGrid, OCR_ORIENTATION_HAS_TEXT_THRESHOLD, OCR_PAGE_LAYOUT_GRID_CHANNELS } from '@contracts/ocrPageLayout';
import type { IOcrStructuredPageLayer } from '@contracts/ocrStructuredPageLayer';
import { applyPageLayoutToStructuredLayer } from '@ocr-core/applyPageLayout';
import { applyTableGridsToStructuredLayer } from '@ocr-core/applyTableGrid';
import { encodePnm } from '@ocr-core/ppmRaster';
import { loadStagedWasmFixture } from '../stagedWasmFixture';
import { installBrowserWasmHostShim } from './browserWasmHostShim';

function makeTwoColumnPagePnm(channels: 1 | 3) {
    const width = 480;
    const height = 640;
    const pixels = new Uint8Array(width * height * channels).fill(245);
    const fillRect = (x1: number, y1: number, x2: number, y2: number, val: number) => {
        for (let y = y1; y < y2; y += 1) {
            for (let x = x1; x < x2; x += 1) {
                const idx = (y * width + x) * channels;
                for (let c = 0; c < channels; c += 1) {
                    pixels[idx + c] = val;
                }
            }
        }
    };
    // Centered title bar at top
    fillRect(140, 48, 340, 68, 25);
    // Two distinct text columns below
    for (let y = 110; y < 560; y += 18) {
        fillRect(36, y, 214, y + 6, 30);
        fillRect(266, y, 444, y + 6, 30);
    }
    return encodePnm(width, height, channels, pixels);
}

it('runs PageLayoutNet via evb-scan-cleanup WASM op 6 on P5/P6 rasters and structures OCR blocks', async () => {
    loadStagedWasmFixture('public/wasm/evb-scan-cleanup.wasm');
    const browser = installBrowserWasmHostShim(() => '.', [BROWSER_SCAN_CLEANUP_WASM_PATH]);
    onTestFinished(() => browser.dispose());

    const pgmOutcome = await analyzeBrowserOcrPageLayout(makeTwoColumnPagePnm(1), 0);
    if (pgmOutcome.status !== 'succeeded') {
        throw new Error(`${pgmOutcome.error.code}: ${pgmOutcome.error.message}`);
    }

    const ppmOutcome = await analyzeBrowserOcrPageLayout(makeTwoColumnPagePnm(3), 0);
    expect(ppmOutcome.status).toBe('succeeded');
    if (ppmOutcome.status !== 'succeeded') {
        throw new Error(ppmOutcome.error.message);
    }

    // Zero-copy P5 PGM and P6 PPM fast paths produce byte-identical layout outputs.
    expect(ppmOutcome.result).toEqual(pgmOutcome.result);

    const analysis = pgmOutcome.result;
    const grid = decodeOcrLayoutRoleGrid(analysis);
    expect(grid).not.toBeNull();
    expect(grid!.byteLength).toBe(analysis.gridWidth * analysis.gridHeight * OCR_PAGE_LAYOUT_GRID_CHANNELS);

    const layer: IOcrStructuredPageLayer = {
        rasterWidthPx: 480,
        rasterHeightPx: 640,
        blocks: [
            {
                lines: [
                    {
                        bbox: [266, 120, 444, 140],
                        direction: 'ltr',
                        words: [{ text: 'RightCol', bbox: [266, 120, 444, 140], direction: 'ltr', spaceAfter: true }],
                    },
                ],
            },
            {
                lines: [
                    {
                        bbox: [36, 120, 214, 140],
                        direction: 'ltr',
                        words: [{ text: 'LeftCol', bbox: [36, 120, 214, 140], direction: 'ltr', spaceAfter: false }],
                    },
                ],
            },
        ],
    };

    const structured = applyPageLayoutToStructuredLayer(layer, analysis);
    expect(structured.blocks).toHaveLength(2);
    expect(structured.blocks.flatMap((b) => b.lines.flatMap((l) => l.words.map((w) => w.text))).sort()).toEqual(['LeftCol', 'RightCol']);
    expect(structured.blocks.at(-1)?.lines.at(-1)?.words.at(-1)?.spaceAfter).toBe(false);
});

it('runs TableGridNet via evb-scan-cleanup WASM op 7 and assigns spanned table cells', async () => {
    loadStagedWasmFixture('public/wasm/evb-scan-cleanup.wasm');
    const browser = installBrowserWasmHostShim(() => '.', [BROWSER_SCAN_CLEANUP_WASM_PATH]);
    onTestFinished(() => browser.dispose());

    const w = 400;
    const h = 400;
    const pixels = new Uint8Array(w * h).fill(242);
    for (let y = 0; y < h; y += 1) {
        for (let x = 0; x < w; x += 1) {
            const onH = [100, 200, 300].some((ry) => Math.abs(y - ry) <= 1 && x >= 20 && x <= 380);
            const onV = [133, 266].some((cx) => Math.abs(x - cx) <= 1 && y >= 100 && y <= 380);
            if (onH || onV) {
                pixels[y * w + x] = 20;
            }
        }
    }
    const pgm = encodePnm(w, h, 1, pixels);
    const outcome = await analyzeBrowserOcrTableGrid(pgm, [0, 0, 1, 1], [{ bbox: [0.1, 0.05, 0.6, 0.18] }], 0);
    if (outcome.status !== 'succeeded') {
        throw new Error(`${outcome.error.code}: ${outcome.error.message}`);
    }
    const grid = outcome.result;
    expect(grid.rows).toBeGreaterThanOrEqual(3);
    expect(grid.cols).toBeGreaterThanOrEqual(2);
    expect(grid.cells.some((cell) => cell.row === 0 && cell.colSpan >= 2)).toBe(true);

    const layer: IOcrStructuredPageLayer = {
        rasterWidthPx: w,
        rasterHeightPx: h,
        blocks: [
            {
                role: 'table',
                lines: [
                    {
                        bbox: [40, 20, 240, 72],
                        direction: 'ltr',
                        words: [{ text: 'SpanTitle', bbox: [40, 20, 240, 72], direction: 'ltr', spaceAfter: true }],
                    },
                    {
                        bbox: [30, 130, 360, 170],
                        direction: 'ltr',
                        words: [
                            { text: 'CellA', bbox: [30, 130, 110, 170], direction: 'ltr', spaceAfter: true },
                            { text: 'CellB', bbox: [160, 130, 240, 170], direction: 'ltr', spaceAfter: false },
                        ],
                    },
                ],
            },
        ],
    };
    const assigned = applyTableGridsToStructuredLayer(layer, [{ tableId: 1, tableBbox: [0, 0, 1, 1], grid }]);
    expect(assigned.blocks.some((b) => b.tableCell?.row === 0 && (b.tableCell.colSpan ?? 1) >= 2)).toBe(true);
    expect(assigned.blocks.flatMap((b) => b.lines.flatMap((l) => l.words.map((word) => word.text))).sort()).toEqual([
        'CellA',
        'CellB',
        'SpanTitle',
    ]);
});

it('runs OrientationNet via evb-scan-cleanup WASM op 8 on P5/P6 rasters and abstains on blank pages', async () => {
    loadStagedWasmFixture('public/wasm/evb-scan-cleanup.wasm');
    const browser = installBrowserWasmHostShim(() => '.', [BROWSER_SCAN_CLEANUP_WASM_PATH]);
    onTestFinished(() => browser.dispose());

    // Blank white page abstains immediately via contrast guard.
    const blankPgm = encodePnm(320, 480, 1, new Uint8Array(320 * 480).fill(245));
    const blankOutcome = await detectBrowserOcrOrientation(blankPgm, 0);
    if (blankOutcome.status !== 'succeeded') {
        throw new Error(`${blankOutcome.error.code}: ${blankOutcome.error.message}`);
    }
    expect(blankOutcome.result.detectedDegrees).toBe(0);
    expect(blankOutcome.result.hasText).toBeLessThan(OCR_ORIENTATION_HAS_TEXT_THRESHOLD);

    // P5 and P6 representations of the same page produce identical orientation probabilities.
    const pgmOutcome = await detectBrowserOcrOrientation(makeTwoColumnPagePnm(1), 0);
    const ppmOutcome = await detectBrowserOcrOrientation(makeTwoColumnPagePnm(3), 0);
    if (pgmOutcome.status !== 'succeeded' || ppmOutcome.status !== 'succeeded') {
        throw new Error('Orientation detection failed on synthetic two-column PNM');
    }
    expect(ppmOutcome.result).toEqual(pgmOutcome.result);
    expect([0, 90, 180, 270]).toContain(pgmOutcome.result.detectedDegrees);
    expect(pgmOutcome.result.probabilities.reduce((a, b) => a + b, 0)).toBeCloseTo(1, 4);
});

it('fuses PageLayoutNet into render-page identically to standalone op 6 on upright pages', async () => {
    const { createOcrScanCleanupOptions } = await import('@contracts/scan-cleanup/ocrPreprocessing');
    const { renderBrowserScanCleanupPage } = await import('@app/platform/browser-api/browserScanCleanupWasm');

    loadStagedWasmFixture('public/wasm/evb-scan-cleanup.wasm');
    const browser = installBrowserWasmHostShim(() => '.', [BROWSER_SCAN_CLEANUP_WASM_PATH]);
    onTestFinished(() => browser.dispose());

    const inputPpm = makeTwoColumnPagePnm(3);
    const renderOutcome = await renderBrowserScanCleanupPage({
        input: inputPpm,
        planes: 'raw',
        page: {
            options: createOcrScanCleanupOptions('polarity-only', 300),
            sourcePageIndex: 0,
            canvasScope: 'page',
            renderMode: 'preview',
            detectOrientation: true,
            analyzeLayout: true,
        },
    });
    if (renderOutcome.status !== 'succeeded') {
        throw new Error(`${renderOutcome.error.code}: ${renderOutcome.error.message}`);
    }
    const renderResult = renderOutcome.result;
    expect(renderResult.orientation).toBeDefined();
    expect(renderResult.layoutAnalysis).toBeDefined();

    const composite = renderResult.outputs[0]!.planes[0]!;
    const channels = composite.kind === 'gray8' ? 1 : 3;
    const compositePnm = encodePnm(composite.width, composite.height, channels, composite.data);
    const standaloneOutcome = await analyzeBrowserOcrPageLayout(compositePnm, 0);
    if (standaloneOutcome.status !== 'succeeded') {
        throw new Error(`${standaloneOutcome.error.code}: ${standaloneOutcome.error.message}`);
    }
    expect(renderResult.layoutAnalysis).toEqual(standaloneOutcome.result);
});
