import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { computed, effectScope, nextTick, ref, shallowRef } from 'vue';
import type { IPdfSemanticAnchor } from '@contracts/recentReadingView';
import type { TPdfViewMode } from '@contracts/shared';
import type { IPageIdentityDelta } from '@contracts/electronApiPageOps';
import { createPageNavigationRequest } from '@app/modules/document-viewer/public/navigation';
import { createDocumentOpenSurfaceSession } from '@app/modules/document-viewer/public/openSurface';
import type { IDocumentViewerExpose } from '@app/modules/pdf-viewer/public/viewerTypes';
import {
    MAX_VIEW_NAVIGATION_HISTORY_ENTRIES,
    VIEW_NAVIGATION_HISTORY_SETTLE_MS,
    createEmptyViewNavigationHistoryState,
    remapViewNavigationHistoryState,
    shouldRecordNavigationJump,
    useViewNavigationHistory,
    type IViewNavigationHistoryState,
} from '@app/modules/workspace-shell/composables/useViewNavigationHistory';

function anchorAt(page: number, pageYFraction = 0.25): IPdfSemanticAnchor {
    return {
        page,
        pageXFraction: 0.5,
        pageYFraction,
        viewportXFraction: 0.5,
        viewportYFraction: 0.5,
        affinity: 'center',
    };
}

function createHarness(options: { totalPages?: number; viewMode?: TPdfViewMode; sessionKey?: string | null } = {}) {
    const scope = effectScope();
    const state = shallowRef<IViewNavigationHistoryState>(createEmptyViewNavigationHistoryState());
    const documentSessionKey = ref<string | null>(options.sessionKey ?? 'session-1');
    const isShown = ref(true);
    const currentPage = ref(1);
    const totalPages = ref(options.totalPages ?? 100);
    const viewMode = ref<TPdfViewMode>(options.viewMode ?? 'single');
    const interactionEpoch = ref(0);
    const capturedAnchor = ref<IPdfSemanticAnchor | null>(anchorAt(1, 0.3));
    const openSurface = createDocumentOpenSurfaceSession();

    // Bring surface to 'ready' on page 1 so baseline settle is active.
    const generation = openSurface.begin({ documentId: 'doc-1', documentRevision: 'rev-1' }, null, 1);
    openSurface.metadataReady(totalPages.value);
    const openTicket = openSurface.navigationTicket.value!;
    let nextRequestId = 1;
    function renderAndArrive(ticket: NonNullable<typeof openSurface.navigationTicket.value>, targetPage: number) {
        nextRequestId += 1;
        const fence = openSurface.createRenderFence({
            generation,
            documentRevision: 'rev-1',
            renderVersion: 1,
            requestId: nextRequestId,
            pageNumber: targetPage,
        })!;
        expect(openSurface.commitCanvas(fence)).toBe(true);
        expect(
            openSurface.reportNavigation(ticket, {
                kind: 'placed',
                page: targetPage,
                left: 0,
                top: 0,
                geometryRevision: 1,
                interactionEpoch: interactionEpoch.value,
            }),
        ).toBe(true);
        expect(openSurface.markReady(fence)).toBe(true);
        expect(openSurface.reportNavigation(ticket, { kind: 'arrived', page: targetPage })).toBe(true);
    }

    openSurface.commitGeometry(generation, { width: 800, height: 1000, margin: 16 });
    renderAndArrive(openTicket, 1);

    const navigationPage = computed(() => {
        const ticket = openSurface.navigationTicket.value;
        if (!ticket) {
            return currentPage.value;
        }
        return 'page' in ticket.request.target ? ticket.request.target.page : openSurface.viewportSession.value.requestedPage;
    });

    const documentViewerRef = shallowRef<IDocumentViewerExpose | null>({
        getReaderInteractionEpoch: () => interactionEpoch.value,
        captureReadingAnchor: () => capturedAnchor.value,
    } as unknown as IDocumentViewerExpose);

    const history = scope.run(() =>
        useViewNavigationHistory({
            state,
            documentSessionKey,
            isShown,
            openSurface,
            currentPage,
            navigationPage,
            totalPages,
            viewMode,
            documentViewerRef,
        }),
    )!;

    function completeActiveTicket(landedPage?: number, landedAnchor?: IPdfSemanticAnchor) {
        const ticket = openSurface.navigationTicket.value;
        if (!ticket) {
            return;
        }
        const targetPage = landedPage ?? (ticket.request.target.kind === 'named-dest' ? currentPage.value : ticket.request.target.page);
        if (ticket.request.target.kind === 'named-dest') {
            openSurface.reportNavigation(ticket, { kind: 'resolved', page: targetPage });
        }
        currentPage.value = targetPage;
        capturedAnchor.value =
            landedAnchor ??
            (ticket.request.target.kind === 'page' && ticket.request.target.anchor
                ? ticket.request.target.anchor
                : anchorAt(targetPage, 0.4));
        renderAndArrive(ticket, targetPage);
    }

    function simulateManualScroll(page: number, pageYFraction = 0.4) {
        currentPage.value = page;
        capturedAnchor.value = anchorAt(page, pageYFraction);
        interactionEpoch.value += 1;
    }

    return {
        scope,
        state,
        documentSessionKey,
        isShown,
        currentPage,
        totalPages,
        viewMode,
        interactionEpoch,
        capturedAnchor,
        openSurface,
        history,
        completeActiveTicket,
        simulateManualScroll,
    };
}

