import {expect, it, onTestFinished} from 'vitest';
import {analyzeBrowserOcrPageLayout} from '@app/platform/browser-api/browserScanCleanupWasm';
import {BROWSER_SCAN_CLEANUP_WASM_PATH} from '@app/platform/browser/browserToolWasmPaths';
import {decodeOcrLayoutRoleGrid, OCR_PAGE_LAYOUT_GRID_CHANNELS} from '@contracts/ocrPageLayout';
import type {IOcrStructuredPageLayer} from '@contracts/ocrStructuredPageLayer';
import {applyPageLayoutToStructuredLayer} from '@ocr-core/applyPageLayout';
import {encodePnm} from '@ocr-core/ppmRaster';
import {loadStagedWasmFixture} from '../stagedWasmFixture';
import {installBrowserWasmHostShim} from './browserWasmHostShim';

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
                        words: [{text: 'RightCol', bbox: [266, 120, 444, 140], direction: 'ltr', spaceAfter: true}],
                    },
                ],
            },
            {
                lines: [
                    {
                        bbox: [36, 120, 214, 140],
                        direction: 'ltr',
                        words: [{text: 'LeftCol', bbox: [36, 120, 214, 140], direction: 'ltr', spaceAfter: false}],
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
