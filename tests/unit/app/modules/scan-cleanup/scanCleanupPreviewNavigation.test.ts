// @vitest-environment happy-dom

import { FULL_SCAN_CLEANUP_SUPPORT } from '@contracts/scan-cleanup/scanCleanupPlatformFeature';
import type * as TViMockOriginalModule from '@app/composables/useTypedI18n';

import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import type { Ref } from 'vue';
import { computed, createApp, defineComponent, h, nextTick, reactive, ref, shallowRef } from 'vue';
import type {
    IScanCleanupCapability,
    IScanCleanupDocumentPrior,
    IScanCleanupOptions,
    IScanCleanupPreviewCancelRequest,
    IScanCleanupPreviewRequest,
    IScanCleanupRawPreviewEvent,
    IScanCleanupPlacementAnchorCalibration,
    IScanCleanupPlacementAnchorSummary,
    TScanCleanupPreviewWireResult,
} from '@contracts/scan-cleanup/electronApiScanCleanup';
import { requireDocumentRef } from '@contracts/documentRef';
import { requirePageNumber } from '@contracts/pageNumbers';
import { requireRequestId } from '@contracts/shared';
import type * as scanCleanupPreviewCacheModule from '@app/modules/scan-cleanup/runtime/createScanCleanupPreviewCache';
import type { IScanCleanupPreviewCache } from '@app/modules/scan-cleanup/runtime/createScanCleanupPreviewCache';
import { useScanCleanupPreviewSession } from '@app/modules/scan-cleanup/composables/useScanCleanupPreviewSession';
import type { TScanCleanupPlacementAnchorsByPage } from '@evb/scan-cleanup/core/policy/scanCleanupPagePolicy';

// M2 (U21), page 200 of the reference document, cold: one cleaned preview costs
// 2412 ms. M1: its raw PNG is 1 056 837 B. The raster is modelled as free, the
// same simplification U21's m6-cache-behaviour.ts made, so the rows below stay
// comparable with the baseline it recorded.
const PREVIEW_MS = 2412;
const PAGE_BYTES = 1_056_837;
const TOTAL_PAGES = 392;

const capability = vi.hoisted(() => ({ value: null as IScanCleanupCapability | null }));
const cacheProbe = vi.hoisted(() => ({ instances: [] as IScanCleanupPreviewCache[] }));

vi.mock('@app/utils/getScanCleanupCapability', () => ({ getScanCleanupCapability: () => capability.value }));
vi.mock('@app/composables/useTypedI18n', async (importOriginal_1) => ({
    ...(await importOriginal_1<typeof TViMockOriginalModule>()),
    useTypedI18n: () => ({
        t: (key: string) => key,
        locale: { value: 'en' },
    }),
}));
vi.mock('@app/modules/scan-cleanup/runtime/createScanCleanupPreviewCache', async (importOriginal) => {
    const actual = await importOriginal<typeof scanCleanupPreviewCacheModule>();
    return {
        ...actual,
        createScanCleanupPreviewCache: (options?: Parameters<typeof actual.createScanCleanupPreviewCache>[0]) => {
            const cache = actual.createScanCleanupPreviewCache(options);
            cacheProbe.instances.push(cache);
            return cache;
        },
    };
});

function scanCleanupOptions(): IScanCleanupOptions {
    return {
        preserveOriginalQuality: false,
        layoutMode: 'auto',
        outputMode: 'auto',
        binarization: 'auto',
        normalizeIllumination: true,
        readingOrder: 'ltr',
        thickness: 0,
        crop: true,
        matchPageSize: true,
        pageAlignment: 'top-center',
        marginsMm: {
            leftMm: 5,
            topMm: 5,
            rightMm: 5,
            bottomMm: 5,
        },
        despeckleLevel: 'normal',
        autoDewarp: false,
        skipBlankPages: false,
        pageOverrides: {},
    };
}

function placementAnchorSummary(detectionSignature: string): IScanCleanupPlacementAnchorSummary {
    return {
        schemaVersion: 1,
        sampleCount: 1,
        referenceHeightPoints: 792,
        toleranceNormalized: 0.014,
        topEdgeNormalized: 0.1,
        identity: {
            documentRevision: 'revision-1',
            detectionSignature,
            calibrationSignature: 'calibration-1',
        },
        clusters: [
            {
                startNormalized: 0.1,
                endNormalized: 0.1,
                valueNormalized: 0.1,
                size: 1,
            },
        ],
    };
}