describe('useViewNavigationHistory', () => {
    beforeEach(() => {
        vi.useFakeTimers();
    });

    afterEach(() => {
        vi.clearAllTimers();
        vi.useRealTimers();
    });

    it('records explicit jumps immediately for Back and restores departure anchor and Forward', async () => {
        const h = createHarness();
        await nextTick();
        expect(h.history.canNavigateBack.value).toBe(false);
        expect(h.history.canNavigateForward.value).toBe(false);

        const departureAnchor = anchorAt(1, 0.3);
        h.capturedAnchor.value = departureAnchor;

        h.openSurface.navigate(createPageNavigationRequest(2, 'bookmark'));
        h.completeActiveTicket(2, anchorAt(2, 0.6));
        await nextTick();

        // Available immediately before the 1s debounce settles.
        expect(h.history.canNavigateBack.value).toBe(true);
        expect(h.history.goBack()).toBe(true);

        const backTicket = h.openSurface.navigationTicket.value;
        expect(backTicket?.request.source).toBe('history');
        expect(backTicket?.request.target).toEqual({
            kind: 'page',
            page: 1,
            anchor: departureAnchor,
        });
        h.completeActiveTicket();
        await nextTick();

        expect(h.history.canNavigateBack.value).toBe(false);
        expect(h.history.canNavigateForward.value).toBe(true);

        expect(h.history.goForward()).toBe(true);
        const forwardTicket = h.openSurface.navigationTicket.value;
        expect(forwardTicket?.request.source).toBe('history');
        expect(forwardTicket?.request.target).toEqual({
            kind: 'page',
            page: 2,
            anchor: anchorAt(2, 0.6),
        });
        h.scope.stop();
    });

    it.each([0, VIEW_NAVIGATION_HISTORY_SETTLE_MS])(
        'returns to an internal link after %i ms despite the next page indicator',
        async (delay) => {
            const h = createHarness();
            await nextTick();
            h.simulateManualScroll(8, 0.25);
            const link = anchorAt(8, 0.25);
            const note = anchorAt(8, 0.95);
            const request = createPageNavigationRequest(8, 'bookmark');
            request.target = { kind: 'named-dest', destination: 'footnote' };
            h.openSurface.navigate(request);
            h.completeActiveTicket(8, note);
            h.currentPage.value = 9;
            await nextTick();
            await vi.advanceTimersByTimeAsync(delay);
            expect(h.history.canNavigateBack.value).toBe(true);
            expect(h.history.goBack()).toBe(true);
            expect(h.openSurface.navigationTicket.value?.request.target).toEqual({ kind: 'page', page: 8, anchor: link });
            h.completeActiveTicket();
            await nextTick();
            expect(h.history.canNavigateForward.value).toBe(true);
            expect(h.history.goForward()).toBe(true);
            expect(h.openSurface.navigationTicket.value?.request.target).toEqual({ kind: 'page', page: 8, anchor: note });
            h.scope.stop();
        },
    );

    it('keeps consecutive links in one spread and skips a destination that did not move', async () => {
        const h = createHarness({ viewMode: 'facing' });
        await nextTick();
        for (const y of [0.6, 0.9, 0.9]) {
            h.openSurface.navigate(createPageNavigationRequest(1, 'bookmark'));
            h.completeActiveTicket(1, anchorAt(1, y));
            await nextTick();
        }
        await vi.advanceTimersByTimeAsync(VIEW_NAVIGATION_HISTORY_SETTLE_MS);
        for (const y of [0.6, 0.3]) {
            expect(h.history.goBack()).toBe(true);
            expect(h.openSurface.navigationTicket.value?.request.target).toEqual({ kind: 'page', page: 1, anchor: anchorAt(1, y) });
            h.completeActiveTicket();
            await nextTick();
        }
        expect(h.history.canNavigateBack.value).toBe(false);
        h.scope.stop();
    });

    it('computes row distance accurately across single, facing, and facing-first-single modes', () => {
        expect(shouldRecordNavigationJump(anchorAt(1), anchorAt(3), 'far', 'single', 20)).toBe(false);
        expect(shouldRecordNavigationJump(anchorAt(1), anchorAt(4), 'far', 'single', 20)).toBe(true);

        // Facing: [1,2]=row 0, [3,4]=row 1, [5,6]=row 2, [7,8]=row 3.
        expect(shouldRecordNavigationJump(anchorAt(1), anchorAt(2), 'any', 'facing', 20)).toBe(true);
        expect(shouldRecordNavigationJump(anchorAt(2), anchorAt(6), 'far', 'facing', 20)).toBe(false);
        expect(shouldRecordNavigationJump(anchorAt(2), anchorAt(7), 'far', 'facing', 20)).toBe(true);

        // Facing-first-single: [1]=row 0, [2,3]=row 1, [4,5]=row 2, [6,7]=row 3.
        expect(shouldRecordNavigationJump(anchorAt(2), anchorAt(3), 'any', 'facing-first-single', 20)).toBe(true);
        expect(shouldRecordNavigationJump(anchorAt(1), anchorAt(5), 'far', 'facing-first-single', 20)).toBe(false);
        expect(shouldRecordNavigationJump(anchorAt(1), anchorAt(6), 'far', 'facing-first-single', 20)).toBe(true);
    });

    it('does not push an unreached destination onto Forward when Back interrupts a non-history jump', async () => {
        const h = createHarness();
        await nextTick();

        h.openSurface.navigate(createPageNavigationRequest(40, 'bookmark'));
        // Do not complete the bookmark ticket: it is still in flight.
        expect(h.history.canNavigateBack.value).toBe(true);
        expect(h.history.goBack()).toBe(true);

        expect(h.openSurface.navigationTicket.value?.request.source).toBe('history');
        expect(h.openSurface.navigationTicket.value?.request.target).toMatchObject({ kind: 'page', page: 1 });
        expect(h.state.value.forward).toEqual([]);
        h.scope.stop();
    });

    it('restores the previous stack when user input abandons an unplaced Back step', async () => {
        const h = createHarness();
        await nextTick();

        for (const target of [4, 7]) {
            h.openSurface.navigate(createPageNavigationRequest(target, 'bookmark'));
            h.completeActiveTicket(target);
            await nextTick();
            vi.advanceTimersByTime(VIEW_NAVIGATION_HISTORY_SETTLE_MS + 50);
            await nextTick();
        }
        expect(h.state.value.back.map((entry) => entry.anchor.page)).toEqual([1, 4]);

        expect(h.history.goBack()).toBe(true);
        const backTicket = h.openSurface.navigationTicket.value!;
        expect(backTicket.request.target).toMatchObject({ kind: 'page', page: 4 });

        // User wheels before page 4 is placed, staying on page 7.
        h.openSurface.reportNavigation(backTicket, { kind: 'abandoned', by: 'user-input' });
        await Promise.resolve();
        await nextTick();

        expect(h.state.value.back.map((entry) => entry.anchor.page)).toEqual([1, 4]);
        expect(h.state.value.forward).toEqual([]);

        // Next Back still goes to page 4 instead of skipping to page 1.
        expect(h.history.goBack()).toBe(true);
        expect(h.openSurface.navigationTicket.value?.request.target).toMatchObject({ kind: 'page', page: 4 });
        h.scope.stop();
    });

    it('guarantees an enabled Back button acts even when indicator page differs from captured anchor page', async () => {
        const h = createHarness();
        await nextTick();

        h.state.value = Object.freeze({
            sessionKey: 'session-1',
            back: [{ anchor: anchorAt(3, 0.5), distance: 'any' as const }],
            forward: Object.freeze([]),
            rest: anchorAt(2, 0.5),
            minDistance: 'far',
        });
        h.currentPage.value = 2;
        // Simulate a short page 2 whose indicator stayed on page 2 while viewport center sits on page 3.
        h.capturedAnchor.value = anchorAt(3, 0.1);
        await nextTick();

        expect(h.history.canNavigateBack.value).toBe(true);
        expect(h.history.goBack()).toBe(true);
        expect(h.openSurface.navigationTicket.value?.request.target).toMatchObject({ kind: 'page', page: 3 });
        h.scope.stop();
    });

    it('resets history when documentSessionKey changes and caps stacks at 50 entries', async () => {
        const h = createHarness({ totalPages: 200 });
        await nextTick();

        for (let page = 2; page <= MAX_VIEW_NAVIGATION_HISTORY_ENTRIES + 10; page += 1) {
            h.openSurface.navigate(createPageNavigationRequest(page, 'bookmark'));
            h.completeActiveTicket(page);
            await nextTick();
            vi.advanceTimersByTime(VIEW_NAVIGATION_HISTORY_SETTLE_MS + 50);
            await nextTick();
        }
        expect(h.state.value.back).toHaveLength(MAX_VIEW_NAVIGATION_HISTORY_ENTRIES);
        expect(h.state.value.back[0]?.anchor.page).toBe(10);

        h.documentSessionKey.value = 'session-2';
        await nextTick();
        expect(h.history.canNavigateBack.value).toBe(false);
        expect(h.history.canNavigateForward.value).toBe(false);
        h.scope.stop();
    });

    it('remaps back, forward, and rest across page deletions and collapses adjacent duplicates', () => {
        const initial: IViewNavigationHistoryState = {
            sessionKey: 'session-1',
            back: [1, 3, 5, 6].map((page) => ({ anchor: anchorAt(page), distance: 'any' })),
            forward: [4, 8].map((page) => ({ anchor: anchorAt(page), distance: 'any' })),
            rest: anchorAt(3),
            minDistance: 'any',
        };
        // Delete pages 3 and 5 from an 8-page document:
        // old -> new: 1->1, 2->2, 3->null, 4->3, 5->null, 6->4, 7->5, 8->6
        const delta: IPageIdentityDelta = {
            previousPageCount: 8,
            pages: [
                { fromPageNumber: 1 },
                { fromPageNumber: 2 },
                { fromPageNumber: 4 },
                { fromPageNumber: 6 },
                { fromPageNumber: 7 },
                { fromPageNumber: 8 },
            ],
        };
        const remapped = remapViewNavigationHistoryState(initial, delta);
        expect(remapped.back.map((entry) => entry.anchor.page)).toEqual([1, 4]);
        expect(remapped.forward.map((entry) => entry.anchor.page)).toEqual([3, 6]);
        expect(remapped.rest).toBeNull();
        expect(remapped.minDistance).toBe('far');
    });
});
