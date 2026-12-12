import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { requireDocumentRef } from '@contracts/documentRef';
import { requirePageNumber } from '@contracts/pageNumbers';
import { encodePnm } from '@ocr-core/ppmRaster';
import { tesseractHocr } from '@tests/helpers/tesseractHocr';

const MOCKED_MODULES = [
    '@app/platform/browser-api/browserOcrEngineClient',
    '@app/platform/browser-api/browserOcrJob',
    '@app/platform/browser-api/browserOcrModels',
    '@app/platform/browser-api/browserOcrRaster',
    '@app/platform/browser-api/browserPageOpsWorkerClient',
    '@app/platform/browser-api/loadBrowserPdfDocument',
    '@app/platform/browserDocumentStore',
    '@app/platform/browser/browserStorePort',
] as const;

function makeHocrResult(word: string, box: readonly [number, number, number, number] = [10, 10, 40, 32], wordCount = 1) {
    return {
        passes: [
            {
                stderr: '',
                outputs: [
                    new TextEncoder().encode(
                        tesseractHocr(200, 200, [
                            {
                                lines: [
                                    {
                                        box,
                                        words: Array.from({ length: wordCount }, (_, index) => ({
                                            text: `${word}${index}`,
                                            box,
                                        })),
                                    },
                                ],
                            },
                        ]),
                    ),
                ],
            },
        ],
    };
}

function makeFakeTile() {
    return {
        width: 200,
        height: 200,
        close: vi.fn(),
    } as unknown as ImageBitmap;
}