const pixelRect = {
    xPx: 0,
    yPx: 0,
    widthPx: 883,
    heightPx: 1335,
};

// A base preview answers without the raster: those bytes crossed once already,
// as the `onPreviewRaw` this backend pushes when the request starts.
function previewResult(pageNumber: number, requestId?: string): TScanCleanupPreviewWireResult {
    const bytes = new Uint8Array(new ArrayBuffer(PAGE_BYTES));
    return {
        ...(requestId === undefined ? {} : { requestId: requireRequestId(requestId) }),
        pageNumber: requirePageNumber(pageNumber),
        totalPages: TOTAL_PAGES,
        rawWidthPx: 883,
        rawHeightPx: 1335,
        pageMetadata: {
            canvasScope: 'page',
            layoutClassification: 'single-uncut-page',
            layoutConfidence: 0.9,
            cutterXPx: null,
            rotationDegrees: 0,
            excluded: false,
            blankOutputsSkipped: 0,
            tier1Verdict: 'single-uncut-page',
            reconciled: false,
            clusterAgreement: 0,
        },
        outputs: [
            {
                imageData: bytes,
                metadata: {
                    canvasScope: 'page',
                    half: 'full',
                    warnings: [],
                    forwardTransform: {
                        matrix: [
                            [1, 0, 0],
                            [0, 1, 0],
                            [0, 0, 1],
                        ],
                    },
                    layoutClassification: 'single-uncut-page',
                    layoutConfidence: 0.9,
                    sourceRegion: pixelRect,
                    contentBox: pixelRect,
                    cropRect: pixelRect,
                    appliedMargins: {
                        leftPx: 0,
                        topPx: 0,
                        rightPx: 0,
                        bottomPx: 0,
                    },
                    outputWidthPx: 883,
                    outputHeightPx: 1335,
                    canvasWidthPx: 883,
                    canvasHeightPx: 1335,
                    canvasPolicy: 'intrinsic',
                    canvasOverflow: false,
                    matchedCanvasTargetWidthPx: null,
                    matchedCanvasTargetHeightPx: null,
                    matchedCanvasTargetWidthPoints: null,
                    matchedCanvasTargetHeightPoints: null,
                    matchedCanvasContentWidthPx: null,
                    matchedCanvasContentHeightPx: null,
                    matchedCanvasOpticalContentLeftPx: null,
                    matchedCanvasOpticalContentRightPx: null,
                    placementOffsetXPx: 0,
                    placementOffsetYPx: 0,
                    cutterXPx: null,
                    inputWidthPx: 883,
                    inputHeightPx: 1335,
                    rotationDegrees: 0,
                    resamplePasses: 1,
                    rasterScaleLimited: false,
                },
            },
        ],
    };
}

interface IPendingPreview {
    identity: string;
    pageNumber: number;
    promise: Promise<TScanCleanupPreviewWireResult>;
    readyAtMs: number;
    resolve: () => void;
    reject: () => void;
}

/**
 * Stands in for createScanCleanupPreviewService over the IPC boundary: base
 * requests are identified by page and content, an identical request joins the
 * one already running instead of spawning again, a spawned request pushes its
 * page raster back before it renders anything, and a cancellation only aborts
 * the pages it was not told to retain.
 */
