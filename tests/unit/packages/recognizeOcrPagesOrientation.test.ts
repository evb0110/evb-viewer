import { describe, expect, it, vi } from 'vitest';
import {
    OCR_ORIENTATION_CONFIDENCE_THRESHOLD,
    OCR_ORIENTATION_HAS_TEXT_THRESHOLD,
    type IOcrOrientationPrediction,
} from '@contracts/ocrPageLayout';
import type { IOcrRecognizedPage } from '@ocr-core/recognizeOcrPages';
import { recognizeOcrPages } from '@ocr-core/recognizeOcrPages';

function makeHocr(word: string, bbox: readonly [number, number, number, number], conf = 95) {
    const [x1, y1, x2, y2] = bbox;
    return new TextEncoder().encode(`<!DOCTYPE html><html><body>
<div class="ocr_page" title="bbox 0 0 2000 2000">
  <div class="ocr_carea" title="bbox ${x1} ${y1} ${x2} ${y2}">
    <p class="ocr_par" title="bbox ${x1} ${y1} ${x2} ${y2}">
      <span class="ocr_line" title="bbox ${x1} ${y1} ${x2} ${y2}; baseline 0 -4">
        <span class="ocrx_word" title="bbox ${x1} ${y1} ${x2} ${y2}; x_wconf ${conf}">${word}</span>
      </span>
    </p>
  </div>
</div></body></html>`);
}

