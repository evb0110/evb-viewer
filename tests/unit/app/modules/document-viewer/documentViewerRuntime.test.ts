// @vitest-environment happy-dom

import { afterEach, describe, expect, it, vi } from 'vitest';
import { ref } from 'vue';
import { createDocumentViewerRuntime } from '@app/modules/document-viewer/runtime/documentViewerRuntime';
import { createDocumentOpenSurfaceSession } from '@app/modules/document-viewer/runtime/documentOpenSurfaceSession';
import { createPageNavigationRequest } from '@app/modules/document-viewer/navigation/documentNavigationRequest';
import type { IDocumentPageSource } from '@app/modules/document-viewer/source/documentPageSource';
import { observeDocumentViewportWheelInteraction } from '@app/modules/document-viewer/runtime/documentViewportWritePort';
import { requireDocumentRef } from '@contracts/documentRef';

function createSource(kind: 'pdf' | 'djvu', pageCount: number): IDocumentPageSource {
    return {
        kind,
        documentRef: requireDocumentRef(`/document.${kind}`),
        pageCount,
        getPageMetrics: async () => ({
            widthPoints: 612,
            heightPoints: 792,
            rotation: 0,
        }),
        renderPage: async () => {
            throw new Error('Not used by the authority contract');
        },
        dispose() {},
    };
}

function wheelPacket(timeStamp: number, deltaY = 40, deltaX = 0, cancelable = false) {
    const packet = {
        timeStamp,
        deltaX,
        deltaY,
        cancelable,
        defaultPrevented: false,
        preventDefault: vi.fn(() => {
            packet.defaultPrevented = packet.cancelable;
        }),
    };
    return packet;
}

function scrollInteraction(timeStamp: number, deltaY = 40, deltaX = 0, cancelable = false) {
    return {
        intent: 'scroll' as const,
        deltaPx: deltaY,
        event: wheelPacket(timeStamp, deltaY, deltaX, cancelable),
    };
}

function createViewportContainer() {
    const container = document.createElement('div');
    // Keep the detached test viewport unbounded so the write port receives
    // the authored coordinates instead of happy-dom's zero-size geometry.
    Object.defineProperties(container, {
        scrollHeight: {
            configurable: true,
            value: Number.POSITIVE_INFINITY,
        },
        scrollWidth: {
            configurable: true,
            value: Number.POSITIVE_INFINITY,
        },
    });
    return container;
}