function previewBackend() {
    let pending: IPendingPreview[] = [];
    const rawListeners = new Set<(raw: IScanCleanupRawPreviewEvent) => void>();
    const identityOf = (request: IScanCleanupPreviewRequest) =>
        JSON.stringify([
            request.pageNumber,
            request.options,
            request.documentPrior ?? null,
            request.outputModeRecommendation ?? null,
            request.detail ?? null,
        ]);
    const preview = (request: IScanCleanupPreviewRequest) => {
        const identity = identityOf(request);
        const joined = pending.find((entry) => entry.identity === identity);
        if (joined) {
            return joined.promise;
        }
        // The service materializes the page raster and pushes it a whole
        // sidecar run before the cleaned outputs it eventually answers with.
        for (const listener of rawListeners) {
            listener({
                ownerId: request.ownerId,
                documentRevision: request.documentRevision,
                requestId: request.requestId,
                pageNumber: request.pageNumber,
                totalPages: TOTAL_PAGES,
                rawImageData: new Uint8Array(new ArrayBuffer(PAGE_BYTES)),
                rawWidthPx: 883,
                rawHeightPx: 1335,
            });
        }
        const settled = Promise.withResolvers<TScanCleanupPreviewWireResult>();
        const entry: IPendingPreview = {
            identity,
            pageNumber: request.pageNumber,
            readyAtMs: Date.now() + PREVIEW_MS,
            promise: settled.promise,
            resolve: () => {
                settled.resolve(previewResult(request.pageNumber, request.requestId));
            },
            // Cancellation answers the request; the service reports it as a
            // result so a page turn is not logged as a handler failure.
            reject: () => {
                settled.resolve({ canceled: true });
            },
        };
        pending.push(entry);
        return entry.promise;
    };
    const previewCalls = vi.fn(preview);
    const value: IScanCleanupCapability = {
        getSupport: () => FULL_SCAN_CLEANUP_SUPPORT,
        preview: previewCalls,
        cancelPreview: vi.fn(async (request: IScanCleanupPreviewCancelRequest) => {
            const retained = new Set(request.retainPages ?? []);
            const doomed = pending.filter((entry) => !retained.has(entry.pageNumber));
            pending = pending.filter((entry) => retained.has(entry.pageNumber));
            for (const entry of doomed) {
                entry.reject();
            }
            return doomed.length > 0;
        }),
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
        onPreviewRaw: vi.fn((listener: (raw: IScanCleanupRawPreviewEvent) => void) => {
            rawListeners.add(listener);
            return () => rawListeners.delete(listener);
        }),
        onJobState: vi.fn(),
        onDetectionJobState: vi.fn(),
        onSettingsChanged: vi.fn(),
    };
    return {
        capability: value,
        previewCalls,
        // Advances the virtual clock, settling every preview whose modelled cost
        // has elapsed and letting the awaiting composable run between each.
        async advanceBy(durationMs: number) {
            const until = Date.now() + durationMs;
            while (Date.now() < until) {
                const next = pending.filter((entry) => entry.readyAtMs <= until).sort((left, right) => left.readyAtMs - right.readyAtMs)[0];
                const target = Math.min(next?.readyAtMs ?? until, Date.now() + 25, until);
                vi.advanceTimersByTime(Math.max(0, target - Date.now()));
                for (let turn = 0; turn < 8; turn += 1) {
                    await Promise.resolve();
                }
                const due = pending.filter((entry) => entry.readyAtMs <= Date.now());
                pending = pending.filter((entry) => entry.readyAtMs > Date.now());
                for (const entry of due) {
                    entry.resolve();
                    for (let turn = 0; turn < 8; turn += 1) {
                        await Promise.resolve();
                    }
                }
            }
        },
    };
}

function mountPreviewSession(
    previewPage: Ref<number>,
    documentPriorByPage: Map<number, IScanCleanupDocumentPrior>,
    lifecycleKey?: Ref<string>,
    placementAnchorSummary?: Ref<IScanCleanupPlacementAnchorSummary | null>,
    resolvePlacementAnchorsForPage?: (pageNumber: number) => Promise<IScanCleanupPlacementAnchorCalibration | undefined>,
    initialPageAlignment: IScanCleanupOptions['pageAlignment'] = 'top-center',
    placementAnchorsByPage: TScanCleanupPlacementAnchorsByPage = new Map(),
    detectionResultStoreId: Ref<string | null> = ref(null),
    sourceAndRevision?: {
        detectionPending?: Ref<boolean>;
        documentCanvasSignature?: Ref<string>;
        documentRevision?: Ref<string>;
        layoutDetectionComplete?: Ref<boolean>;
        initialViewMode?: 'original' | 'cleaned';
        sourcePath?: Ref<string>;
    },
) {
    let session: ReturnType<typeof useScanCleanupPreviewSession> | null = null;
    const settings = reactive({
        ...scanCleanupOptions(),
        pageAlignment: initialPageAlignment,
    });
    const host = document.createElement('div');
    document.body.append(host);
    const app = createApp(
        defineComponent({
            setup() {
                session = useScanCleanupPreviewSession({
                    active: () => true,
                    authoritativeLayoutByPage: computed(() => new Map()),
                    ...(sourceAndRevision?.detectionPending === undefined ? {} : { detectionPending: sourceAndRevision.detectionPending }),
                    documentCanvasSignature: computed(() => sourceAndRevision?.documentCanvasSignature?.value ?? ''),
                    getPreviewPageEvidence: (pageNumber) => {
                        const documentPrior = documentPriorByPage.get(pageNumber);
                        return documentPrior === undefined ? undefined : { documentPrior };
                    },
                    documentRevision: computed(() => sourceAndRevision?.documentRevision?.value ?? 'revision-1'),
                    ...(sourceAndRevision?.initialViewMode === undefined ? {} : { initialViewMode: sourceAndRevision.initialViewMode }),
                    layoutDetectionComplete: computed(() => sourceAndRevision?.layoutDetectionComplete?.value ?? false),
                    lifecycleDocumentKey: computed(() => requireDocumentRef(`/docs/${lifecycleKey?.value ?? 'reference.pdf'}`)),
                    ownerId: 'owner-1',
                    ...(placementAnchorSummary === undefined ? {} : { placementAnchorSummary }),
                    detectionResultStoreId,
                    placementAnchorsByPage: computed(() => placementAnchorsByPage),
                    previewPage,
                    ...(resolvePlacementAnchorsForPage === undefined ? {} : { resolvePlacementAnchorsForPage }),
                    selectPage: (page) => {
                        previewPage.value = page;
                    },
                    settings,
                    sourcePath: computed(() => requireDocumentRef(sourceAndRevision?.sourcePath?.value ?? '/docs/reference.pdf')),
                    totalPages: computed(() => TOTAL_PAGES),
                });
                return () => h('div');
            },
        }),
    );
    app.mount(host);
    return {
        session: session!,
        settings,
        unmount() {
            app.unmount();
            host.remove();
        },
    };
}