describe('recognizeOcrPages orientation detection & rotation', () => {
    it('rotates a confidently detected 90-degree page, composes preprocessInverse, and releases both rasters', async () => {
        const accepted: IOcrRecognizedPage[] = [];
        const releasedRendered = vi.fn();
        const releasedRotated = vi.fn();
        const rotateSpy = vi.fn(async (_pageNumber: number, _raster: unknown, clockwiseDegrees: 90 | 180 | 270) => {
            expect(clockwiseDegrees).toBe(270);
            return { image: 'rotated-pnm', width: 1500, height: 1000, release: releasedRotated };
        });
        const seenImages: string[] = [];

        const result = await recognizeOcrPages<string>({
            pages: [{ pageNumber: 1, languages: ['eng'] }],
            extractionDpi: 300,
            sourceDpiByPage: new Map(),
            options: {},
            lanes: 1,
            signal: new AbortController().signal,
            renderPage: async () => ({
                image: 'rendered-pnm',
                width: 1000,
                height: 1500,
                preprocessInverse: [1, 0, 0, 1, 5, -3],
            }),
            releaseRaster: releasedRendered,
            detectOrientation: async (): Promise<IOcrOrientationPrediction> => ({
                detectedDegrees: 90,
                confidence: 0.99,
                hasText: 0.92,
                probabilities: [0.005, 0.99, 0.002, 0.003],
            }),
            rotateRaster: rotateSpy,
            runEngine: async (request) => {
                seenImages.push(request.image);
                return { passes: [{ stderr: '', outputs: [makeHocr('UprightRecognizedText', [100, 200, 300, 240], 95)] }] };
            },
            prepareEarlyPrintModels: async () => undefined,
            readModel: async () => new Uint8Array(),
            acceptPage: async (page) => {
                accepted.push(page);
            },
        });

        expect(result.errors.items).toEqual([]);
        expect(rotateSpy).toHaveBeenCalledTimes(1);
        expect(seenImages).toEqual(['rotated-pnm']);
        expect(releasedRotated).toHaveBeenCalledTimes(1);
        expect(releasedRendered).toHaveBeenCalledTimes(1);
        expect(accepted).toHaveLength(1);
        const layer = accepted[0]!.layer;
        expect(layer.rasterWidthPx).toBe(1500);
        expect(layer.rasterHeightPx).toBe(1000);
        expect(layer.renderedWidthPx).toBe(1000);
        expect(layer.renderedHeightPx).toBe(1500);
        // outer [1, 0, 0, 1, 5, -3] composed with inv_90 [0, 1, -1, 0, 1000, 0] => [0, 1, -1, 0, 1005, -3]
        expect(layer.preprocessInverse).toEqual([0, 1, -1, 0, 1005, -3]);
    });

    it.each([
        {
            label: 'low confidence below calibrated gate',
            prediction: {
                detectedDegrees: 180 as const,
                confidence: OCR_ORIENTATION_CONFIDENCE_THRESHOLD - 0.01,
                hasText: 0.99,
                probabilities: [0.06, 0, 0.94, 0] as [number, number, number, number],
            },
        },
        {
            label: 'low readable-text confidence (blank/plate page)',
            prediction: {
                detectedDegrees: 270 as const,
                confidence: 0.99,
                hasText: OCR_ORIENTATION_HAS_TEXT_THRESHOLD - 0.01,
                probabilities: [0.01, 0, 0, 0.99] as [number, number, number, number],
            },
        },
        {
            label: 'already upright (0 degrees)',
            prediction: {
                detectedDegrees: 0 as const,
                confidence: 0.99,
                hasText: 0.99,
                probabilities: [0.99, 0.005, 0.003, 0.002] as [number, number, number, number],
            },
        },
    ])('abstains from rotating when $label', async ({ prediction }) => {
        const rotateSpy = vi.fn();
        const accepted: IOcrRecognizedPage[] = [];

        await recognizeOcrPages<string>({
            pages: [{ pageNumber: 1, languages: ['eng'] }],
            extractionDpi: 300,
            sourceDpiByPage: new Map(),
            options: {},
            lanes: 1,
            signal: new AbortController().signal,
            renderPage: async () => ({ image: 'rendered-pnm', width: 1000, height: 1500 }),
            detectOrientation: async () => prediction,
            rotateRaster: rotateSpy,
            runEngine: async () => ({ passes: [{ stderr: '', outputs: [makeHocr('Keep', [100, 200, 300, 240])] }] }),
            prepareEarlyPrintModels: async () => undefined,
            readModel: async () => new Uint8Array(),
            acceptPage: async (page) => {
                accepted.push(page);
            },
        });

        expect(rotateSpy).not.toHaveBeenCalled();
        expect(accepted[0]!.layer.rasterWidthPx).toBe(1000);
        expect(accepted[0]!.layer.rasterHeightPx).toBe(1500);
        expect(accepted[0]!.layer.renderedWidthPx).toBeUndefined();
        expect(accepted[0]!.layer.preprocessInverse).toBeUndefined();
    });

    it('reverts a false-positive rotation when unrotated OCR reads higher-confidence text', async () => {
        const accepted: IOcrRecognizedPage[] = [];
        const releasedRotated = vi.fn();
        const seenImages: string[] = [];

        await recognizeOcrPages<string>({
            pages: [{ pageNumber: 1, languages: ['eng'] }],
            extractionDpi: 300,
            sourceDpiByPage: new Map(),
            options: {},
            lanes: 1,
            signal: new AbortController().signal,
            renderPage: async () => ({ image: 'rendered-pnm', width: 1000, height: 1500 }),
            detectOrientation: async (): Promise<IOcrOrientationPrediction> => ({
                detectedDegrees: 180,
                confidence: 0.98,
                hasText: 0.95,
                probabilities: [0.01, 0.005, 0.98, 0.005],
            }),
            rotateRaster: async () => ({ image: 'rotated-pnm', width: 1000, height: 1500, release: releasedRotated }),
            runEngine: async (request) => {
                seenImages.push(request.image);
                if (request.image === 'rotated-pnm') {
                    return { passes: [{ stderr: '', outputs: [makeHocr('61|oul|abed|joqgieh', [100, 200, 300, 240], 38)] }] };
                }
                return { passes: [{ stderr: '', outputs: [makeHocr('harborlanternsignal', [100, 200, 300, 240], 95)] }] };
            },
            prepareEarlyPrintModels: async () => undefined,
            readModel: async () => new Uint8Array(),
            acceptPage: async (page) => {
                accepted.push(page);
            },
        });

        expect(seenImages).toEqual(['rotated-pnm', 'rendered-pnm']);
        expect(releasedRotated).toHaveBeenCalledTimes(1);
        expect(accepted[0]!.layer.renderedWidthPx).toBeUndefined();
        expect(accepted[0]!.layer.preprocessInverse).toBeUndefined();
        expect(accepted[0]!.layer.blocks[0]!.lines[0]!.words[0]!.text).toBe('harborlanternsignal');
    });

    it('keeps a genuine degraded-scan rotation when rotated OCR clearly beats unrotated OCR', async () => {
        const accepted: IOcrRecognizedPage[] = [];
        const seenImages: string[] = [];

        await recognizeOcrPages<string>({
            pages: [{ pageNumber: 1, languages: ['eng'] }],
            extractionDpi: 300,
            sourceDpiByPage: new Map(),
            options: {},
            lanes: 1,
            signal: new AbortController().signal,
            renderPage: async () => ({ image: 'rendered-pnm', width: 1000, height: 1500 }),
            detectOrientation: async (): Promise<IOcrOrientationPrediction> => ({
                detectedDegrees: 270,
                confidence: 0.97,
                hasText: 0.9,
                probabilities: [0.01, 0.01, 0.01, 0.97],
            }),
            rotateRaster: async () => ({ image: 'rotated-pnm', width: 1500, height: 1000 }),
            runEngine: async (request) => {
                seenImages.push(request.image);
                if (request.image === 'rotated-pnm') {
                    return { passes: [{ stderr: '', outputs: [makeHocr('HistoricalTextLine', [100, 200, 300, 240], 68)] }] };
                }
                return { passes: [{ stderr: '', outputs: [makeHocr('l|x', [100, 200, 300, 240], 24)] }] };
            },
            prepareEarlyPrintModels: async () => undefined,
            readModel: async () => new Uint8Array(),
            acceptPage: async (page) => {
                accepted.push(page);
            },
        });

        expect(seenImages).toEqual(['rotated-pnm', 'rendered-pnm']);
        expect(accepted[0]!.layer.rasterWidthPx).toBe(1500);
        expect(accepted[0]!.layer.renderedWidthPx).toBe(1000);
        expect(accepted[0]!.layer.blocks[0]!.lines[0]!.words[0]!.text).toBe('HistoricalTextLine');
    });

    it('uses fused orientation on first render, skips standalone detectOrientation, and disables it on upsample re-render', async () => {
        const accepted: IOcrRecognizedPage[] = [];
        const renderOptionsSeen: Array<{ dpi: number; detectOrientation?: boolean }> = [];
        const detectSpy = vi.fn();
        const rotateSpy = vi.fn(async (_pageNumber: number, _raster: unknown, clockwiseDegrees: 90 | 180 | 270) => {
            expect(clockwiseDegrees).toBe(270);
            return { image: 'rotated-pnm', width: 1500, height: 1000 };
        });
        let engineCall = 0;

        const result = await recognizeOcrPages<string>({
            pages: [{ pageNumber: 1, languages: ['eng'] }],
            extractionDpi: 300,
            sourceDpiByPage: new Map([[1, 72]]),
            options: {},
            lanes: 1,
            signal: new AbortController().signal,
            renderPage: async (_pageNumber, dpi, _signal, options) => {
                renderOptionsSeen.push({
                    dpi,
                    ...(options?.detectOrientation === undefined ? {} : { detectOrientation: options.detectOrientation }),
                });
                if (renderOptionsSeen.length === 1) {
                    return {
                        image: 'rendered-low-dpi',
                        width: 1000,
                        height: 1500,
                        orientation: {
                            detectedDegrees: 90,
                            confidence: 0.99,
                            hasText: 0.94,
                            probabilities: [0.005, 0.99, 0.002, 0.003],
                        },
                    };
                }
                return {
                    image: 'rendered-upsampled',
                    width: 2000,
                    height: 3000,
                };
            },
            detectOrientation: detectSpy,
            rotateRaster: rotateSpy,
            runEngine: async () => {
                engineCall += 1;
                if (engineCall === 1) {
                    // 12 small alphabetic words (height 10px at 72 DPI) trigger small-text upsample re-render.
                    const words = Array.from(
                        { length: 12 },
                        (_, i) =>
                            `<span class="ocrx_word" title="bbox ${100 + i * 30} 200 ${125 + i * 30} 210; x_wconf 95">tinyword</span>`,
                    ).join(' ');
                    return {
                        passes: [
                            {
                                stderr: '',
                                outputs: [
                                    new TextEncoder().encode(
                                        `<!DOCTYPE html><html><body><div class="ocr_page" title="bbox 0 0 1500 1000"><div class="ocr_carea" title="bbox 100 200 500 210"><p class="ocr_par" title="bbox 100 200 500 210"><span class="ocr_line" title="bbox 100 200 500 210; baseline 0 -2">${words}</span></p></div></div></body></html>`,
                                    ),
                                ],
                            },
                        ],
                    };
                }
                return { passes: [{ stderr: '', outputs: [makeHocr('UpsampledText', [100, 200, 400, 260], 96)] }] };
            },
            prepareEarlyPrintModels: async () => undefined,
            readModel: async () => new Uint8Array(),
            acceptPage: async (page) => {
                accepted.push(page);
            },
        });

        expect(result.errors.items).toEqual([]);
        expect(detectSpy).not.toHaveBeenCalled();
        expect(renderOptionsSeen).toHaveLength(2);
        expect(renderOptionsSeen[0]?.detectOrientation).toBe(true);
        expect(renderOptionsSeen[1]?.detectOrientation).toBe(false);
        expect(renderOptionsSeen[1]!.dpi).toBeGreaterThan(renderOptionsSeen[0]!.dpi);
        expect(rotateSpy).toHaveBeenCalledTimes(2);
        expect(accepted).toHaveLength(1);
    });

    it('falls back to standalone detectOrientation when renderPage returns no fused orientation', async () => {
        const detectSpy = vi.fn(async (): Promise<IOcrOrientationPrediction> => ({
            detectedDegrees: 0,
            confidence: 0.99,
            hasText: 0.95,
            probabilities: [0.99, 0.005, 0.003, 0.002],
        }));
        const rotateSpy = vi.fn();
        const renderOptionsSeen: Array<boolean | undefined> = [];

        const result = await recognizeOcrPages<string>({
            pages: [{ pageNumber: 1, languages: ['eng'] }],
            extractionDpi: 300,
            sourceDpiByPage: new Map(),
            options: {},
            lanes: 1,
            signal: new AbortController().signal,
            renderPage: async (_pageNumber, _dpi, _signal, options) => {
                renderOptionsSeen.push(options?.detectOrientation);
                return { image: 'raw-fallback-pnm', width: 1000, height: 1500 };
            },
            detectOrientation: detectSpy,
            rotateRaster: rotateSpy,
            runEngine: async () => ({ passes: [{ stderr: '', outputs: [makeHocr('FallbackWord', [100, 200, 300, 240], 95)] }] }),
            prepareEarlyPrintModels: async () => undefined,
            readModel: async () => new Uint8Array(),
            acceptPage: async () => undefined,
        });

        expect(result.errors.items).toEqual([]);
        expect(renderOptionsSeen).toEqual([true]);
        expect(detectSpy).toHaveBeenCalledTimes(1);
        expect(rotateSpy).not.toHaveBeenCalled();
    });

    it('uses fused layoutAnalysis on upright non-upsampling pages and skips standalone analyzeLayout', async () => {
        const analyzeLayoutSpy = vi.fn();
        const renderOptionsSeen: Array<{ detectOrientation?: boolean; analyzeLayout?: boolean }> = [];
        const precomputedLayout = {
            gridWidth: 2,
            gridHeight: 2,
            roleGridBase64: Buffer.alloc(9 * 2 * 2, 0).toString('base64'),
            columnGutters: [],
            tableBoxes: [],
            figureBoxes: [],
        };

        const result = await recognizeOcrPages<string>({
            pages: [{ pageNumber: 1, languages: ['eng'] }],
            extractionDpi: 300,
            sourceDpiByPage: new Map(),
            options: {},
            lanes: 1,
            overlapLayoutAnalysis: true,
            signal: new AbortController().signal,
            renderPage: async (_pageNumber, _dpi, _signal, options) => {
                renderOptionsSeen.push({
                    ...(options?.detectOrientation === undefined ? {} : { detectOrientation: options.detectOrientation }),
                    ...(options?.analyzeLayout === undefined ? {} : { analyzeLayout: options.analyzeLayout }),
                });
                return {
                    image: 'rendered-pnm',
                    width: 1000,
                    height: 1500,
                    orientation: {
                        detectedDegrees: 0,
                        confidence: 0.99,
                        hasText: 0.96,
                        probabilities: [0.99, 0.004, 0.003, 0.003],
                    },
                    layoutAnalysis: precomputedLayout,
                };
            },
            detectOrientation: async () => null,
            rotateRaster: async () => null,
            analyzeLayout: analyzeLayoutSpy,
            runEngine: async () => ({ passes: [{ stderr: '', outputs: [makeHocr('UprightWord', [100, 200, 300, 240], 95)] }] }),
            prepareEarlyPrintModels: async () => undefined,
            readModel: async () => new Uint8Array(),
            acceptPage: async () => undefined,
        });

        expect(result.errors.items).toEqual([]);
        expect(renderOptionsSeen).toEqual([{ detectOrientation: true, analyzeLayout: true }]);
        expect(analyzeLayoutSpy).not.toHaveBeenCalled();
    });

    it('runs standalone analyzeLayout on rotated pages even when fused layout was requested', async () => {
        const analyzeLayoutSpy = vi.fn(async () => ({
            gridWidth: 2,
            gridHeight: 2,
            roleGridBase64: Buffer.alloc(9 * 2 * 2, 0).toString('base64'),
            columnGutters: [],
            tableBoxes: [],
            figureBoxes: [],
        }));

        const result = await recognizeOcrPages<string>({
            pages: [{ pageNumber: 1, languages: ['eng'] }],
            extractionDpi: 300,
            sourceDpiByPage: new Map(),
            options: {},
            lanes: 1,
            overlapLayoutAnalysis: true,
            signal: new AbortController().signal,
            renderPage: async () => ({
                image: 'rendered-pnm',
                width: 1000,
                height: 1500,
                orientation: {
                    detectedDegrees: 90,
                    confidence: 0.99,
                    hasText: 0.95,
                    probabilities: [0.003, 0.99, 0.004, 0.003],
                },
            }),
            detectOrientation: async () => null,
            rotateRaster: async () => ({ image: 'rotated-pnm', width: 1500, height: 1000 }),
            analyzeLayout: analyzeLayoutSpy,
            runEngine: async () => ({ passes: [{ stderr: '', outputs: [makeHocr('RotatedReadableText', [100, 200, 300, 240], 95)] }] }),
            prepareEarlyPrintModels: async () => undefined,
            readModel: async () => new Uint8Array(),
            acceptPage: async () => undefined,
        });

        expect(result.errors.items).toEqual([]);
        expect(analyzeLayoutSpy).toHaveBeenCalledTimes(1);
        expect(analyzeLayoutSpy).toHaveBeenCalledWith(1, expect.objectContaining({ image: 'rotated-pnm' }), expect.any(AbortSignal));
    });
});
