import type { TTranslateFn } from '@i18n-app';
// @vitest-environment happy-dom

import { afterEach, describe, expect, it, vi } from 'vitest';
import {
    createDocumentPageSourcePresentation,
    type IDocumentPageSourceVisualState,
} from '@app/modules/document-viewer/page-source-renderer/documentPageSourcePresentation';
import type { IDocumentPageSource, IDocumentRenderLease } from '@app/modules/document-viewer/public';
import type {
    IDocumentPageRenderAttempt,
    IDocumentViewerRenderSession,
} from '@app/modules/document-viewer/runtime/createDocumentViewerRenderCoordinator';
import { SerializableError } from '@contracts/serializableError';
import { requireDocumentRef } from '@contracts/documentRef';
import { createDocumentPageSlotRegistry } from '@app/modules/document-viewer/page-slots/createDocumentPageSlotRegistry';
import { createDocumentPageSourceOpenJob } from '@app/modules/document-viewer/page-source-renderer/documentPageSourceFeaturePackState';

function createCurrentTargetEvent(target: EventTarget): Event {
    const event = new Event('load');
    Object.defineProperty(event, 'currentTarget', {
        configurable: true,
        value: target,
    });
    return event;
}

function createPresentationHarness() {
    const documentRef = requireDocumentRef('/documents/scan.djvu');
    const viewport = document.createElement('div');
    Object.defineProperties(viewport, {
        clientHeight: { value: 600 },
        clientWidth: { value: 800 },
    });
    const page = document.createElement('section');
    page.dataset.testid = 'document-page-source-page';
    page.dataset.pageNumber = '1';
    const image = document.createElement('img');
    image.dataset.testid = 'document-page-source-image';
    image.dataset.documentLoadGeneration = '1';
    image.dataset.openSurfaceGeneration = '';
    image.dataset.pageRenderGeneration = '1';
    Object.defineProperties(image, {
        complete: { value: true },
        naturalWidth: { value: 100 },
    });
    page.append(image);
    viewport.append(page);
    document.body.append(viewport);
    const fence = Object.freeze({
        documentRevision: 'revision-a',
        loadGeneration: 1,
        openSurfaceGeneration: null,
        src: documentRef,
    });
    const openJob = createDocumentPageSourceOpenJob();
    const oldRelease = vi.fn();
    const oldUnsubscribeInvalidation = vi.fn();
    let invalidateOldLease = () => {};
    const oldLease: IDocumentRenderLease = {
        bytes: 40_000,
        heightPx: 100,
        onInvalidated(listener) {
            invalidateOldLease = listener;
            return oldUnsubscribeInvalidation;
        },
        release: oldRelease,
        surface: 'old-surface',
        widthPx: 100,
    };
    let resolveReplacement!: (lease: IDocumentRenderLease) => void;
    const replacement = new Promise<IDocumentRenderLease>((resolve) => {
        resolveReplacement = resolve;
    });
    const source: IDocumentPageSource = {
        dispose: vi.fn(),
        documentRef,
        getPageMetrics: vi.fn(async () => ({
            heightPoints: 100,
            rotation: 0 as const,
            widthPoints: 100,
        })),
        kind: 'djvu',
        pageCount: 1,
        renderPage: vi.fn(() => replacement),
    };
    let nextRenderGeneration = 1;
    const renderSession: IDocumentViewerRenderSession = {
        ownerId: 'presentation-test',
        pageSlots: createDocumentPageSlotRegistry().createOwner('presentation-test'),
        resolveMountedPages: () => [],
        dispose: vi.fn(),
        releasePage: vi.fn(),
        runPageRender: async <T>(pageNumber: number, render: (attempt: IDocumentPageRenderAttempt) => Promise<T>) => {
            const attempt = {
                pageNumber,
                requestId: ++nextRenderGeneration,
            };
            return {
                committed: true,
                attempt,
                value: await render(attempt),
            };
        },
    };
    const renderMountedPages = vi.fn(async () => {});
    const emit = vi.fn();
    const scheduleRender = vi.fn();
    let pageScale = 2;
    let availableSurfaceBytes = 0;
    const presentation = createDocumentPageSourcePresentation({
        t: ((key: string) => (key === 'common.pageRenderFailed' ? 'Could not render this page' : key)) as TTranslateFn,
        chassisAuthority: null,
        emit,
        ensureExactPageMetric: vi.fn(async () => ({
            heightPoints: 100,
            rotation: 0 as const,
            widthPoints: 100,
        })),
        flushMetricPublication: vi.fn(),
        getOpeningTarget: () => null,
        isFenceCurrent: (candidate) => candidate === fence,
        openSurfaceRenderOwner: undefined,
        readAvailableSurfaceBytes: () => availableSurfaceBytes,
        readContinuousScroll: () => false,
        readCurrentPage: () => 1,
        readFence: () => fence,
        readIsActive: () => true,
        readOpenJob: () => openJob,
        readMetric: () => ({
            heightPoints: 100,
            rotation: 0,
            widthPoints: 100,
        }),
        readPageScale: () => pageScale,
        readPixelRatio: () => 1,
        readRenderDemand: () => ({
            bufferPages: [],
            residentPages: [1],
            visiblePages: [1],
        }),
        readSource: () => source,
        readViewport: () => viewport,
        readViewportScrollDirection: () => 0,
        renderSession,
        scheduleRender,
    });
    const state: IDocumentPageSourceVisualState = reactive({
        downgraded: false,
        error: null,
        failurePresentation: null,
        generation: 1,
        grantedWidthPx: 100,
        lease: oldLease,
        priority: 'navigation',
        ready: true,
        retryCount: 0,
        unsubscribeInvalidation: null,
        downgradedAvailableBytes: null,
        widthPx: 100,
    });
    presentation.pageStates.set(1, state);
    return {
        emit,
        fence,
        image,
        invalidateOldLease: () => invalidateOldLease(),
        oldLease,
        oldRelease,
        oldUnsubscribeInvalidation,
        presentation,
        page,
        renderMountedPages,
        resolveReplacement,
        scheduleRender,
        setAvailableSurfaceBytes: (value: number) => {
            availableSurfaceBytes = value;
        },
        setPageScale: (value: number) => {
            pageScale = value;
        },
        source,
        viewport,
    };
}

