// @vitest-environment happy-dom

import {afterEach, describe, expect, it, vi} from 'vitest';
import {requirePageNumber} from '@contracts/pageNumbers';
import {SCAN_CLEANUP_NATIVE_PROTOCOL_VERSION} from '@contracts/scan-cleanup/nativeProtocolV3';
import {requireRequestId} from '@contracts/shared';
import type {
    IScanCleanupPlatformCapability,
    IScanCleanupPreviewRequest,
    IScanCleanupRawPreviewEvent,
    TScanCleanupPreviewWireResult,
} from '@contracts/scan-cleanup/electronApiScanCleanup';
import {FULL_SCAN_CLEANUP_SUPPORT} from '@contracts/scan-cleanup/scanCleanupPlatformFeature';
import {
    SCAN_CLEANUP_PREVIEW_MAX_DIMENSION_PX,
    SCAN_CLEANUP_PREVIEW_MAX_PIXELS as CONTRACT_PREVIEW_MAX_PIXELS,
} from '@contracts/scan-cleanup/previewPageInput';
import {
    clampScanCleanupPreviewDpi,
    resolvePagePreviewDpi,
    resolvePreviewProcessingDpi,
    resolveScanCleanupPreviewAnalysisDpi,
    SCAN_CLEANUP_PREVIEW_MAX_PIXELS,
} from '@evb/scan-cleanup/core/policy/scanCleanupRasterPolicy';
import {
    composeScanCleanupHostRasterRoi,
    resolveScanCleanupHostPageGeometry,
} from '@evb/scan-cleanup/core/policy/scanCleanupPopplerRenderPlan';
import {planScanCleanupDetailPreview} from '@evb/scan-cleanup/core/policy/scanCleanupPreviewPolicy';
import * as browserPdfRaster from '@app/platform/browser-api/browserPdfRaster';
import * as browserScanCleanupWorkerClient from '@app/platform/browser-api/browserScanCleanupWorkerClient';
import {createDesktopScanCleanupRendererPreview} from '@app/platform/browser-api/createDesktopScanCleanupPageInput';
import {createScanCleanupRendererPreview} from '@app/platform/browser-api/createScanCleanupRendererPreview';
import type {IScanCleanupPreviewPageInput} from '@app/platform/browser-api/browserScanCleanupJob';
import * as browserScanCleanupJob from '@app/platform/browser-api/browserScanCleanupJob';
import type {IPdfDocument, IPdfPage} from '@app/types/pdfDocument';
import {getScanCleanupCapability} from '@app/utils/getScanCleanupCapability';
import {setBrowserPlatformApi} from '@app/utils/platform';
import type {IPlatformApi} from '@contracts/platformApi';

const pdfjsMocks = vi.hoisted(() => ({
    getDocumentOverride: null as ((params: unknown) => unknown) | null,
}));

vi.mock('@app/services/pdfjs/runtimeLib', async (importOriginal) => {
    const actual = await importOriginal<typeof import('@app/services/pdfjs/runtimeLib')>();
    return {
        ...actual,
        preparePdfjsBrowserRuntime: vi.fn(async () => undefined),
        default: {
            ...actual.default,
            getDocument: (params: unknown) =>
                pdfjsMocks.getDocumentOverride !== null
                    ? pdfjsMocks.getDocumentOverride(params)
                    : actual.default.getDocument(params as never),
        },
    };
});

function samplePreviewRequest(overrides: Partial<IScanCleanupPreviewRequest> = {}): IScanCleanupPreviewRequest {
    return {
        requestId: requireRequestId('req-1'),
        sourcePdfPath: '/docs/sample.pdf',
        ownerId: 'owner-1',
        documentRevision: 'rev-1',
        pageNumber: requirePageNumber(1),
        visible: true,
        options: {
            preserveOriginalQuality: false,
            layoutMode: 'auto',
            outputMode: 'bw',
            readingOrder: 'ltr',
            thickness: 0,
            crop: true,
            matchPageSize: false,
            pageAlignment: 'top-center',
            marginsMm: {leftMm: 5, topMm: 5, rightMm: 5, bottomMm: 5},
            despeckle: true,
            skipBlankPages: false,
            pageOverrides: {},
        },
        ...overrides,
    };
}

function fakePreviewRendering(pageNumber: number): browserScanCleanupJob.IBrowserScanCleanupPreviewRendering {
    const result: TScanCleanupPreviewWireResult = {
        pageNumber: requirePageNumber(pageNumber),
        totalPages: 4,
        rawWidthPx: 100,
        rawHeightPx: 140,
        pageMetadata: {
            canvasScope: 'page',
            layoutClassification: 'single-uncut-page',
            layoutConfidence: 0.95,
            cutterXPx: null,
            rotationDegrees: 0,
            excluded: false,
            blankOutputsSkipped: 0,
            tier1Verdict: 'single-uncut-page',
            reconciled: false,
            clusterAgreement: 0,
        },
        outputs: [],
    };
    return {
        result,
        base: {
            pageSize: {
                pageNumber,
                xPoints: 0,
                yPoints: 0,
                widthPoints: 612,
                heightPoints: 792,
                rotation: 0,
            },
            raw: {width: 100, height: 140, dpi: 150},
            source: {ppm: new Uint8Array(16), width: 100, height: 140, dpi: 150},
            sourceDpiCandidate: 150,
            sourceRasterDetected: true,
            outputMode: 'bw',
            outputs: {},
            metadataJsonByHalf: {},
            cleanedByHalf: {},
            pageMetadata: result.pageMetadata,
            totalPages: 4,
        },
    };
}