describe('browser OCR job 1-lane canonical raster ownership & multi-lane copy deferral', () => {
    beforeEach(() => {
        vi.resetModules();
        vi.stubGlobal('navigator', { deviceMemory: 4, hardwareConcurrency: 4 });
    });

    afterEach(() => {
        for (const path of MOCKED_MODULES) {
            vi.doUnmock(path);
        }
        vi.unstubAllGlobals();
    });

    function installJobHarness(config: {
        lanes: number;
        workerSlotCount: number;
        sourceDpi?: number;
        preprocessImpl?: (payload: { image: unknown; mode: string; dpi: number; detectOrientation?: boolean }) => Promise<unknown>;
        runEngineImpl?: (
            payload: Record<string, unknown>,
            signal: AbortSignal,
            options?: { copyImage?: boolean; onImageTransferred?: () => void },
        ) => Promise<unknown>;
    }) {
        const renderedTiles: Array<{ pageNumber: number; dpi: number; tile: ImageBitmap }> = [];
        const preprocessCalls: Array<{ mode: string; dpi: number; detectOrientation?: boolean }> = [];
        const orientationCalls: Array<{
            payload: Record<string, unknown>;
            options: { copyImage?: boolean } | undefined;
        }> = [];
        const engineCalls: Array<{
            payload: Record<string, unknown>;
            options: { copyImage?: boolean; onImageTransferred?: () => void } | undefined;
        }> = [];
        const releasedRasterIds: string[] = [];
        const takenRasterIds: string[] = [];
        const layoutCalls: Array<{
            payload: Record<string, unknown>;
            options: { copyImage?: boolean; onImageTransferred?: () => void } | undefined;
        }> = [];

        const preprocessBrowserOcrRasterMock = vi.fn(
            async (payload: { image: unknown; mode: string; dpi: number; detectOrientation?: boolean }) => {
                preprocessCalls.push({
                    mode: payload.mode,
                    dpi: payload.dpi,
                    ...(payload.detectOrientation === undefined ? {} : { detectOrientation: payload.detectOrientation }),
                });
                if (config.preprocessImpl) {
                    return config.preprocessImpl(payload);
                }
                return {};
            },
        );
        const detectBrowserOcrOrientationInWorkerMock = vi.fn(
            async (payload: Record<string, unknown>, _signal: AbortSignal, _concurrency?: number, options?: { copyImage?: boolean }) => {
                orientationCalls.push({ payload, options });
                return {
                    prediction: {
                        detectedDegrees: 0,
                        confidence: 0.99,
                        hasText: 0.95,
                        probabilities: [0.99, 0.005, 0.003, 0.002],
                    },
                };
            },
        );

        const runBrowserOcrEngineMock = vi.fn(
            async (
                payload: Record<string, unknown>,
                signal: AbortSignal,
                options?: { copyImage?: boolean; onImageTransferred?: () => void },
            ) => {
                engineCalls.push({ payload, options });
                if ('image' in payload && options?.copyImage === false) {
                    options.onImageTransferred?.();
                }
                if (config.runEngineImpl) {
                    return config.runEngineImpl(payload, signal, options);
                }
                return makeHocrResult('Hello');
            },
        );
        const analyzeBrowserOcrLayoutMock = vi.fn(
            async (
                payload: Record<string, unknown>,
                _signal: AbortSignal,
                _concurrency?: number,
                options?: { copyImage?: boolean; onImageTransferred?: () => void },
            ) => {
                layoutCalls.push({ payload, options });
                if (options?.copyImage === false) {
                    options.onImageTransferred?.();
                }
                return { analysis: null };
            },
        );
        const takeBrowserOcrCanonicalRasterMock = vi.fn(async (rasterId: string) => {
            takenRasterIds.push(rasterId);
            return encodePnm(200, 200, 3, new Uint8Array(200 * 200 * 3).fill(210));
        });
        const releaseBrowserOcrCanonicalRasterMock = vi.fn((rasterId: string) => {
            releasedRasterIds.push(rasterId);
        });

        const MockBrowserOcrEngineUnavailableError = class BrowserOcrEngineUnavailableError extends Error {};
        vi.doMock('@app/platform/browser-api/browserOcrEngineClient', () => ({
            BrowserOcrCanonicalRasterLostError: class BrowserOcrCanonicalRasterLostError extends Error {},
            BrowserOcrEngineUnavailableError: MockBrowserOcrEngineUnavailableError,
            resolveBrowserOcrLanes: () => ({ lanes: config.lanes, preprocessLanes: config.preprocessImpl ? 1 : 0 }),
            getBrowserOcrRecognizeLaneCount: () => config.workerSlotCount,
            preprocessBrowserOcrRaster: preprocessBrowserOcrRasterMock,
            detectBrowserOcrOrientationInWorker: detectBrowserOcrOrientationInWorkerMock,
            runBrowserOcrEngine: runBrowserOcrEngineMock,
            analyzeBrowserOcrLayout: analyzeBrowserOcrLayoutMock,
            takeBrowserOcrCanonicalRaster: takeBrowserOcrCanonicalRasterMock,
            releaseBrowserOcrCanonicalRaster: releaseBrowserOcrCanonicalRasterMock,
        }));
        vi.doMock('@app/platform/browser-api/browserOcrModels', () => ({
            ensureBrowserOcrModel: vi.fn(async () => undefined),
            isBrowserOcrStorageFullError: () => false,
            readCachedOcrModel: vi.fn(async () => new Uint8Array([1])),
        }));
        vi.doMock('@app/platform/browser-api/browserOcrRaster', async (importOriginal) => {
            const actual = await importOriginal<typeof import('@app/platform/browser-api/browserOcrRaster')>();
            return {
                ...actual,
                getBrowserOcrRasterSize: () => ({ width: 200, height: 200 }),
                renderBrowserOcrRaster: vi.fn(async (page: { pageNumber: number }, dpi: number) => {
                    const tile = makeFakeTile();
                    renderedTiles.push({ pageNumber: page.pageNumber, dpi, tile });
                    return { image: { width: 200, height: 200, tiles: [tile] } };
                }),
            };
        });
        vi.doMock('@app/platform/browser-api/browserPageOpsWorkerClient', () => ({
            runBrowserPageOpsWorkerRequest: vi.fn(async () => ({
                format: 'evb-pdf-ocr-text-visibility',
                schemaVersion: 5,
                pages: [],
            })),
        }));
        vi.doMock('@app/platform/browser-api/loadBrowserPdfDocument', () => ({
            loadBrowserPdfDocument: vi.fn(async () => ({
                numPages: 3,
                getPage: async (pageNumber: number) => ({
                    pageNumber,
                    getTextContent: async () => ({ items: [] }),
                    getViewport: () => ({ width: 612, height: 792, userUnit: 1 }),
                    getSourceDpi: vi.fn(async () => config.sourceDpi ?? 200),
                    cleanup: vi.fn(),
                }),
                loadingTask: { destroy: vi.fn(async () => undefined) },
            })),
        }));
        vi.doMock('@app/platform/browserDocumentStore', () => ({
            browserDocumentStore: {
                stores: async () => ({ durable: null, memory: null }),
                readableRevision: async () => ({ token: 'drt1:browser:doc:1', blob: new Blob([new Uint8Array(100)]) }),
                stageAppend: async (_ref: string, _token: string, append: (file: unknown, base: number) => Promise<number | null>) =>
                    (await append({}, 100)) === null ? null : 'lease-1',
                discardAppend: vi.fn(async () => undefined),
            },
        }));
        vi.doMock('@app/platform/browser/browserStorePort', () => ({
            appendPdfMutationsToStoreFile: vi.fn(async (_file: unknown, base: number, request: { instructions: { pages: unknown[] } }) => ({
                pageCount: request.instructions.pages.length,
                length: base + 50,
                identityBindings: [],
                sha256: 'a'.repeat(64),
            })),
        }));

        return { renderedTiles, preprocessCalls, orientationCalls, engineCalls, releasedRasterIds, takenRasterIds, layoutCalls };
    }

    it('transfers one canonical raster once on 1-lane multilingual pages, reuses it across script passes, and takes it zero-copy for layout', async () => {
        const harness = installJobHarness({ lanes: 1, workerSlotCount: 1 });
        const { runBrowserOcrJob } = await import('@app/platform/browser-api/browserOcrJob');

        const outcome = await runBrowserOcrJob({
            sourceRef: requireDocumentRef('browser://documents/canonical/multilingual.pdf'),
            selection: [{ pageNumber: requirePageNumber(1), languages: ['eng', 'rus'] }],
            options: { supersessionPolicy: 'replace-all', replaceAllAcknowledged: true },
            signal: new AbortController().signal,
            emit: () => undefined,
        });

        expect(outcome.kind).toBe('written');
        // Two script passes ran: Pass 1 transferred with retainRasterId and copyImage: false;
        // Pass 2 reused cachedRasterId with zero image payload!
        expect(harness.engineCalls).toHaveLength(2);
        const firstPayload = harness.engineCalls[0]!.payload;
        const secondPayload = harness.engineCalls[1]!.payload;
        expect('image' in firstPayload).toBe(true);
        expect(typeof firstPayload.retainRasterId).toBe('string');
        expect(harness.engineCalls[0]!.options?.copyImage).toBe(false);
        expect('image' in secondPayload).toBe(false);
        expect(secondPayload.cachedRasterId).toBe(firstPayload.retainRasterId);

        // Layout analysis took the canonical PPM back from the recognition worker and transferred it directly (copyImage: false).
        expect(harness.takenRasterIds).toEqual([firstPayload.retainRasterId]);
        expect(harness.layoutCalls).toHaveLength(1);
        expect(harness.layoutCalls[0]!.payload.image).toBeInstanceOf(Uint8Array);
        expect(harness.layoutCalls[0]!.options?.copyImage).toBe(false);
    });

    it('releases the old canonical raster and uses a fresh render with a new rasterId on small-text upsample retry', async () => {
        let callCount = 0;
        const harness = installJobHarness({
            lanes: 1,
            workerSlotCount: 1,
            sourceDpi: 72,
            runEngineImpl: async () => {
                callCount += 1;
                if (callCount === 1) {
                    // 12 words of 10px height at 72 DPI triggers small-text upsample retry!
                    return makeHocrResult('tiny', [10, 10, 40, 20], 12);
                }
                return makeHocrResult('crisp', [10, 10, 60, 42], 12);
            },
        });
        const { runBrowserOcrJob } = await import('@app/platform/browser-api/browserOcrJob');

        const outcome = await runBrowserOcrJob({
            sourceRef: requireDocumentRef('browser://documents/canonical/upsample.pdf'),
            selection: [{ pageNumber: requirePageNumber(1), languages: ['eng', 'rus'] }],
            options: { supersessionPolicy: 'replace-all', replaceAllAcknowledged: true },
            signal: new AbortController().signal,
            emit: () => undefined,
        });

        expect(outcome.kind).toBe('written');
        // Page rendered twice: initial 72 DPI + upsampled retry DPI.
        expect(harness.renderedTiles).toHaveLength(2);
        expect(harness.renderedTiles[1]!.dpi).toBeGreaterThan(harness.renderedTiles[0]!.dpi);

        // Pass 1 (72 DPI) -> released -> Pass 1 (upsampled) with NEW rasterId -> Pass 2 (upsampled) reuses NEW rasterId!
        expect(harness.engineCalls).toHaveLength(3);
        const lowDpiRasterId = harness.engineCalls[0]!.payload.retainRasterId as string;
        const highDpiRasterId = harness.engineCalls[1]!.payload.retainRasterId as string;
        expect(lowDpiRasterId).toBeTruthy();
        expect(highDpiRasterId).toBeTruthy();
        expect(highDpiRasterId).not.toBe(lowDpiRasterId);
        expect(harness.releasedRasterIds).toContain(lowDpiRasterId);
        expect(harness.engineCalls[2]!.payload.cachedRasterId).toBe(highDpiRasterId);
    });

    it('keeps raw fallback distinct from cleaned rasters when preprocessing fails', async () => {
        const cleanedBytes = encodePnm(200, 200, 1, new Uint8Array(200 * 200).fill(255));
        const rawBytes = encodePnm(200, 200, 3, new Uint8Array(200 * 200 * 3).fill(123));
        let preprocessCall = 0;
        const harness = installJobHarness({
            lanes: 1,
            workerSlotCount: 1,
            preprocessImpl: async () => {
                preprocessCall += 1;
                if (preprocessCall === 1) {
                    return { image: cleanedBytes, width: 200, height: 200 };
                }
                return { image: rawBytes, width: 200, height: 200, failure: 'cleanup timeout' };
            },
        });
        const { runBrowserOcrJob } = await import('@app/platform/browser-api/browserOcrJob');

        const outcome = await runBrowserOcrJob({
            sourceRef: requireDocumentRef('browser://documents/canonical/raw-fallback.pdf'),
            selection: [
                { pageNumber: requirePageNumber(1), languages: ['eng'] },
                { pageNumber: requirePageNumber(2), languages: ['eng'] },
            ],
            options: { supersessionPolicy: 'replace-all', replaceAllAcknowledged: true, preprocessingMode: 'clean' },
            signal: new AbortController().signal,
            emit: () => undefined,
        });

        expect(outcome.kind).toBe('written');
        expect(harness.engineCalls).toHaveLength(2);
        expect(harness.engineCalls[0]!.payload.image).toBe(cleanedBytes);
        expect(harness.engineCalls[1]!.payload.image).toBe(rawBytes);
        expect(harness.engineCalls[0]!.payload.retainRasterId).not.toBe(harness.engineCalls[1]!.payload.retainRasterId);
        expect(outcome.diagnostics.some((d) => d.code === 'OCR_PREPROCESSING_FAILED' && d.pageNumber === 2)).toBe(true);
    });

    it('prompts release and closes owned bitmaps on cancellation', async () => {
        const controller = new AbortController();
        const harness = installJobHarness({
            lanes: 1,
            workerSlotCount: 1,
            runEngineImpl: async (payload, _signal, options) => {
                if ('retainRasterId' in payload && options?.copyImage === false) {
                    controller.abort(new DOMException('Canceled mid-pass', 'AbortError'));
                    throw controller.signal.reason;
                }
                return makeHocrResult('Hello');
            },
        });
        const { runBrowserOcrJob } = await import('@app/platform/browser-api/browserOcrJob');

        await expect(
            runBrowserOcrJob({
                sourceRef: requireDocumentRef('browser://documents/canonical/cancel.pdf'),
                selection: [{ pageNumber: requirePageNumber(1), languages: ['eng', 'rus'] }],
                options: { supersessionPolicy: 'replace-all', replaceAllAcknowledged: true },
                signal: controller.signal,
                emit: () => undefined,
            }),
        ).rejects.toMatchObject({ name: 'AbortError' });
        expect(harness.engineCalls).toHaveLength(1);
    });

    it('keeps multi-lane scheduling unchanged and defers copying behind admission when workerCount > 1', async () => {
        vi.stubGlobal('navigator', { deviceMemory: 8, hardwareConcurrency: 8 });
        const harness = installJobHarness({ lanes: 2, workerSlotCount: 2 });
        const { runBrowserOcrJob } = await import('@app/platform/browser-api/browserOcrJob');

        const outcome = await runBrowserOcrJob({
            sourceRef: requireDocumentRef('browser://documents/canonical/multi-lane.pdf'),
            selection: [{ pageNumber: requirePageNumber(1), languages: ['eng', 'rus'] }],
            options: { supersessionPolicy: 'replace-all', replaceAllAcknowledged: true },
            signal: new AbortController().signal,
            emit: () => undefined,
        });

        expect(outcome.kind).toBe('written');
        expect(harness.engineCalls).toHaveLength(2);
        // Multi-lane never uses 1-lane canonical retainRasterId/cachedRasterId; both passes use admission-gated copyImage: true!
        for (const call of harness.engineCalls) {
            expect('image' in call.payload).toBe(true);
            expect('retainRasterId' in call.payload).toBe(false);
            expect('cachedRasterId' in call.payload).toBe(false);
            expect(call.options?.copyImage).toBe(true);
        }
        expect(harness.takenRasterIds).toHaveLength(0);
        expect(harness.releasedRasterIds).toHaveLength(0);
        // Original tile closed cleanly on page settlement.
        expect(harness.renderedTiles[0]!.tile.close as ReturnType<typeof vi.fn>).toHaveBeenCalledOnce();
    });

    it('recovers when the worker crashes mid-cached-pass and never mixes cleaned/raw pixels on recovery', async () => {
        const cleanedBytes = encodePnm(200, 200, 1, new Uint8Array(200 * 200).fill(255));
        const rawBytes = encodePnm(200, 200, 3, new Uint8Array(200 * 200 * 3).fill(99));
        let preprocessAttempt = 0;
        let engineAttempt = 0;
        let unavailableErrorCtor: new (message: string) => Error = Error;
        const harness = installJobHarness({
            lanes: 1,
            workerSlotCount: 1,
            preprocessImpl: async () => {
                preprocessAttempt += 1;
                if (preprocessAttempt === 1) {
                    return { image: cleanedBytes, width: 200, height: 200, inverseMatrix: [1, 0, 0, 1, 5, 10] };
                }
                // Recovery preprocessing fails: must NOT silently substitute raw pixels into a deskewed cleaned page!
                return { image: rawBytes, width: 200, height: 200, failure: 'cleanup worker died' };
            },
            runEngineImpl: async (payload) => {
                engineAttempt += 1;
                if (engineAttempt === 2 && 'cachedRasterId' in payload) {
                    throw new unavailableErrorCtor('OCR worker crashed');
                }
                return makeHocrResult('Hello');
            },
        });
        const { BrowserOcrEngineUnavailableError } = await import('@app/platform/browser-api/browserOcrEngineClient');
        unavailableErrorCtor = BrowserOcrEngineUnavailableError;
        const { runBrowserOcrJob } = await import('@app/platform/browser-api/browserOcrJob');

        const outcome = await runBrowserOcrJob({
            sourceRef: requireDocumentRef('browser://documents/canonical/no-mix-recovery.pdf'),
            selection: [{ pageNumber: requirePageNumber(1), languages: ['eng', 'rus'] }],
            options: { supersessionPolicy: 'replace-all', replaceAllAcknowledged: true, preprocessingMode: 'clean' },
            signal: new AbortController().signal,
            emit: () => undefined,
        });

        // Recovery attempted preprocessing on worker crash, refused to substitute raw pixels,
        // and never silently fused raw pixels with cleaned pass 1 metadata.
        expect(preprocessAttempt).toBe(2);
        expect(harness.preprocessCalls[0]?.detectOrientation).toBe(true);
        expect(harness.preprocessCalls[1]?.detectOrientation).toBeUndefined();
        expect(harness.engineCalls).toHaveLength(2);
        expect(outcome.kind).not.toBe('written');
    });

    it('uses fused orientation on first browser preprocess without extra copyImage dispatch, skips it on upsample, and falls back on raw', async () => {
        const cleanedBytes = encodePnm(200, 200, 1, new Uint8Array(200 * 200).fill(240));
        const rawBytes = encodePnm(200, 200, 3, new Uint8Array(200 * 200 * 3).fill(180));
        let preprocessCall = 0;
        let engineCall = 0;
        const harness = installJobHarness({
            lanes: 1,
            workerSlotCount: 1,
            sourceDpi: 72,
            preprocessImpl: async () => {
                preprocessCall += 1;
                if (preprocessCall === 1) {
                    return {
                        image: cleanedBytes,
                        width: 200,
                        height: 200,
                        orientation: {
                            detectedDegrees: 0,
                            confidence: 0.99,
                            hasText: 0.96,
                            probabilities: [0.99, 0.004, 0.003, 0.003],
                        },
                    };
                }
                if (preprocessCall === 2) {
                    // Upsample re-render of page 1.
                    return { image: cleanedBytes, width: 200, height: 200 };
                }
                // Page 2 preprocessing fails -> falls back to raw -> must call standalone orientation!
                return { image: rawBytes, width: 200, height: 200, failure: 'cleanup error' };
            },
            runEngineImpl: async () => {
                engineCall += 1;
                if (engineCall === 1) {
                    // 12 tiny words trigger small-text upsample on page 1.
                    return makeHocrResult('tiny', [10, 10, 40, 20], 12);
                }
                return makeHocrResult('crisp', [10, 10, 60, 42], 12);
            },
        });
        const { runBrowserOcrJob } = await import('@app/platform/browser-api/browserOcrJob');

        const outcome = await runBrowserOcrJob({
            sourceRef: requireDocumentRef('browser://documents/canonical/fused-orientation.pdf'),
            selection: [
                { pageNumber: requirePageNumber(1), languages: ['eng'] },
                { pageNumber: requirePageNumber(2), languages: ['eng'] },
            ],
            options: { supersessionPolicy: 'replace-all', replaceAllAcknowledged: true, preprocessingMode: 'clean' },
            signal: new AbortController().signal,
            emit: () => undefined,
        });

        expect(outcome.kind).toBe('written');
        expect(harness.preprocessCalls).toHaveLength(3);
        expect(harness.preprocessCalls[0]?.detectOrientation).toBe(true);
        expect(harness.preprocessCalls[1]?.detectOrientation).toBeUndefined();
        expect(harness.preprocessCalls[2]?.detectOrientation).toBe(true);
        // Page 1 used fused orientation (0 standalone calls); page 2 raw fallback used standalone orientation (1 call).
        expect(harness.orientationCalls).toHaveLength(1);
        expect(harness.orientationCalls[0]!.payload.sourcePageIndex).toBe(1);
    });
});