describe('scan cleanup preview navigation', () => {
    beforeEach(() => {
        vi.useFakeTimers();
        vi.setSystemTime(0);
    });

    afterEach(() => {
        vi.useRealTimers();
        capability.value = null;
        cacheProbe.instances.length = 0;
    });

    it('lets the provisional preview finish through changing document geometry but still renders edits and the final plan', async () => {
        const backend = previewBackend();
        capability.value = backend.capability;
        const pending = ref(true);
        const complete = ref(false);
        const canvas = ref('canvas-0');
        const anchors = reactive(new Map([[100, { full: { yNormalized: 0.2 } }]]));
        const mounted = mountPreviewSession(ref(100), new Map(), undefined, undefined, undefined, 'ink', anchors, ref(null), {
            documentCanvasSignature: canvas,
            detectionPending: pending,
            layoutDetectionComplete: complete,
        });
        try {
            await backend.advanceBy(50);
            for (let step = 1; step <= 8; step += 1) {
                canvas.value = 'canvas-' + String(step);
                anchors.set(100, { full: { yNormalized: step / 10 } });
                await backend.advanceBy(500);
            }
            expect(backend.previewCalls).toHaveBeenCalledOnce();
            expect(mounted.session.result.value?.pageNumber).toBe(100);
            expect(mounted.session.resultCurrent.value).toBe(false);

            mounted.settings.thickness = 1;
            await backend.advanceBy(PREVIEW_MS + 500);
            expect(backend.previewCalls).toHaveBeenCalledTimes(2);
            expect(backend.previewCalls.mock.calls[1]![0].options.thickness).toBe(1);
            expect(backend.previewCalls.mock.calls[1]![0].placementAnchors?.full?.yNormalized).toBe(0.8);
            expect(mounted.session.resultCurrent.value).toBe(true);

            anchors.set(100, { full: { yNormalized: 0.9 } });
            complete.value = true;
            pending.value = false;
            await backend.advanceBy(PREVIEW_MS + 500);
            expect(backend.previewCalls).toHaveBeenCalledTimes(3);
            expect(backend.previewCalls.mock.calls[2]![0].layoutDetectionComplete).toBe(true);
            expect(backend.previewCalls.mock.calls[2]![0].placementAnchors?.full?.yNormalized).toBe(0.9);
            expect(mounted.session.resultCurrent.value).toBe(true);
        } finally {
            mounted.unmount();
        }
    });

    it('cancels in-flight work and discards results from a retired lifecycle', async () => {
        const backend = previewBackend();
        const retiredPreview = Promise.withResolvers<TScanCleanupPreviewWireResult>();
        const preview = vi.fn((_request: IScanCleanupPreviewRequest) => retiredPreview.promise);
        const cancelPreview = vi.fn(async () => true);
        capability.value = {
            ...backend.capability,
            preview,
            cancelPreview,
        };
        const lifecycleKey = ref('reference.pdf:0');
        const mounted = mountPreviewSession(ref(100), reactive(new Map()), lifecycleKey);
        vi.advanceTimersByTime(1);
        for (let turn = 0; turn < 8; turn += 1) {
            await Promise.resolve();
        }
        expect(preview).toHaveBeenCalledOnce();
        cancelPreview.mockClear();

        lifecycleKey.value = 'reference.pdf:1';
        await nextTick();

        expect(cancelPreview).toHaveBeenCalledWith(
            expect.objectContaining({
                sourcePdfPath: '/docs/reference.pdf',
                ownerId: 'owner-1',
                documentRevision: 'revision-1',
                invalidateRawCache: true,
            }),
        );
        const retiredResult = previewResult(100);
        if (retiredResult.canceled === true) {
            throw new Error('fixture unexpectedly canceled');
        }
        retiredPreview.resolve({
            ...retiredResult,
            rawImageData: new Uint8Array(new ArrayBuffer(PAGE_BYTES)),
        });
        for (let turn = 0; turn < 8; turn += 1) {
            await Promise.resolve();
        }

        expect(mounted.session.metadataByPage.size).toBe(0);
        expect(cacheProbe.instances[0]?.size).toBe(0);
        mounted.unmount();
    });

    it('does not place a store-backed page from the renderer window when its calibration is missing', async () => {
        // A failed calibration leaves the store without a summary and nothing
        // pending; the renderer's map covers only its retained window, so it
        // must not stand in for the document-wide calibration.
        const backend = previewBackend();
        capability.value = backend.capability;
        const mounted = mountPreviewSession(
            ref(100),
            reactive(new Map()),
            undefined,
            shallowRef<IScanCleanupPlacementAnchorSummary | null>(null),
            vi.fn(async () => undefined),
            'ink',
            new Map([[100, { full: { yNormalized: 0.1 } }]]),
            ref<string | null>('retained-store'),
        );
        await backend.advanceBy(PREVIEW_MS + 500);

        expect(
            backend.previewCalls.mock.calls.some(
                ([request]) => request.pageNumber === 100 && request.placementAnchors?.full?.yNormalized === 0.1,
            ),
        ).toBe(false);
        mounted.unmount();
    });

    it('rejects placement anchors returned for an older calibration identity', async () => {
        const backend = previewBackend();
        capability.value = backend.capability;
        const summary = shallowRef<IScanCleanupPlacementAnchorSummary | null>(placementAnchorSummary('detection-current'));
        const oldCalibration = Promise.withResolvers<IScanCleanupPlacementAnchorCalibration>();
        const resolvePlacementAnchorsForPage = vi.fn(async () => oldCalibration.promise);
        const mounted = mountPreviewSession(ref(100), reactive(new Map()), undefined, summary, resolvePlacementAnchorsForPage, 'ink');
        vi.advanceTimersByTime(0);
        await vi.waitFor(() => expect(resolvePlacementAnchorsForPage).toHaveBeenCalledOnce());

        summary.value!.identity.detectionSignature = 'detection-new';
        oldCalibration.resolve({
            summary: placementAnchorSummary('detection-current'),
            placementAnchors: { full: { yNormalized: 0.2 } },
        });
        for (let turn = 0; turn < 8; turn += 1) {
            await Promise.resolve();
        }

        expect(backend.previewCalls).not.toHaveBeenCalled();
        mounted.unmount();
    });

    it('drops a queued raw event without clearing the retained frame on cancel', async () => {
        const backend = previewBackend();
        let rawListener: ((raw: IScanCleanupRawPreviewEvent) => void) | null = null;
        capability.value = {
            ...backend.capability,
            onPreviewRaw: (listener) => {
                rawListener = listener;
                return backend.capability.onPreviewRaw(listener);
            },
        };
        const previewPage = ref(100);
        const mounted = mountPreviewSession(previewPage, reactive(new Map()));
        vi.advanceTimersByTime(1);
        for (let turn = 0; turn < 8; turn += 1) {
            await Promise.resolve();
        }
        expect(mounted.session.rawResult.value?.pageNumber).toBe(100);
        const [request] = backend.previewCalls.mock.calls.at(-1)!;

        const retainedRaw = mounted.session.rawResult.value;
        mounted.session.cancel();
        expect(mounted.session.rawResult.value).toBe(retainedRaw);

        // The IPC queue can still hold a raw event for the request that was
        // just cancelled; owner and revision both match, so only the retired
        // request ID distinguishes it from live work.
        rawListener!({
            ownerId: request.ownerId,
            documentRevision: request.documentRevision,
            requestId: request.requestId,
            pageNumber: request.pageNumber,
            totalPages: TOTAL_PAGES,
            rawImageData: new Uint8Array(new ArrayBuffer(PAGE_BYTES)),
            rawWidthPx: 883,
            rawHeightPx: 1335,
        });

        expect(mounted.session.rawResult.value).toBe(retainedRaw);
        mounted.unmount();
        capability.value = null;
    });

    it('never prefetches adjacent pages and joins previous cancellation before starting the next page', async () => {
        const backend = previewBackend();
        const cancelGate = Promise.withResolvers<boolean>();
        const cancelStarted = Promise.withResolvers<void>();
        const page101Started = Promise.withResolvers<void>();
        let holdNextCancel = false;
        const cancelCalls: IScanCleanupPreviewCancelRequest[] = [];
        capability.value = {
            ...backend.capability,
            preview: vi.fn((request) => {
                if (request.pageNumber === 101) {
                    page101Started.resolve();
                }
                return backend.capability.preview(request);
            }),
            cancelPreview: vi.fn((request: IScanCleanupPreviewCancelRequest) => {
                cancelCalls.push(request);
                if (holdNextCancel) {
                    holdNextCancel = false;
                    cancelStarted.resolve();
                    return cancelGate.promise;
                }
                return backend.capability.cancelPreview(request);
            }),
        };
        const previewPage = ref(100);
        const mounted = mountPreviewSession(previewPage, reactive(new Map()));
        try {
            await backend.advanceBy(PREVIEW_MS + 100);

            // Only the visible page was requested: no speculative neighbour prefetch.
            expect(backend.previewCalls.mock.calls.map(([req]) => req.pageNumber)).toEqual([100]);

            // Navigating to page 101 cancels without retainPages and waits for
            // cancellation retirement before issuing the next page's preview.
            holdNextCancel = true;
            previewPage.value = 101;
            await nextTick();
            vi.advanceTimersByTime(10);
            await cancelStarted.promise;
            expect(cancelCalls.at(-1)?.retainPages).toBeUndefined();
            expect(backend.previewCalls.mock.calls.map(([req]) => req.pageNumber)).toEqual([100]);

            cancelGate.resolve(true);
            await page101Started.promise;
            expect(backend.previewCalls.mock.calls.map(([req]) => req.pageNumber)).toEqual([100, 101]);
        } finally {
            cancelGate.resolve(true);
            mounted.unmount();
            capability.value = null;
        }
    });

    it('keeps the same-page raw raster in original mode across settings changes but clears it on page, source, or revision switch', async () => {
        const backend = previewBackend();
        capability.value = backend.capability;
        const previewPage = ref(100);
        const lifecycleKey = ref('doc-a.pdf:rev-1');
        const sourcePath = ref('/docs/doc-a.pdf');
        const documentRevision = ref('rev-1');
        const mounted = mountPreviewSession(
            previewPage,
            reactive(new Map()),
            lifecycleKey,
            undefined,
            undefined,
            'top-center',
            new Map(),
            ref(null),
            {
                documentRevision,
                initialViewMode: 'original',
                sourcePath,
            },
        );
        try {
            await backend.advanceBy(PREVIEW_MS + 100);
            const page100Raw = mounted.session.rawResult.value;
            expect(page100Raw?.pageNumber).toBe(100);

            // Same-page settings change (uncached threshold) in original mode must keep page 100's raw valid.
            mounted.settings.thickness = 2;
            await nextTick();
            expect(mounted.session.rawResult.value).toBe(page100Raw);

            // Switching to an uncached different page must clear the previous page's raw immediately.
            previewPage.value = 101;
            await nextTick();
            expect(mounted.session.rawResult.value).toBeNull();

            await backend.advanceBy(PREVIEW_MS + 700);
            expect(mounted.session.rawResult.value?.pageNumber).toBe(101);

            // Switching to a different source on the same page number must clear raw immediately.
            sourcePath.value = '/docs/doc-b.pdf';
            lifecycleKey.value = 'doc-b.pdf:rev-1';
            await nextTick();
            expect(mounted.session.rawResult.value).toBeNull();

            await backend.advanceBy(PREVIEW_MS + 700);
            expect(mounted.session.rawResult.value?.pageNumber).toBe(101);

            // Switching to a different revision of the same source and page must clear raw immediately.
            documentRevision.value = 'rev-2';
            lifecycleKey.value = 'doc-b.pdf:rev-2';
            await nextTick();
            expect(mounted.session.rawResult.value).toBeNull();
        } finally {
            mounted.unmount();
            capability.value = null;
        }
    });
});