function stubPageInput(): IScanCleanupPreviewPageInput {
    return {
        totalPages: 4,
        pageSize: {
            pageNumber: 1,
            xPoints: 0,
            yPoints: 0,
            widthPoints: 612,
            heightPoints: 792,
            rotation: 0,
        },
        previewDpi: 150,
        pageSourceDpi: 300,
        facingPair: false,
        sourceDpiCandidate: 300,
        sourceRasterDetected: true,
        sourceHasBilevelLayer: false,
        sourceBackgroundDpi: undefined,
        dominantRaster: undefined,
        accumulator: null,
        rasterizedByMatching: false,
        warningEvents: [],
        renderRaster: async () => ({ppm: new Uint8Array(16), width: 100, height: 140, dpi: 150}),
    };
}

afterEach(() => {
    pdfjsMocks.getDocumentOverride = null;
    vi.restoreAllMocks();
    setBrowserPlatformApi(null);
});

describe('scan-cleanup 4 MP preview cap policy', () => {
    it('clamps display, analysis, and binary processing preview DPIs to 4 MP even on huge or rotated pages', () => {
        const posterPage = {
            pageNumber: 1,
            xPoints: 0,
            yPoints: 0,
            widthPoints: 2400,
            heightPoints: 3600,
            rotation: 90,
        };
        const displayDpi = resolvePagePreviewDpi(posterPage, 300);
        const analysisDpi = resolveScanCleanupPreviewAnalysisDpi(posterPage);
        const processingDpi = resolvePreviewProcessingDpi({
            displayDpi,
            outputMode: 'bw',
            sourceDpi: 600,
            pageSize: posterPage,
        });
        for (const dpi of [displayDpi, analysisDpi, processingDpi, clampScanCleanupPreviewDpi(posterPage, 600)]) {
            const geometry = resolveScanCleanupHostPageGeometry(posterPage, dpi);
            expect(geometry.expectedWidthPx * geometry.expectedHeightPx).toBeLessThanOrEqual(SCAN_CLEANUP_PREVIEW_MAX_PIXELS);
        }
    });

    it('bounds detail tile plans including apron pixels to the 4 MP preview preset', () => {
        const pageSize = {
            pageNumber: 1,
            xPoints: 0,
            yPoints: 0,
            widthPoints: 612,
            heightPoints: 792,
            rotation: 0,
        };
        const detailRequest = {
            ...samplePreviewRequest(),
            detail: {
                basePreviewId: 'base-1',
                outputMode: 'bw' as const,
                viewports: {
                    full: {
                        xNormalized: 0,
                        yNormalized: 0,
                        widthNormalized: 1,
                        heightNormalized: 1,
                        rotationDegrees: 0 as const,
                    },
                },
            },
        };
        const plan = planScanCleanupDetailPreview({
            request: detailRequest,
            pageSize,
            baseRaw: {width: 1275, height: 1650, dpi: 150},
            baseRenderDpi: 150,
            sourceDpiCandidate: 600,
            sourceRasterDetected: true,
            baseOutputs: {
                full: {
                    canvasScope: 'page',
                    half: 'full',
                    layoutClassification: 'single-uncut-page',
                    layoutConfidence: 0.9,
                    sourceRegion: {xPx: 0, yPx: 0, widthPx: 1275, heightPx: 1650},
                    contentBox: {xPx: 0, yPx: 0, widthPx: 1275, heightPx: 1650},
                    cropRect: {xPx: 0, yPx: 0, widthPx: 1275, heightPx: 1650},
                    appliedMargins: {leftPx: 0, topPx: 0, rightPx: 0, bottomPx: 0},
                    outputWidthPx: 1275,
                    outputHeightPx: 1650,
                    canvasWidthPx: 1275,
                    canvasHeightPx: 1650,
                    placementOffsetXPx: 0,
                    placementOffsetYPx: 0,
                    cutterXPx: null,
                    inputWidthPx: 1275,
                    inputHeightPx: 1650,
                    rotationDegrees: 0,
                    resamplePasses: 1,
                    forwardTransform: {
                        matrix: [
                            [1, 0, 0],
                            [0, 1, 0],
                            [0, 0, 1],
                        ],
                    },
                    inverseTransform: {
                        matrix: [
                            [1, 0, 0],
                            [0, 1, 0],
                            [0, 0, 1],
                        ],
                    },
                    warnings: [],
                } as unknown as NonNullable<Parameters<typeof planScanCleanupDetailPreview>[0]['baseOutputs']['full']>,
            },
        });
        expect(plan.kind).toBe('render');
        if (plan.kind === 'render') {
            expect(plan.halves.length).toBeGreaterThan(0);
            for (const half of plan.halves) {
                expect(half.sourceCrop.width * half.sourceCrop.height).toBeLessThanOrEqual(SCAN_CLEANUP_PREVIEW_MAX_PIXELS);
            }
        }
    });
});