describe('document page-source presentation lifecycle', () => {
    afterEach(() => {
        document.body.innerHTML = '';
        vi.restoreAllMocks();
    });

    it('retains a painted lease through restore until its replacement commits', async () => {
        const harness = createPresentationHarness();
        let resolveDecode!: () => void;
        vi.spyOn(HTMLImageElement.prototype, 'decode').mockImplementation(
            () =>
                new Promise((resolve) => {
                    resolveDecode = resolve;
                }),
        );
        const transition = {
            fence: harness.fence,
            isCurrent: () => true,
            kind: 'restore' as const,
        };
        const restore = harness.presentation.restore(transition, {
            measureViewport: vi.fn(),
            renderMountedPages: harness.renderMountedPages,
            restoreViewport: vi.fn(),
        });
        await vi.waitFor(() => expect(harness.source.renderPage).toHaveBeenCalledOnce());
        expect(harness.oldRelease).not.toHaveBeenCalled();
        expect(harness.presentation.pageStates.get(1)?.lease?.surface).toBe(harness.oldLease.surface);

        const replacementLease: IDocumentRenderLease = {
            bytes: 160_000,
            heightPx: 200,
            release: vi.fn(),
            surface: 'replacement-surface',
            widthPx: 200,
        };
        harness.resolveReplacement(replacementLease);
        const replacementImage = await vi.waitFor(() => {
            const candidate = harness.page.querySelector<HTMLImageElement>('[data-page-source-candidate]');
            expect(candidate?.isConnected).toBe(true);
            return candidate!;
        });
        expect(harness.oldRelease).not.toHaveBeenCalled();
        expect(harness.presentation.pageStates.get(1)?.lease?.surface).toBe(harness.oldLease.surface);
        Object.defineProperties(replacementImage, {
            complete: {
                configurable: true,
                value: true,
            },
            naturalWidth: {
                configurable: true,
                value: 200,
            },
        });
        resolveDecode();
        await restore;

        expect(harness.oldRelease).toHaveBeenCalledOnce();
        expect(harness.presentation.pageStates.get(1)?.lease?.surface).toBe(replacementLease.surface);
        expect(replacementImage.isConnected).toBe(true);
        expect(harness.presentation.getVisual(1)).toBe('fresh');
        expect(harness.renderMountedPages).toHaveBeenCalledOnce();
    });

    it('ignores an old lease invalidation during the replacement commit window', async () => {
        const harness = createPresentationHarness();
        const renderPage = vi.mocked(harness.source.renderPage);
        renderPage.mockResolvedValueOnce(harness.oldLease);
        harness.presentation.beginSourceGeneration();
        harness.oldRelease.mockClear();

        await harness.presentation.renderPage(1);
        harness.image.dataset.pageRenderGeneration = '2';
        await harness.presentation.handleSurfaceLoad(1, 'old-surface', createCurrentTargetEvent(harness.image));
        expect(harness.presentation.pageStates.get(1)?.ready).toBe(true);

        let resolveDecode!: () => void;
        vi.spyOn(HTMLImageElement.prototype, 'decode').mockImplementation(
            () =>
                new Promise((resolve) => {
                    resolveDecode = resolve;
                }),
        );
        const replacementUnsubscribe = vi.fn();
        const replacementRelease = vi.fn();
        const replacementLease: IDocumentRenderLease = {
            bytes: 360_000,
            heightPx: 300,
            onInvalidated: vi.fn(() => {
                harness.invalidateOldLease();
                return replacementUnsubscribe;
            }),
            release: replacementRelease,
            surface: 'replacement-surface',
            widthPx: 300,
        };
        harness.setPageScale(3);
        const replacementRender = harness.presentation.renderPage(1);
        await vi.waitFor(() => expect(renderPage).toHaveBeenCalledTimes(2));
        harness.resolveReplacement(replacementLease);
        const replacementImage = await vi.waitFor(() => {
            const candidate = harness.page.querySelector<HTMLImageElement>('[data-page-source-candidate]');
            expect(candidate?.dataset.pageRenderGeneration).toBe('3');
            return candidate!;
        });
        Object.defineProperties(replacementImage, {
            complete: {
                configurable: true,
                value: true,
            },
            naturalWidth: {
                configurable: true,
                value: 300,
            },
        });
        resolveDecode();
        await replacementRender;

        const state = harness.presentation.pageStates.get(1);
        expect(state?.lease).toBe(replacementLease);
        expect(state?.ready).toBe(true);
        expect(replacementImage.isConnected).toBe(true);
        expect(harness.oldUnsubscribeInvalidation).toHaveBeenCalledOnce();
        expect(harness.oldRelease).toHaveBeenCalledOnce();
        expect(replacementRelease).not.toHaveBeenCalled();
        expect(replacementUnsubscribe).not.toHaveBeenCalled();
    });

    it('presents a raster-limit refusal and keeps the page failed on another render request', async () => {
        const harness = createPresentationHarness();
        const render = vi.mocked(harness.source.renderPage);
        const refusal = new SerializableError({
            code: 'djvu-raster-limit',
            message: 'DjVu page 1 (10000x8001) exceeds the browser full-resolution raster budget',
        });
        render.mockRejectedValue(refusal);
        harness.presentation.beginSourceGeneration();

        await harness.presentation.renderPage(1);
        expect(harness.presentation.pageStates.get(1)?.error).toBe('Could not render this page');
        expect(harness.emit).toHaveBeenCalledWith('loadError', refusal);

        // Another render request leaves the refused page failed.
        await harness.presentation.renderPage(1);
        expect(harness.presentation.pageStates.get(1)?.error).toBe('Could not render this page');
    });

    it('keeps canceled renders pending when the transport rejects with an ordinary error', async () => {
        const harness = createPresentationHarness();
        harness.presentation.beginSourceGeneration();
        vi.mocked(harness.source.renderPage).mockImplementation(
            ({ signal }) =>
                new Promise((_resolve, reject) => {
                    signal.addEventListener('abort', () => reject(new Error('DjVu conversion canceled')), { once: true });
                }),
        );

        for (let attempt = 1; attempt <= 3; attempt += 1) {
            const render = harness.presentation.renderPage(1);
            await vi.waitFor(() => expect(harness.source.renderPage).toHaveBeenCalledTimes(attempt));
            harness.presentation.renderControllers.get(1)?.abort();
            await render;
        }

        expect(harness.presentation.pageStates.get(1)?.retryCount).toBe(0);
        expect(harness.presentation.getVisual(1)).toBe('skeleton');
        expect(harness.presentation.getVisualFailurePresentation(1)).toBeNull();
        expect(harness.emit).not.toHaveBeenCalledWith('loadError', expect.anything());
    });

    it('ignores a stale failed attempt after a source generation reset', async () => {
        const harness = createPresentationHarness();
        harness.presentation.beginSourceGeneration();
        let rejectRender!: (error: Error) => void;
        vi.mocked(harness.source.renderPage).mockImplementation(
            () =>
                new Promise((_resolve, reject) => {
                    rejectRender = reject;
                }),
        );
        const render = harness.presentation.renderPage(1);
        await vi.waitFor(() => expect(harness.source.renderPage).toHaveBeenCalledOnce());

        harness.presentation.beginSourceGeneration();
        rejectRender(new Error('stale render failure'));
        await render;

        expect(harness.presentation.pageStates.get(1)).toBeUndefined();
        expect(harness.emit).not.toHaveBeenCalledWith('loadError', expect.anything());
    });

    it('reuses identical capped DjVu surfaces across consecutive high-zoom steps with zero repeated renders', async () => {
        const harness = createPresentationHarness();
        const cappedWidth = 250;
        harness.source.resolveEffectiveRenderWidthPx = vi.fn((_pageNumber: number, requestedWidthPx: number) =>
            Math.min(cappedWidth, requestedWidthPx),
        );
        const cappedRelease = vi.fn();
        const cappedLease: IDocumentRenderLease = {
            bytes: cappedWidth * cappedWidth * 4,
            heightPx: cappedWidth,
            release: cappedRelease,
            surface: 'blob:capped-surface',
            widthPx: cappedWidth,
        };
        const renderPage = vi.mocked(harness.source.renderPage);
        renderPage.mockResolvedValue(cappedLease);
        harness.presentation.beginSourceGeneration();

        // First high-zoom step (3x -> 300 requested -> 250 effective cap) renders once.
        harness.setPageScale(3);
        await harness.presentation.renderPage(1);
        expect(renderPage).toHaveBeenCalledTimes(1);
        expect(renderPage).toHaveBeenLastCalledWith(
            expect.objectContaining({
                pageNumber: 1,
                widthPx: cappedWidth,
            }),
        );
        harness.image.dataset.pageRenderGeneration = String(harness.presentation.pageStates.get(1)?.generation);
        await harness.presentation.handleSurfaceLoad(1, cappedLease.surface as string, createCurrentTargetEvent(harness.image));
        expect(harness.presentation.getVisual(1)).toBe('fresh');

        // Consecutive higher zoom steps (4x -> 400, 6x -> 600, 10x -> 1000) all resolve to 250 effective px
        // and reuse the committed surface with zero additional decodes or PNG encodes.
        for (const nextScale of [4, 6, 10]) {
            harness.setPageScale(nextScale);
            await harness.presentation.renderPage(1);
        }
        expect(renderPage).toHaveBeenCalledTimes(1);
        expect(cappedRelease).not.toHaveBeenCalled();

        harness.presentation.dispose();
        expect(cappedRelease).toHaveBeenCalledOnce();
    });

    it('reconsiders a downgraded DjVu lease once headroom improves without looping under unchanged pressure', async () => {
        const harness = createPresentationHarness();
        const renderPage = vi.mocked(harness.source.renderPage);
        const downgradedRelease = vi.fn();
        const fullRelease = vi.fn();
        const downgradedLease: IDocumentRenderLease = {
            bytes: 140 * 140 * 4,
            heightPx: 140,
            widthPx: 140,
            downgraded: true,
            release: downgradedRelease,
            surface: 'blob:downgraded-140',
        };
        const fullLease: IDocumentRenderLease = {
            bytes: 300 * 300 * 4,
            heightPx: 300,
            widthPx: 300,
            release: fullRelease,
            surface: 'blob:full-300',
        };
        vi.spyOn(HTMLImageElement.prototype, 'decode').mockResolvedValue(undefined);
        renderPage.mockResolvedValueOnce(downgradedLease).mockResolvedValueOnce(fullLease);
        harness.presentation.beginSourceGeneration();

        // First render at 3x (300 px) under pressure (100 KB free) commits a downgraded 140 px lease.
        harness.setAvailableSurfaceBytes(100_000);
        harness.setPageScale(3);
        await harness.presentation.renderPage(1);
        harness.image.dataset.pageRenderGeneration = String(harness.presentation.pageStates.get(1)?.generation);
        await harness.presentation.handleSurfaceLoad(1, downgradedLease.surface as string, createCurrentTargetEvent(harness.image));
        expect(harness.presentation.pageStates.get(1)?.downgraded).toBe(true);
        expect(harness.presentation.pageStates.get(1)?.grantedWidthPx).toBe(140);

        // Immediate pass while pressure is still unchanged must NOT loop or exhaust upgrade eligibility.
        await harness.presentation.renderPage(1);
        expect(renderPage).toHaveBeenCalledTimes(1);

        // Once headroom frees up (500 KB free), a render pass upgrades the downgraded 140 px lease to 300 px.
        harness.setAvailableSurfaceBytes(500_000);
        await harness.presentation.renderPage(1);
        expect(renderPage).toHaveBeenCalledTimes(2);
        expect(harness.presentation.pageStates.get(1)?.downgraded).toBe(false);
        expect(harness.presentation.pageStates.get(1)?.grantedWidthPx).toBe(300);
        expect(downgradedRelease).toHaveBeenCalledOnce();

        // Once upgraded to full 300 px, subsequent passes reuse the full bitmap.
        await harness.presentation.renderPage(1);
        expect(renderPage).toHaveBeenCalledTimes(2);
        harness.presentation.dispose();
        expect(fullRelease).toHaveBeenCalledOnce();
    });
});