describe('document viewer chassis authority', () => {
    afterEach(() => {
        document.body.replaceChildren();
    });

    it('scopes opening-page elements to a unique chassis instance', () => {
        const first = createDocumentViewerRuntime(ref('djvu'));
        const second = createDocumentViewerRuntime(ref('djvu'));
        const element = document.createElement('div');

        expect(first.instanceId).not.toBe(second.instanceId);
        expect(first.openingPageElement.value).toBeNull();
        first.bindOpeningPageElement(element);
        expect(first.openingPageElement.value).toBe(element);
        expect(second.openingPageElement.value).toBeNull();
        first.bindOpeningPageElement(null);
        expect(first.openingPageElement.value).toBeNull();
    });

    it('derives opening-page visual state from current surface commits and rejects stale generations or wrong pages', () => {
        const authority = createDocumentViewerRuntime(ref('djvu'));
        expect(authority.openingPageVisual.value).toBe('none');
        const generation = authority.openSurface.begin(
            {
                documentId: '/documents/scan.djvu',
                documentRevision: 'revision-1',
            },
            null,
            3,
        );
        expect(authority.openingPageVisual.value).toBe('skeleton');
        expect(authority.openSurface.metadataReady(5)).toBe(true);
        expect(
            authority.openSurface.commitGeometry(generation, {
                width: 600,
                height: 800,
                margin: 20,
            }),
        ).toBe(true);
        expect(
            authority.openSurface.commitOpeningPageFrame(generation - 1, {
                generation: generation - 1,
                ownerId: 'chassis-owner',
                pageNumber: 3,
                intentKey: 'fit-width:1',
                style: {
                    width: '600px',
                    height: '800px',
                },
            }),
        ).toBe(false);
        expect(
            authority.openSurface.commitOpeningPageFrame(generation, {
                generation,
                ownerId: 'chassis-owner',
                pageNumber: 3,
                intentKey: 'fit-width:1',
                style: {
                    width: '600px',
                    height: '800px',
                },
            }),
        ).toBe(true);
        const element = document.createElement('div');
        element.dataset.openSurfaceFrameOwner = 'chassis-owner';
        element.dataset.openSurfaceGeneration = String(generation);
        element.dataset.pageNumber = '3';
        document.body.append(element);
        authority.bindOpeningPageElement(element);

        expect(
            authority.openSurface.createRenderFence({
                generation: generation - 1,
                documentRevision: 'revision-1',
                renderVersion: 1,
                requestId: 1,
                pageNumber: 3,
            }),
        ).toBeNull();
        expect(
            authority.openSurface.createRenderFence({
                generation,
                documentRevision: 'revision-1',
                renderVersion: 1,
                requestId: 1,
                pageNumber: 2,
            }),
        ).toBeNull();
        expect(authority.openingPageVisual.value).toBe('skeleton');

        const fence = authority.openSurface.createRenderFence({
            generation,
            documentRevision: 'revision-1',
            renderVersion: 1,
            requestId: 1,
            pageNumber: 3,
        });
        expect(fence).not.toBeNull();
        expect(authority.openSurface.commitCanvas(fence!)).toBe(true);
        expect(
            authority.openSurface.commitViewport({
                generation,
                documentRevision: 'revision-1',
                viewportIntentId: fence!.viewportIntentId,
                documentGeometryRevision: 1,
                interactionEpoch: 0,
                pageNumber: 3,
                left: 0,
                top: 0,
            }),
        ).toBe(true);
        expect(authority.openingPageVisual.value).toBe('fresh');

        authority.openSurface.begin({
            documentId: '/documents/next.djvu',
            documentRevision: 'revision-2',
        });
        expect(authority.openingPageVisual.value).toBe('skeleton');
        authority.openSurface.reset();
        expect(authority.openingPageVisual.value).toBe('none');
    });

    it('keeps one navigation, page-slot, and surface-budget authority across PDF and DjVu sources', async () => {
        const sourceKind = ref<'pdf' | 'djvu'>('pdf');
        const openSurface = createDocumentOpenSurfaceSession();
        openSurface.begin({
            documentId: 'scan.pdf',
            documentRevision: 'revision-1',
        });
        const authority = createDocumentViewerRuntime(sourceKind, openSurface);
        const originalSlots = authority.pageSlots;
        const originalBudget = authority.surfaceBudget;
        const originalViewportWritePort = authority.viewportWritePort;
        authority.bindSource(createSource('pdf', 12));

        const request = createPageNavigationRequest(7, 'toolbar');
        const ticket = authority.navigate(request);
        expect(ticket).not.toBeNull();
        expect(ticket?.request).toEqual(request);
        expect(authority.currentPage.value).toBe(1);
        expect(authority.navigationPage.value).toBe(7);
        authority.pageSlots.markMounted(7);
        authority.observePage(7);

        sourceKind.value = 'djvu';
        authority.bindSource(createSource('djvu', 12));

        expect(authority.sourceKind.value).toBe('djvu');
        expect(authority.currentPage.value).toBe(7);
        expect(authority.pageSlots).toBe(originalSlots);
        expect(authority.pageSlots.isMounted(7)).toBe(true);
        expect(authority.surfaceBudget).toBe(originalBudget);
        expect(authority.viewportWritePort).toBe(originalViewportWritePort);
    });

    it('fences pending viewport writes by the bound source', () => {
        const openSurface = createDocumentOpenSurfaceSession();
        const generation = openSurface.begin({
            documentId: 'scan.pdf',
            documentRevision: 'revision-1',
        });
        const authority = createDocumentViewerRuntime(ref('pdf'), openSurface);
        const port = authority.viewportWritePort;
        const container = createViewportContainer();
        const first = createSource('pdf', 5);
        authority.bindSource(first);
        openSurface.metadataReady(5);
        openSurface.commitGeometry(generation, {
            width: 612,
            height: 792,
            margin: 20,
        });
        const fence = openSurface.createRenderFence({
            generation,
            documentRevision: 'revision-1',
            renderVersion: 1,
            requestId: 1,
            pageNumber: 1,
        })!;
        openSurface.commitCanvas(fence);
        openSurface.commitViewport({
            generation,
            documentRevision: 'revision-1',
            viewportIntentId: fence.viewportIntentId,
            documentGeometryRevision: 1,
            interactionEpoch: 0,
            pageNumber: 1,
            left: 0,
            top: 0,
        });
        openSurface.markReady(fence);
        expect(
            openSurface.prepareRevisionSwap(
                {
                    documentId: 'scan.pdf',
                    documentRevision: 'revision-2',
                },
                1,
                [1],
            ),
        ).toBe(true);

        // Unbinding during an in-place revision swap keeps the mounted
        // source, so a write begun before it still lands.
        const duringSwap = port.beginIntent('restore-during-swap');
        authority.bindSource(null);
        expect(authority.source.value).toBe(first);
        expect(
            port.apply(container, {
                intent: duringSwap,
                reason: 'restore-during-swap',
                top: 100,
            }),
        ).toBe(true);

        // A reload unbinds and binds a new source; older writes are stale.
        const beforeReload = port.beginIntent('restore-before-reload');
        authority.bindSource(createSource('pdf', 5));
        expect(
            port.apply(container, {
                intent: beforeReload,
                reason: 'restore-before-reload',
                top: 200,
            }),
        ).toBe(false);
        expect(container.scrollTop).toBe(100);
    });

    it('clears an authored scroll origin for physical wheel input but preserves it for zoom', () => {
        const authority = createDocumentViewerRuntime(ref('pdf'));
        const container = createViewportContainer();

        authority.viewportWritePort.apply(container, {
            intent: authority.viewportWritePort.beginIntent('navigate:7'),
            reason: 'navigation',
            top: 700,
        });

        expect(authority.viewportWritePort.consumeAuthorityScroll(container)).toBe(true);
        expect(authority.viewportWritePort.consumeAuthorityScroll(container)).toBe(true);

        const staleAfterWheel = authority.viewportWritePort.beginIntent('resize-restore');
        observeDocumentViewportWheelInteraction(authority.viewportWritePort, scrollInteraction(0), container);
        expect(authority.viewportWritePort.consumeAuthorityScroll(container)).toBe(false);
        expect(
            authority.viewportWritePort.apply(container, {
                intent: staleAfterWheel,
                reason: 'stale-after-wheel',
                top: 725,
            }),
        ).toBe(false);

        const zoomIntent = authority.viewportWritePort.beginIntent('zoom-anchor-restore');
        expect(
            authority.viewportWritePort.apply(container, {
                intent: zoomIntent,
                reason: 'zoom-anchor',
                top: 730,
            }),
        ).toBe(true);
        observeDocumentViewportWheelInteraction(
            authority.viewportWritePort,
            {
                ...scrollInteraction(16),
                intent: 'zoom',
            },
            container,
        );
        expect(authority.viewportWritePort.consumeAuthorityScroll(container)).toBe(true);
    });

    describe('a command issued during a fling', () => {
        afterEach(() => {
            vi.useRealTimers();
        });

        function scrollPacket(port: ReturnType<typeof createDocumentViewerRuntime>['viewportWritePort'], timeStamp: number, deltaY = 40) {
            return observeDocumentViewportWheelInteraction(port, scrollInteraction(timeStamp, deltaY));
        }

        it('outlives the inertial tail and lands where it aimed', () => {
            vi.useFakeTimers();
            const port = createDocumentViewerRuntime(ref('pdf')).viewportWritePort;
            const container = createViewportContainer();

            expect(scrollPacket(port, 0)).toBe('user-input');
            expect(scrollPacket(port, 16)).toBe('user-input');
            port.fenceCommandAgainstLiveGesture(30);
            const navigation = port.beginIntent('navigate:734');

            expect(port.userScrollSuppressed.value).toBe(true);
            expect(scrollPacket(port, 32, 38)).toBe('command-residue');
            // Chromium coalesces packets under load, so a tail packet can be
            // larger than the one before it without being a new gesture.
            expect(scrollPacket(port, 96, 140)).toBe('command-residue');
            expect(port.isCommandResidueLive()).toBe(true);
            expect(
                port.apply(container, {
                    intent: navigation,
                    reason: 'navigation',
                    top: 700,
                }),
            ).toBe(true);
        });
    });

    it('resets a stale viewport offset synchronously when a document generation begins', () => {
        const openSurface = createDocumentOpenSurfaceSession();
        const authority = createDocumentViewerRuntime(ref('pdf'), openSurface);
        const container = createViewportContainer();
        container.scrollLeft = 7;
        container.scrollTop = 4;
        authority.bindViewportElement(container);

        openSurface.begin({
            documentId: 'scan.pdf',
            documentRevision: 'open-intent:1',
        });

        expect(container.scrollLeft).toBe(0);
        expect(container.scrollTop).toBe(0);
        expect(authority.viewportWritePort.consumeAuthorityScroll(container)).toBe(true);
    });

    it('rejects stale continuations after supersession, user input, and source revision changes', () => {
        const authority = createDocumentViewerRuntime(ref('pdf'));
        const container = createViewportContainer();
        const staleByIntent = authority.viewportWritePort.beginIntent('navigate:old');
        const current = authority.viewportWritePort.beginIntent('navigate:new');

        expect(
            authority.viewportWritePort.apply(container, {
                intent: staleByIntent,
                reason: 'late-old-navigation',
                top: 100,
            }),
        ).toBe(false);
        expect(
            authority.viewportWritePort.apply(container, {
                intent: current,
                reason: 'latest-navigation',
                top: 200,
            }),
        ).toBe(true);
        expect(container.scrollTop).toBe(200);

        const staleByInteraction = authority.viewportWritePort.beginIntent('resize-restore');
        authority.viewportWritePort.observeUserScroll(container);
        expect(
            authority.viewportWritePort.apply(container, {
                intent: staleByInteraction,
                reason: 'late-resize',
                top: 300,
            }),
        ).toBe(false);

        const staleByDocument = authority.viewportWritePort.beginIntent('document-a-restore');
        authority.bindSource(createSource('pdf', 4));
        expect(
            authority.viewportWritePort.apply(container, {
                intent: staleByDocument,
                reason: 'late-document-a',
                top: 400,
            }),
        ).toBe(false);
        expect(container.scrollTop).toBe(200);
    });

    it('rebinds feature presentation and events without replacing the chassis viewport', () => {
        const authority = createDocumentViewerRuntime(ref('pdf'));
        const container = createViewportContainer();
        const received: string[] = [];
        const interaction = {
            deltaPx: 120,
            event: new WheelEvent('wheel'),
            intent: 'platform-scroll' as const,
        };
        authority.bindViewportElement(container);

        const releasePdf = authority.bindViewportFeature({
            getClass: () => 'pdfViewer',
            getStyle: () => ({ zoom: 2 }),
            events: { scroll: () => received.push('pdf') },
            wheel: (value) => received.push(`pdf-${value.intent}`),
        });
        authority.dispatchViewportEvent('scroll');
        authority.dispatchViewportWheel(interaction);
        expect(authority.viewportElement.value).toBe(container);
        expect(authority.viewportClass.value).toBe('pdfViewer');

        releasePdf();
        authority.bindViewportFeature({
            getClass: () => 'document-source-viewer',
            getStyle: () => ({}),
            events: { scroll: () => received.push('djvu') },
            wheel: (value) => received.push(`djvu-${value.intent}`),
        });
        authority.dispatchViewportEvent('scroll');
        authority.dispatchViewportWheel(interaction);

        expect(authority.viewportElement.value).toBe(container);
        expect(authority.viewportClass.value).toBe('document-source-viewer');
        expect(received).toEqual(['pdf', 'pdf-platform-scroll', 'djvu', 'djvu-platform-scroll']);
    });

    it('rejects a feature pack that attempts to bind a source of the wrong kind', () => {
        const authority = createDocumentViewerRuntime(ref('pdf'));

        expect(() => authority.bindSource(createSource('djvu', 3))).toThrow('Cannot bind djvu source to pdf chassis');
    });

    it('clamps the physical navigation cursor after the source page count is known', () => {
        const openSurface = createDocumentOpenSurfaceSession();
        openSurface.begin({
            documentId: 'scan.djvu',
            documentRevision: 'revision-1',
        });
        const authority = createDocumentViewerRuntime(ref('djvu'), openSurface);

        const pending = authority.navigate(createPageNavigationRequest(20, 'toolbar'));
        expect(pending).not.toBeNull();
        expect(authority.currentPage.value).toBe(1);
        expect(authority.navigationPage.value).toBe(20);

        authority.bindSource(createSource('djvu', 8));
        expect(authority.currentPage.value).toBe(1);
        expect(authority.navigationPage.value).toBe(8);
        expect(pending?.request.target).toEqual({
            kind: 'page',
            page: 20,
        });
        expect(openSurface.navigationTicket.value?.signal).toBe(pending?.signal);
        expect(openSurface.navigationTicket.value?.request.target).toEqual({
            kind: 'page',
            page: 8,
        });
        expect(openSurface.isNavigationCurrent(pending!)).toBe(true);

        expect(authority.navigate(createPageNavigationRequest(-4, 'toolbar'))).toBeNull();
        expect(authority.navigationPage.value).toBe(8);
        authority.observePage(8);
        expect(authority.currentPage.value).toBe(8);
    });

    it('mounts on the latest opening-session intent while keeping physical page separate', () => {
        const openSurface = createDocumentOpenSurfaceSession();
        openSurface.begin({
            documentId: 'scan.pdf',
            documentRevision: 'revision-1',
        });
        for (let page = 2; page <= 6; page += 1) {
            openSurface.navigate(createPageNavigationRequest(page, 'toolbar'));
        }

        const authority = createDocumentViewerRuntime(ref('pdf'), openSurface);

        expect(openSurface.viewportSession.value.requestedPage).toBe(6);
        expect(authority.currentPage.value).toBe(1);
        expect(authority.navigationPage.value).toBe(6);
        expect(authority.navigationTicket.value?.request.target).toEqual({
            kind: 'page',
            page: 6,
        });
        authority.observePage(6);
        expect(authority.currentPage.value).toBe(6);
    });

    it('replays the full target through a renderer bind without replacing the visible page', () => {
        const openSurface = createDocumentOpenSurfaceSession();
        openSurface.begin({
            documentId: 'scan.pdf',
            documentRevision: 'revision-1',
        });
        const authority = createDocumentViewerRuntime(ref('pdf'), openSurface);
        const request = {
            ...createPageNavigationRequest(1, 'bookmark'),
            target: {
                kind: 'named-dest' as const,
                destination: 'chapter',
            },
            readiness: 'metrics' as const,
            searchNavigationId: 17,
        };

        const ticket = authority.navigate(request);
        expect(ticket).not.toBeNull();
        expect(authority.currentPage.value).toBe(1);
        expect(authority.navigationPage.value).toBe(1);
        expect(authority.navigationTicket.value).toBe(ticket);
        expect(authority.navigationTicket.value?.request).toEqual(request);

        const rebound = createDocumentViewerRuntime(ref('pdf'), openSurface);
        expect(rebound.navigationTicket.value).toBe(ticket);
        expect(rebound.navigationTicket.value?.request.target).toEqual(request.target);
        expect(rebound.currentPage.value).toBe(1);
        expect(rebound.navigationPage.value).toBe(1);

        expect(
            openSurface.reportNavigation(ticket!, {
                kind: 'resolved',
                page: 8,
            }),
        ).toBe(true);
        expect(authority.currentPage.value).toBe(1);
        expect(authority.navigationPage.value).toBe(8);
        expect(rebound.currentPage.value).toBe(1);
        expect(rebound.navigationPage.value).toBe(8);
        expect(authority.navigationTicket.value?.request.target).toEqual(request.target);
    });

    it('rejects navigation without a document owner instead of leaking it into the next open', () => {
        const openSurface = createDocumentOpenSurfaceSession();
        const authority = createDocumentViewerRuntime(ref('pdf'), openSurface);

        for (let page = 2; page <= 6; page += 1) {
            expect(authority.navigate(createPageNavigationRequest(page, 'toolbar'))).toBeNull();
        }
        expect(authority.currentPage.value).toBe(1);
        expect(authority.navigationPage.value).toBe(1);
        expect(authority.navigationTicket.value).toBeNull();
        expect(openSurface.viewportSession.value.identity).toBeNull();

        openSurface.begin({
            documentId: 'scan.pdf',
            documentRevision: 'revision-1',
        });

        expect(openSurface.viewportSession.value.requestedPage).toBe(1);
        expect(authority.currentPage.value).toBe(1);
        expect(authority.navigationPage.value).toBe(1);
    });

    it('tracks live page paint mode across pre-geometry hidden, shell-owned, ready, and failed transitions', () => {
        const openSurface = createDocumentOpenSurfaceSession();
        const authority = createDocumentViewerRuntime(ref('pdf'), openSurface);

        expect(authority.livePagePaintMode.value).toBe('visible');

        const generation = openSurface.begin({
            documentId: 'book.pdf',
            documentRevision: 'rev-1',
        });
        expect(authority.livePagePaintMode.value).toBe('hidden');

        openSurface.commitOpeningPageFrame(generation, {
            generation,
            ownerId: 'chassis-1',
            pageNumber: 1,
            intentKey: 'fit-width:1',
            style: { width: '600px', height: '800px' },
        });
        openSurface.commitGeometry(generation, { width: 600, height: 800, margin: 16 });
        expect(openSurface.snapshot.value.presentation).toBe('page-shell');
        expect(authority.livePagePaintMode.value).toBe('shell-owned');

        const renderFence = openSurface.createRenderFence({
            generation,
            documentRevision: 'rev-1',
            renderVersion: 1,
            requestId: 1,
            pageNumber: 1,
        });
        expect(renderFence).not.toBeNull();
        expect(openSurface.commitCanvas(renderFence!)).toBe(true);
        expect(
            openSurface.commitViewport({
                generation,
                documentRevision: 'rev-1',
                viewportIntentId: renderFence!.viewportIntentId,
                documentGeometryRevision: 1,
                interactionEpoch: 0,
                pageNumber: 1,
                left: 0,
                top: 0,
            }),
        ).toBe(true);
        expect(openSurface.markReady(renderFence!)).toBe(true);
        expect(authority.livePagePaintMode.value).toBe('visible');

        const failedGeneration = openSurface.begin({
            documentId: 'broken.pdf',
            documentRevision: 'rev-2',
        });
        expect(authority.livePagePaintMode.value).toBe('hidden');
        expect(openSurface.fail(failedGeneration, 'decode failed')).toBe(true);
        expect(authority.livePagePaintMode.value).toBe('visible');
    });
});