describe('createScanCleanupRendererPreview', () => {
    it('declines non-visible speculative requests, deduplicates identical bases, and joins retirement before starting a superseding page', async () => {
        const events: string[] = [];
        const firstGate = Promise.withResolvers<void>();
        const releaseFirstCleanup = Promise.withResolvers<void>();
        const renderSpy = vi
            .spyOn(browserScanCleanupJob, 'renderBrowserScanCleanupWorkspacePreview')
            .mockImplementation(async ({request, signal, emitRaw}) => {
                events.push(`start:${String(request.pageNumber)}`);
                emitRaw({
                    ownerId: request.ownerId,
                    documentRevision: request.documentRevision,
                    requestId: request.requestId,
                    pageNumber: request.pageNumber,
                    totalPages: 4,
                    rawImageData: new Uint8Array([1, 2, 3]),
                    rawWidthPx: 100,
                    rawHeightPx: 140,
                });
                if (request.pageNumber === 1) {
                    firstGate.resolve();
                    await new Promise<void>((resolve, reject) => {
                        signal.addEventListener(
                            'abort',
                            () => {
                                events.push('abort:1');
                                void releaseFirstCleanup.promise.then(() => {
                                    events.push('retired:1');
                                    reject(new DOMException('aborted', 'AbortError'));
                                });
                            },
                            {once: true},
                        );
                    });
                }
                events.push(`done:${String(request.pageNumber)}`);
                return fakePreviewRendering(request.pageNumber);
            });

        const onIdle = vi.fn();
        const owner = createScanCleanupRendererPreview({
            openPage: async (request) => ({
                plannedRequest: request,
                pageInput: stubPageInput(),
            }),
            onIdle,
        });
        const rawEvents: IScanCleanupRawPreviewEvent[] = [];
        owner.onPreviewRaw((event) => rawEvents.push(event));

        // Speculative non-visible request is declined immediately without invoking openPage/render.
        await expect(owner.preview(samplePreviewRequest({visible: false}))).resolves.toEqual({canceled: true});
        expect(renderSpy).not.toHaveBeenCalled();

        // Stale detail without a retained base returns staleBase immediately.
        await expect(
            owner.preview(
                samplePreviewRequest({
                    detail: {
                        basePreviewId: 'missing-base',
                        outputMode: 'bw',
                        viewports: {
                            full: {xNormalized: 0, yNormalized: 0, widthNormalized: 0.5, heightNormalized: 0.5, rotationDegrees: 0},
                        },
                    },
                }),
            ),
        ).resolves.toEqual({canceled: true, staleBase: true});

        // Two identical base requests share one render and return their own requestId.
        const firstPromise = owner.preview(samplePreviewRequest({requestId: requireRequestId('req-a'), pageNumber: requirePageNumber(1)}));
        await firstGate.promise;
        const joinedPromise = owner.preview(samplePreviewRequest({requestId: requireRequestId('req-b'), pageNumber: requirePageNumber(1)}));
        expect(renderSpy).toHaveBeenCalledTimes(1);

        // Superseding with page 2 aborts page 1 and waits for page 1 retirement before starting page 2.
        const secondPromise = owner.preview(samplePreviewRequest({requestId: requireRequestId('req-c'), pageNumber: requirePageNumber(2)}));
        await vi.waitFor(() => expect(events).toContain('abort:1'));
        expect(events).not.toContain('start:2');

        releaseFirstCleanup.resolve();
        await expect(firstPromise).resolves.toEqual({canceled: true});
        await expect(joinedPromise).resolves.toEqual({canceled: true});
        const secondResult = await secondPromise;
        expect(secondResult.canceled).not.toBe(true);
        if (secondResult.canceled !== true) {
            expect(secondResult.requestId).toBe('req-c');
            expect(secondResult.pageNumber).toBe(2);
            expect(secondResult.basePreviewId).toBeTruthy();
        }
        expect(events).toEqual(['start:1', 'abort:1', 'retired:1', 'start:2', 'done:2']);
        expect(rawEvents.map((event) => event.pageNumber)).toEqual([1, 2]);
        expect(onIdle).toHaveBeenCalled();
    });

    it('keeps canceled preview retirement visible so a second workspace tab joins retirement before starting', async () => {
        const events: string[] = [];
        const firstStarted = Promise.withResolvers<void>();
        const releaseFirstRetire = Promise.withResolvers<void>();

        vi.spyOn(browserScanCleanupJob, 'renderBrowserScanCleanupWorkspacePreview').mockImplementation(async ({request, signal}) => {
            events.push(`start:${request.ownerId}`);
            if (request.ownerId === 'tab-A') {
                firstStarted.resolve();
                await new Promise<void>((_resolve, reject) => {
                    signal.addEventListener(
                        'abort',
                        () => {
                            events.push('abort:tab-A');
                            void releaseFirstRetire.promise.then(() => {
                                events.push('retired:tab-A');
                                reject(new DOMException('aborted', 'AbortError'));
                            });
                        },
                        {once: true},
                    );
                });
            }
            events.push(`done:${request.ownerId}`);
            return fakePreviewRendering(request.pageNumber);
        });

        const owner = createScanCleanupRendererPreview({
            openPage: async (request) => ({
                plannedRequest: request,
                pageInput: stubPageInput(),
            }),
        });

        const tabAPromise = owner.preview(
            samplePreviewRequest({ownerId: 'tab-A', sourcePdfPath: '/docs/a.pdf', requestId: requireRequestId('req-a')}),
        );
        await firstStarted.promise;

        // Cancel tab A while its teardown is still pending, then immediately start tab B.
        const cancelPromise = owner.cancelPreview({
            ownerId: 'tab-A',
            sourcePdfPath: '/docs/a.pdf',
            documentRevision: 'rev-1',
        });
        await vi.waitFor(() => expect(events).toContain('abort:tab-A'));

        const tabBPromise = owner.preview(
            samplePreviewRequest({ownerId: 'tab-B', sourcePdfPath: '/docs/b.pdf', requestId: requireRequestId('req-b')}),
        );
        await Promise.resolve();
        await Promise.resolve();
        expect(events).not.toContain('start:tab-B');

        releaseFirstRetire.resolve();
        await expect(cancelPromise).resolves.toBe(true);
        await expect(tabAPromise).resolves.toEqual({canceled: true});
        const tabBResult = await tabBPromise;
        expect(tabBResult.canceled).not.toBe(true);
        expect(events).toEqual(['start:tab-A', 'abort:tab-A', 'retired:tab-A', 'start:tab-B', 'done:tab-B']);
    });

    it('propagates 4 MP preview maxPixels and maxDimensionPx into B&W base and detail worker render options', async () => {
        const observedOptions: Array<{kind: 'base' | 'detail'; maxPixels: number; maxDimensionPx: number}> = [];
        const baseOutputMeta = {
            version: SCAN_CLEANUP_NATIVE_PROTOCOL_VERSION,
            sourcePageIndex: 0,
            canvasScope: 'page',
            half: 'full',
            layoutClassification: 'single-uncut-page',
            layoutConfidence: 0.95,
            outputMode: 'bw',
            sourceRegion: {xPx: 0, yPx: 0, widthPx: 1275, heightPx: 1650},
            contentBox: {xPx: 0, yPx: 0, widthPx: 1275, heightPx: 1650},
            cropRect: {xPx: 0, yPx: 0, widthPx: 1275, heightPx: 1650},
            appliedMargins: {leftPx: 0, topPx: 0, rightPx: 0, bottomPx: 0},
            outputWidthPx: 1275,
            outputHeightPx: 1650,
            canvasWidthPx: 1275,
            canvasHeightPx: 1650,
            foldClipLeftPx: 0,
            foldClipRightPx: 0,
            placementOffsetXPx: 0,
            placementOffsetYPx: 0,
            cutterXPx: null,
            inputWidthPx: 1275,
            inputHeightPx: 1650,
            skewApplied: false,
            rotationDegrees: 0,
            resamplePasses: 1,
            forwardTransform: {
                matrix: [
                    [1, 0, 0],
                    [0, 1, 0],
                    [0, 0, 1],
                ],
            },
            inverseTransform: {
                matrix: [
                    [1, 0, 0],
                    [0, 1, 0],
                    [0, 0, 1],
                ],
            },
            dewarpModel: null,
            dewarpMapping: null,
            warnings: [],
            warningEvents: [],
        };
        const pageMeta = {
            version: SCAN_CLEANUP_NATIVE_PROTOCOL_VERSION,
            sourcePageIndex: 0,
            canvasScope: 'page',
            layoutClassification: 'single-uncut-page',
            layoutConfidence: 0.95,
            cutterXPx: null,
            rotationDegrees: 0,
            excluded: false,
            blankOutputsSkipped: 0,
            outputCount: 1,
            outputs: [
                {
                    half: 'full',
                    sourceRegion: {xPx: 0, yPx: 0, widthPx: 1275, heightPx: 1650},
                    contentBox: {xPx: 0, yPx: 0, widthPx: 1275, heightPx: 1650},
                    cropRect: {xPx: 0, yPx: 0, widthPx: 1275, heightPx: 1650},
                    appliedMargins: {leftPx: 0, topPx: 0, rightPx: 0, bottomPx: 0},
                    inputWidthPx: 1275,
                    inputHeightPx: 1650,
                },
            ],
            tier1Verdict: 'single-uncut-page',
            reconciled: false,
            clusterAgreement: 0,
        };
        vi.spyOn(browserScanCleanupWorkerClient, 'runBrowserScanCleanupWorkerRequest').mockImplementation((async (
            type: string,
            payload: unknown,
        ) => {
            if (type === 'encode-png') {
                return {png: new Uint8Array([137, 80, 78, 71])};
            }
            if (type === 'render-preview') {
                const req = payload as {
                    page: {options: {maxPixels: number; maxDimensionPx: number}};
                    detail?: unknown;
                };
                observedOptions.push({
                    kind: req.detail === undefined ? 'base' : 'detail',
                    maxPixels: req.page.options.maxPixels,
                    maxDimensionPx: req.page.options.maxDimensionPx,
                });
                return {
                    status: 'ok',
                    result: {
                        pageMetadataJson: JSON.stringify(pageMeta),
                        outputs: [
                            {
                                metadataJson: JSON.stringify(baseOutputMeta),
                                plane: {
                                    role: 'composite',
                                    kind: 'gray8',
                                    encoding: 'png',
                                    width: 1275,
                                    height: 1650,
                                    data: new Uint8Array([137, 80, 78, 71]),
                                },
                            },
                        ],
                    },
                };
            }
            throw new Error(`Unexpected worker request: ${type}`);
        }) as unknown as typeof browserScanCleanupWorkerClient.runBrowserScanCleanupWorkerRequest);

        const pageInput: IScanCleanupPreviewPageInput = {
            ...stubPageInput(),
            pageSourceDpi: 600,
            sourceDpiCandidate: 600,
            renderRaster: async (_pageSize, dpi, _maxPixels, _signal, region) => ({
                ppm: new Uint8Array(16),
                width: region?.width ?? 1275,
                height: region?.height ?? 1650,
                dpi,
            }),
        };
        const controller = new AbortController();
        const baseRendering = await browserScanCleanupJob.renderBrowserScanCleanupWorkspacePreview({
            request: samplePreviewRequest({options: {...samplePreviewRequest().options, outputMode: 'bw'}}),
            pageInput,
            signal: controller.signal,
            base: null,
            emitRaw: () => undefined,
        });
        expect(baseRendering.base).not.toBeNull();

        await browserScanCleanupJob.renderBrowserScanCleanupWorkspacePreview({
            request: {
                ...samplePreviewRequest({options: {...samplePreviewRequest().options, outputMode: 'bw'}}),
                detail: {
                    basePreviewId: 'base-1',
                    outputMode: 'bw',
                    viewports: {
                        full: {xNormalized: 0, yNormalized: 0, widthNormalized: 0.5, heightNormalized: 0.5, rotationDegrees: 0},
                    },
                },
            },
            pageInput,
            signal: controller.signal,
            base: baseRendering.base,
            emitRaw: () => undefined,
        });

        expect(observedOptions).toEqual([
            {kind: 'base', maxPixels: CONTRACT_PREVIEW_MAX_PIXELS, maxDimensionPx: SCAN_CLEANUP_PREVIEW_MAX_DIMENSION_PX},
            {kind: 'detail', maxPixels: CONTRACT_PREVIEW_MAX_PIXELS, maxDimensionPx: SCAN_CLEANUP_PREVIEW_MAX_DIMENSION_PX},
        ]);
    });
});

describe('createDesktopScanCleanupRendererPreview fallback geometry and MediaBox range failure handling', () => {
    it('matches the host integer slice pixel grid (1273x1650) on a fractional CropBox [0.25, 0, 611.75, 792] at 150 DPI', async () => {
        const fractionalPageSize = {
            pageNumber: 1,
            xPoints: 0.25,
            yPoints: 0,
            widthPoints: 611.5,
            heightPoints: 792,
            rotation: 0,
            userUnit: 1,
            mediaXPoints: 0,
            mediaYPoints: 0,
            mediaWidthPoints: 612,
            mediaHeightPoints: 792,
            cropXPoints: 0.25,
            cropYPoints: 0,
            cropWidthPoints: 611.5,
            cropHeightPoints: 792,
            renderBox: 'cropbox' as const,
        };
        const hostPlan = resolveScanCleanupHostPageGeometry(fractionalPageSize, 150, 'cropbox');
        expect(hostPlan.grid).toBe('mediabox-slice');
        expect(hostPlan.expectedWidthPx).toBe(1273);
        expect(hostPlan.expectedHeightPx).toBe(1650);

        const observedRegions: Array<{x: number; y: number; width: number; height: number}> = [];
        vi.spyOn(browserPdfRaster, 'renderBrowserPdfRaster').mockImplementation(async (_page, _viewport, _signal, options) => {
            observedRegions.push(options.region!);
            return {image: new Uint8Array(16)};
        });

        let capturedBaseRaster: {width: number; height: number} | null = null;
        let capturedDetailRaster: {width: number; height: number} | null = null;
        vi.spyOn(browserScanCleanupJob, 'renderBrowserScanCleanupWorkspacePreview').mockImplementation(async ({pageInput, signal}) => {
            const base = await pageInput!.renderRaster(pageInput!.pageSize, 150, SCAN_CLEANUP_PREVIEW_MAX_PIXELS, signal);
            capturedBaseRaster = {width: base.width, height: base.height};
            const detail = await pageInput!.renderRaster(pageInput!.pageSize, 150, SCAN_CLEANUP_PREVIEW_MAX_PIXELS, signal, {
                x: 100,
                y: 200,
                width: 400,
                height: 300,
            });
            capturedDetailRaster = {width: detail.width, height: detail.height};
            return fakePreviewRendering(1);
        });

        const fakePage = {
            getViewport: ({scale, rotation = 0}: {scale: number; rotation?: number}) => ({
                width: 611.5 * scale,
                height: 792 * scale,
                rotation,
                userUnit: 1,
                convertToViewportPoint: (x: number, y: number) => [(x - 0.25) * scale, (792 - y) * scale] as [number, number],
            }),
            cleanup: vi.fn(),
        } as unknown as IPdfPage;
        const fakeDoc = {
            getOptionalContentConfig: async () => undefined,
        } as unknown as IPdfDocument;

        const platform = {
            getSupport: () => FULL_SCAN_CLEANUP_SUPPORT,
            getPreviewPageFacts: vi.fn(async () => ({
                status: 'ok' as const,
                inputGeneration: 1,
                totalPages: 1,
                pageSize: fractionalPageSize,
                previewDpi: 150,
                pageSourceDpi: 150,
                facingPair: false,
                selectedBox: 'cropbox' as const,
                rasterizedByMatching: false,
                sourceRasterDetected: false,
                warningEvents: [],
            })),
            readPreviewSourcePlane: vi.fn(async () => ({
                kind: 'exactRaster' as const,
                status: 'declined' as const,
                reason: 'not-exact',
            })),
        } as unknown as IScanCleanupPlatformCapability;

        const desktopPreview = createDesktopScanCleanupRendererPreview({
            platform,
            getPdfPageBorrow: () => ({
                borrowPage: async () => ({
                    pdfDocument: fakeDoc,
                    page: fakePage,
                    isCurrent: () => true,
                    release: vi.fn(),
                }),
            }),
            runHeavy: async (_signal, work) =>
                work({
                    isDesktopLeased: true,
                    cycleId: 'c1',
                    leaseId: 'l1',
                    generation: 1,
                    release: () => Promise.resolve(),
                }),
        });

        const result = await desktopPreview.preview(samplePreviewRequest());
        expect(result.canceled).not.toBe(true);
        expect(capturedBaseRaster).toEqual({width: 1273, height: 1650});
        expect(capturedDetailRaster).toEqual({width: 400, height: 300});
        const expectedDetail = composeScanCleanupHostRasterRoi(hostPlan, {x: 100, y: 200, width: 400, height: 300});
        expect(observedRegions[0]).toMatchObject({width: 1273, height: 1650});
        expect(observedRegions[1]).toMatchObject({width: expectedDetail.expectedWidthPx, height: expectedDetail.expectedHeightPx});
    });

    it('rejects promptly and releases the heavy-work lease when a derived MediaBox range read fails during getPage()', async () => {
        const loadingTaskDestroy = vi.fn(async () => undefined);
        let transportAbortSpy: ReturnType<typeof vi.spyOn> | null = null;
        pdfjsMocks.getDocumentOverride = (params: unknown) => {
            const {range} = params as {
                range: {requestDataRange: (begin: number, end: number) => void; abort: () => void};
            };
            transportAbortSpy = vi.spyOn(range, 'abort');
            return {
                promise: Promise.resolve({
                    getPage: () =>
                        new Promise((_resolve) => {
                            // Trigger a late range read during getPage() and wait indefinitely for onDataRange.
                            range.requestDataRange(256, 512);
                        }),
                }),
                destroy: loadingTaskDestroy,
            };
        };

        vi.spyOn(browserScanCleanupJob, 'renderBrowserScanCleanupWorkspacePreview').mockImplementation(async ({pageInput, signal}) => {
            await pageInput!.renderRaster(pageInput!.pageSize, 150, SCAN_CLEANUP_PREVIEW_MAX_PIXELS, signal);
            return fakePreviewRendering(1);
        });

        let leaseReleased = false;
        const platform = {
            getSupport: () => FULL_SCAN_CLEANUP_SUPPORT,
            getPreviewPageFacts: vi.fn(async () => ({
                status: 'ok' as const,
                inputGeneration: 1,
                totalPages: 1,
                pageSize: {
                    pageNumber: 1,
                    xPoints: 0,
                    yPoints: 0,
                    widthPoints: 612,
                    heightPoints: 792,
                    rotation: 0,
                    renderBox: 'mediabox' as const,
                },
                previewDpi: 150,
                pageSourceDpi: 150,
                facingPair: false,
                selectedBox: 'mediabox' as const,
                rasterizedByMatching: false,
                sourceRasterDetected: false,
                warningEvents: [],
            })),
            readPreviewSourcePlane: vi.fn(async (req: {kind: string; offset?: number}) => {
                if (req.kind === 'exactRaster') {
                    return {
                        kind: 'exactRaster' as const,
                        status: 'declined' as const,
                        reason: 'not-exact',
                        mediaView: {viewId: 'mv-1', byteLength: 1024},
                    };
                }
                if (req.kind === 'mediaViewRange' && req.offset === 0) {
                    return {
                        kind: 'mediaViewRange' as const,
                        status: 'ok' as const,
                        bytes: new Uint8Array(256),
                        offset: 0,
                        totalByteLength: 1024,
                    };
                }
                throw new Error('Late MediaBox range read I/O failure');
            }),
        } as unknown as IScanCleanupPlatformCapability;

        const desktopPreview = createDesktopScanCleanupRendererPreview({
            platform,
            mediaViewRangeLimits: {maxRangeReadBytes: 256, maxAggregateReadBytes: 1024, maxUniqueRangeBytes: 1024},
            runHeavy: async (_signal, work) => {
                try {
                    return await work({
                        isDesktopLeased: true,
                        cycleId: 'c-late',
                        leaseId: 'l-late',
                        generation: 1,
                        release: () => Promise.resolve(),
                    });
                } finally {
                    leaseReleased = true;
                }
            },
        });

        await expect(desktopPreview.preview(samplePreviewRequest())).rejects.toThrow('Late MediaBox range read I/O failure');
        expect(leaseReleased).toBe(true);
        expect(transportAbortSpy).toHaveBeenCalled();
        expect(loadingTaskDestroy).toHaveBeenCalled();

        // Renderer-side range cap enforcement rejects promptly without calling IPC past the budget.
        leaseReleased = false;
        const cappedPreview = createDesktopScanCleanupRendererPreview({
            platform,
            mediaViewRangeLimits: {maxRangeReadBytes: 256, maxAggregateReadBytes: 384, maxUniqueRangeBytes: 384},
            runHeavy: async (_signal, work) => {
                try {
                    return await work({
                        isDesktopLeased: true,
                        cycleId: 'c-cap',
                        leaseId: 'l-cap',
                        generation: 2,
                        release: () => Promise.resolve(),
                    });
                } finally {
                    leaseReleased = true;
                }
            },
        });
        await expect(cappedPreview.preview(samplePreviewRequest({requestId: requireRequestId('req-cap')}))).rejects.toThrow('exceeded cap');
        expect(leaseReleased).toBe(true);
    });

    it('delivers multi-chunk derived MediaBox ranges using the original request begin offset and final isLast flag', async () => {
        const mediaBytes = new Uint8Array(1024);
        for (let i = 0; i < mediaBytes.length; i += 1) {
            mediaBytes[i] = i & 0xff;
        }
        const observedIpcOffsets: number[] = [];
        const observedDeliveries: Array<{begin: number; length: number; isLast: boolean | undefined; firstByte: number}> = [];
        const rangeDone = Promise.withResolvers<Uint8Array>();

        pdfjsMocks.getDocumentOverride = (params: unknown) => {
            const {range} = params as {
                range: {
                    requestDataRange: (begin: number, end: number) => void;
                    onDataRange: (begin: number, chunk: Uint8Array, isLast?: boolean) => void;
                    abort?: () => void;
                };
            };
            // Mirror PDF.js PDFDataTransportStream.#onReceiveData: index range readers strictly by original `begin`.
            const rangeReaders = new Map<number, Uint8Array[]>();
            range.onDataRange = (begin: number, chunk: Uint8Array, isLast?: boolean) => {
                const chunks = rangeReaders.get(begin);
                if (chunks === undefined) {
                    throw new Error(`#onReceiveData - no PDFDataTransportStreamRangeReader instance found for begin=${String(begin)}`);
                }
                observedDeliveries.push({
                    begin,
                    length: chunk.byteLength,
                    isLast,
                    firstByte: chunk[0]!,
                });
                chunks.push(chunk.slice());
                if (isLast !== false) {
                    rangeReaders.delete(begin);
                    const total = chunks.reduce((sum, part) => sum + part.byteLength, 0);
                    const merged = new Uint8Array(total);
                    let offset = 0;
                    for (const part of chunks) {
                        merged.set(part, offset);
                        offset += part.byteLength;
                    }
                    rangeDone.resolve(merged);
                }
            };

            const fakePage = {
                getViewport: ({scale, rotation = 0}: {scale: number; rotation?: number}) => ({
                    width: 612 * scale,
                    height: 792 * scale,
                    rotation,
                    userUnit: 1,
                    convertToViewportPoint: (x: number, y: number) => [x * scale, (792 - y) * scale] as [number, number],
                }),
                cleanup: vi.fn(),
            } as unknown as IPdfPage;

            return {
                promise: (async () => {
                    // Request a 768-byte span split into 3 x 256-byte IPC chunks.
                    rangeReaders.set(256, []);
                    range.requestDataRange(256, 1024);
                    await rangeDone.promise;
                    return {
                        getOptionalContentConfig: async () => undefined,
                        getPage: async () => fakePage,
                    };
                })(),
                destroy: vi.fn(async () => undefined),
            };
        };

        vi.spyOn(browserPdfRaster, 'renderBrowserPdfRaster').mockResolvedValue({image: new Uint8Array(16)});
        vi.spyOn(browserScanCleanupJob, 'renderBrowserScanCleanupWorkspacePreview').mockImplementation(async ({pageInput, signal}) => {
            await pageInput!.renderRaster(pageInput!.pageSize, 150, SCAN_CLEANUP_PREVIEW_MAX_PIXELS, signal);
            return fakePreviewRendering(1);
        });

        const platform = {
            getSupport: () => FULL_SCAN_CLEANUP_SUPPORT,
            getPreviewPageFacts: vi.fn(async () => ({
                status: 'ok' as const,
                inputGeneration: 1,
                totalPages: 1,
                pageSize: {
                    pageNumber: 1,
                    xPoints: 0,
                    yPoints: 0,
                    widthPoints: 612,
                    heightPoints: 792,
                    rotation: 0,
                    renderBox: 'mediabox' as const,
                },
                previewDpi: 150,
                pageSourceDpi: 150,
                facingPair: false,
                selectedBox: 'mediabox' as const,
                rasterizedByMatching: false,
                sourceRasterDetected: false,
                warningEvents: [],
            })),
            readPreviewSourcePlane: vi.fn(async (req: {kind: string; offset?: number; length?: number}) => {
                if (req.kind === 'exactRaster') {
                    return {
                        kind: 'exactRaster' as const,
                        status: 'declined' as const,
                        reason: 'not-exact',
                        mediaView: {viewId: 'mv-multi', byteLength: mediaBytes.byteLength},
                    };
                }
                const offset = req.offset ?? 0;
                const length = req.length ?? 256;
                observedIpcOffsets.push(offset);
                return {
                    kind: 'mediaViewRange' as const,
                    status: 'ok' as const,
                    bytes: mediaBytes.slice(offset, offset + length),
                    offset,
                    totalByteLength: mediaBytes.byteLength,
                };
            }),
        } as unknown as IScanCleanupPlatformCapability;

        const desktopPreview = createDesktopScanCleanupRendererPreview({
            platform,
            mediaViewRangeLimits: {
                maxRangeReadBytes: 256,
                maxAggregateReadBytes: 2048,
                maxUniqueRangeBytes: 2048,
                maxSingleRangeSpanBytes: 1024,
            },
            runHeavy: async (_signal, work) =>
                work({
                    isDesktopLeased: true,
                    cycleId: 'c-multi',
                    leaseId: 'l-multi',
                    generation: 1,
                    release: () => Promise.resolve(),
                }),
        });

        const result = await desktopPreview.preview(samplePreviewRequest({requestId: requireRequestId('req-multi')}));
        expect(result.canceled).not.toBe(true);
        expect(observedIpcOffsets).toEqual([0, 256, 512, 768]);
        expect(observedDeliveries).toEqual([
            {begin: 256, length: 256, isLast: false, firstByte: 0},
            {begin: 256, length: 256, isLast: false, firstByte: 0},
            {begin: 256, length: 256, isLast: true, firstByte: 0},
        ]);
        const delivered = await rangeDone.promise;
        expect(delivered).toEqual(mediaBytes.slice(256, 1024));
    });
});

describe('getScanCleanupCapability desktop composition', () => {
    it('memoizes desktop composition per raw bridge and computes synchronous preview support without eager worker imports', () => {
        const rawScanCleanup: IScanCleanupPlatformCapability = {
            getSupport: () => FULL_SCAN_CLEANUP_SUPPORT,
            getPreviewPageFacts: vi.fn(),
            readPreviewSourcePlane: vi.fn(),
            resolvePlacementAnchorCalibration: vi.fn(),
            detectAll: vi.fn(),
            cancelDetection: vi.fn(),
            getDetectionJobState: vi.fn(),
            subscribeDetectionJob: vi.fn(),
            start: vi.fn(),
            cancel: vi.fn(),
            getJobState: vi.fn(),
            subscribeJob: vi.fn(),
            reconnectJob: vi.fn(),
            pruneGeneratedOutputs: vi.fn(),
            getPendingCompletedOutputs: vi.fn(),
            acknowledgeCompletedOutputs: vi.fn(),
            getSettings: vi.fn(),
            updateSettings: vi.fn(),
            onJobState: vi.fn(() => () => undefined),
            onDetectionJobState: vi.fn(() => () => undefined),
            onSettingsChanged: vi.fn(() => () => undefined),
        };
        setBrowserPlatformApi({scanCleanup: rawScanCleanup} as unknown as IPlatformApi);

        const first = getScanCleanupCapability();
        const second = getScanCleanupCapability();
        expect(first).not.toBeNull();
        expect(first).toBe(second);
        expect(typeof first!.preview).toBe('function');
        expect(typeof first!.cancelPreview).toBe('function');
        expect(typeof first!.onPreviewRaw).toBe('function');

        // Without Worker/OffscreenCanvas/createImageBitmap in happy-dom, support degrades synchronously.
        expect(first!.getSupport()).toMatchObject({
            detection: true,
            calibration: true,
            conversion: true,
        });
        expect(typeof first!.getSupport().preview).toBe('boolean');
    });
});
