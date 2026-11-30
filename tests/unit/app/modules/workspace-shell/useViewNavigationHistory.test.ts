import {afterEach, beforeEach, describe, expect, it, vi} from 'vitest';
import {computed, effectScope, nextTick, ref, shallowRef} from 'vue';
import type {IPdfSemanticAnchor} from '@contracts/recentReadingView';
import type {TPdfViewMode} from '@contracts/shared';
import type {IPageIdentityDelta} from '@contracts/electronApiPageOps';
import {createDocumentOpenSurfaceSession, createPageNavigationRequest} from '@app/modules/document-viewer/public';
import type {IDocumentViewerExpose} from '@app/modules/pdf-viewer/public';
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

function createHarness(options: {totalPages?: number; viewMode?: TPdfViewMode; sessionKey?: string | null} = {}) {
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
    const generation = openSurface.begin({documentId: 'doc-1', documentRevision: 'rev-1'}, null, 1);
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
        expect(openSurface.reportNavigation(ticket, {kind: 'arrived', page: targetPage})).toBe(true);
    }

    openSurface.commitGeometry(generation, {width: 800, height: 1000, margin: 16});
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
            openSurface.reportNavigation(ticket, {kind: 'resolved', page: targetPage});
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

    it('coalesces rapid search stepping into one departure entry and records slower steps', async () => {
        const h = createHarness();
        await nextTick();

        h.openSurface.navigate(createPageNavigationRequest(4, 'search'));
        h.completeActiveTicket(4);
        vi.advanceTimersByTime(300);

        h.openSurface.navigate(createPageNavigationRequest(9, 'search'));
        h.completeActiveTicket(9);
        vi.advanceTimersByTime(300);

        h.openSurface.navigate(createPageNavigationRequest(15, 'search'));
        h.completeActiveTicket(15);
        await nextTick();

        vi.advanceTimersByTime(VIEW_NAVIGATION_HISTORY_SETTLE_MS + 50);
        await nextTick();

        expect(h.state.value.back.map((entry) => entry.page)).toEqual([1]);

        // Slower search step (> 1s after previous settle) records page 15 as well.
        h.openSurface.navigate(createPageNavigationRequest(20, 'search'));
        h.completeActiveTicket(20);
        await nextTick();
        vi.advanceTimersByTime(VIEW_NAVIGATION_HISTORY_SETTLE_MS + 50);
        await nextTick();

        expect(h.state.value.back.map((entry) => entry.page)).toEqual([1, 15]);
        h.scope.stop();
    });

    it('ignores short sequential scrolling and records settled big manual scrolls', async () => {
        const h = createHarness();
        await nextTick();

        // Sequential 1-2 page reads should not record history.
        h.simulateManualScroll(2);
        await nextTick();
        vi.advanceTimersByTime(VIEW_NAVIGATION_HISTORY_SETTLE_MS + 50);
        await nextTick();
        expect(h.history.canNavigateBack.value).toBe(false);

        h.simulateManualScroll(3);
        await nextTick();
        vi.advanceTimersByTime(VIEW_NAVIGATION_HISTORY_SETTLE_MS + 50);
        await nextTick();
        expect(h.history.canNavigateBack.value).toBe(false);

        // Moving 3+ rows (3 -> 10) records departure page 3 immediately and after settle.
        h.simulateManualScroll(10, 0.5);
        await nextTick();
        expect(h.history.canNavigateBack.value).toBe(true);

        vi.advanceTimersByTime(VIEW_NAVIGATION_HISTORY_SETTLE_MS + 50);
        await nextTick();
        expect(h.state.value.back.map((entry) => entry.page)).toEqual([3]);

        expect(h.history.goBack()).toBe(true);
        expect(h.openSurface.navigationTicket.value?.request.target).toMatchObject({kind: 'page', page: 3});
        h.completeActiveTicket();
        await nextTick();

        // Small scroll after Back keeps Forward intact; far scroll invalidates Forward.
        h.simulateManualScroll(4);
        await nextTick();
        expect(h.history.canNavigateForward.value).toBe(true);

        h.simulateManualScroll(20);
        await nextTick();
        expect(h.history.canNavigateForward.value).toBe(false);
        h.scope.stop();
    });

    it('computes row distance accurately across single, facing, and facing-first-single modes', () => {
        expect(shouldRecordNavigationJump(1, 3, 'far', 'single', 20)).toBe(false);
        expect(shouldRecordNavigationJump(1, 4, 'far', 'single', 20)).toBe(true);

        // Facing: [1,2]=row 0, [3,4]=row 1, [5,6]=row 2, [7,8]=row 3.
        expect(shouldRecordNavigationJump(1, 2, 'any', 'facing', 20)).toBe(false);
        expect(shouldRecordNavigationJump(2, 6, 'far', 'facing', 20)).toBe(false);
        expect(shouldRecordNavigationJump(2, 7, 'far', 'facing', 20)).toBe(true);

        // Facing-first-single: [1]=row 0, [2,3]=row 1, [4,5]=row 2, [6,7]=row 3.
        expect(shouldRecordNavigationJump(2, 3, 'any', 'facing-first-single', 20)).toBe(false);
        expect(shouldRecordNavigationJump(1, 5, 'far', 'facing-first-single', 20)).toBe(false);
        expect(shouldRecordNavigationJump(1, 6, 'far', 'facing-first-single', 20)).toBe(true);
    });

    it('composes rapid consecutive Back and Forward presses while history tickets are in flight', async () => {
        const h = createHarness();
        await nextTick();

        for (const target of [10, 25, 50]) {
            h.openSurface.navigate(createPageNavigationRequest(target, 'bookmark'));
            h.completeActiveTicket(target, anchorAt(target, 0.2));
            await nextTick();
            vi.advanceTimersByTime(VIEW_NAVIGATION_HISTORY_SETTLE_MS + 50);
            await nextTick();
        }
        expect(h.state.value.back.map((entry) => entry.page)).toEqual([1, 10, 25]);

        // Press Back twice without completing the first ticket.
        expect(h.history.goBack()).toBe(true);
        expect(h.openSurface.navigationTicket.value?.request.target).toMatchObject({kind: 'page', page: 25});
        expect(h.history.goBack()).toBe(true);
        expect(h.openSurface.navigationTicket.value?.request.target).toMatchObject({kind: 'page', page: 10});
        expect(h.state.value.back.map((entry) => entry.page)).toEqual([1]);
        expect(h.state.value.forward.map((entry) => entry.page)).toEqual([50, 25]);

        // Press Forward twice without completing intermediate ticket.
        expect(h.history.goForward()).toBe(true);
        expect(h.openSurface.navigationTicket.value?.request.target).toMatchObject({kind: 'page', page: 25});
        expect(h.history.goForward()).toBe(true);
        expect(h.openSurface.navigationTicket.value?.request.target).toMatchObject({kind: 'page', page: 50});
        expect(h.state.value.back.map((entry) => entry.page)).toEqual([1, 10, 25]);
        expect(h.state.value.forward).toEqual([]);
        h.scope.stop();
    });

    it('does not push an unreached destination onto Forward when Back interrupts a non-history jump', async () => {
        const h = createHarness();
        await nextTick();

        h.openSurface.navigate(createPageNavigationRequest(40, 'bookmark'));
        // Do not complete the bookmark ticket: it is still in flight.
        expect(h.history.canNavigateBack.value).toBe(true);
        expect(h.history.goBack()).toBe(true);

        expect(h.openSurface.navigationTicket.value?.request.source).toBe('history');
        expect(h.openSurface.navigationTicket.value?.request.target).toMatchObject({kind: 'page', page: 1});
        expect(h.state.value.forward).toEqual([]);
        h.scope.stop();
    });

    it('records consecutive completed bookmark jumps within 1s and resets minDistance if an explicit jump is canceled by user input', async () => {
        const h = createHarness();
        await nextTick();

        // Consecutive completed bookmarks within 1s keep both stops (1 -> 2 -> 4).
        h.openSurface.navigate(createPageNavigationRequest(2, 'bookmark'));
        h.completeActiveTicket(2);
        await nextTick();
        vi.advanceTimersByTime(300);

        h.openSurface.navigate(createPageNavigationRequest(4, 'bookmark'));
        h.completeActiveTicket(4);
        await nextTick();

        expect(h.history.goBack()).toBe(true);
        expect(h.openSurface.navigationTicket.value?.request.target).toMatchObject({kind: 'page', page: 2});
        h.completeActiveTicket();
        await nextTick();

        expect(h.history.goBack()).toBe(true);
        expect(h.openSurface.navigationTicket.value?.request.target).toMatchObject({kind: 'page', page: 1});
        h.completeActiveTicket();
        await nextTick();

        // Canceling an unplaced bookmark with user input must not make a subsequent 1-page scroll record.
        const canceled = h.openSurface.navigate(createPageNavigationRequest(20, 'bookmark'))!;
        h.openSurface.reportNavigation(canceled, {kind: 'abandoned', by: 'user-input'});
        await Promise.resolve();
        await nextTick();

        h.simulateManualScroll(2);
        await nextTick();
        vi.advanceTimersByTime(VIEW_NAVIGATION_HISTORY_SETTLE_MS + 50);
        await nextTick();

        expect(h.history.canNavigateBack.value).toBe(false);
        h.scope.stop();
    });

    it('resets the one-row threshold when a paged wheel ticket replaces a pending bookmark', async () => {
        const h = createHarness();
        await nextTick();

        // Start on page 7, trigger a bookmark to page 25, then supersede it with a 1-page wheel turn to page 8.
        h.openSurface.navigate(createPageNavigationRequest(7, 'restore'));
        h.completeActiveTicket(7);
        await nextTick();

        const pendingBookmark = h.openSurface.navigate(createPageNavigationRequest(25, 'bookmark'))!;
        h.openSurface.navigate(createPageNavigationRequest(8, 'wheel'));
        await expect(pendingBookmark.finished).resolves.toEqual({kind: 'superseded', by: 'user-input'});
        await nextTick();

        h.completeActiveTicket(8);
        await nextTick();
        vi.advanceTimersByTime(VIEW_NAVIGATION_HISTORY_SETTLE_MS + 50);
        await nextTick();

        expect(h.history.canNavigateBack.value).toBe(false);
        expect(h.state.value.back).toEqual([]);
        h.scope.stop();
    });

    it('restores the previous stack when a paged wheel ticket replaces an unplaced Back step', async () => {
        const h = createHarness();
        await nextTick();

        for (const target of [4, 7]) {
            h.openSurface.navigate(createPageNavigationRequest(target, 'bookmark'));
            h.completeActiveTicket(target);
            await nextTick();
            vi.advanceTimersByTime(VIEW_NAVIGATION_HISTORY_SETTLE_MS + 50);
            await nextTick();
        }
        expect(h.state.value.back.map((entry) => entry.page)).toEqual([1, 4]);

        expect(h.history.goBack()).toBe(true);
        const backTicket = h.openSurface.navigationTicket.value!;
        expect(backTicket.request.target).toMatchObject({kind: 'page', page: 4});

        // Before page 4 is placed, a paged wheel turn moves from page 7 to page 8.
        h.openSurface.navigate(createPageNavigationRequest(8, 'wheel'));
        await expect(backTicket.finished).resolves.toEqual({kind: 'superseded', by: 'user-input'});
        await nextTick();

        h.completeActiveTicket(8);
        await nextTick();
        vi.advanceTimersByTime(VIEW_NAVIGATION_HISTORY_SETTLE_MS + 50);
        await nextTick();

        expect(h.state.value.back.map((entry) => entry.page)).toEqual([1, 4]);
        expect(h.history.goBack()).toBe(true);
        expect(h.openSurface.navigationTicket.value?.request.target).toMatchObject({kind: 'page', page: 4});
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
        expect(h.state.value.back.map((entry) => entry.page)).toEqual([1, 4]);

        expect(h.history.goBack()).toBe(true);
        const backTicket = h.openSurface.navigationTicket.value!;
        expect(backTicket.request.target).toMatchObject({kind: 'page', page: 4});

        // User wheels before page 4 is placed, staying on page 7.
        h.openSurface.reportNavigation(backTicket, {kind: 'abandoned', by: 'user-input'});
        await Promise.resolve();
        await nextTick();

        expect(h.state.value.back.map((entry) => entry.page)).toEqual([1, 4]);
        expect(h.state.value.forward).toEqual([]);

        // Next Back still goes to page 4 instead of skipping to page 1.
        expect(h.history.goBack()).toBe(true);
        expect(h.openSurface.navigationTicket.value?.request.target).toMatchObject({kind: 'page', page: 4});
        h.scope.stop();
    });

    it('guarantees an enabled Back button acts even when indicator page differs from captured anchor page', async () => {
        const h = createHarness();
        await nextTick();

        h.state.value = Object.freeze({
            sessionKey: 'session-1',
            back: Object.freeze([anchorAt(3, 0.5)]),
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
        expect(h.openSurface.navigationTicket.value?.request.target).toMatchObject({kind: 'page', page: 3});
        h.scope.stop();
    });

    it('leaves stacks intact when openSurface rejects navigation', async () => {
        const h = createHarness();
        await nextTick();

        h.openSurface.navigate(createPageNavigationRequest(30, 'bookmark'));
        h.completeActiveTicket(30);
        await nextTick();
        vi.advanceTimersByTime(VIEW_NAVIGATION_HISTORY_SETTLE_MS + 50);
        await nextTick();

        const before = h.state.value;
        h.openSurface.reset();
        expect(h.history.goBack()).toBe(false);
        expect(h.state.value).toBe(before);
        h.scope.stop();
    });

    it('resets history when documentSessionKey changes and caps stacks at 50 entries', async () => {
        const h = createHarness({totalPages: 200});
        await nextTick();

        for (let page = 2; page <= MAX_VIEW_NAVIGATION_HISTORY_ENTRIES + 10; page += 1) {
            h.openSurface.navigate(createPageNavigationRequest(page, 'bookmark'));
            h.completeActiveTicket(page);
            await nextTick();
            vi.advanceTimersByTime(VIEW_NAVIGATION_HISTORY_SETTLE_MS + 50);
            await nextTick();
        }
        expect(h.state.value.back).toHaveLength(MAX_VIEW_NAVIGATION_HISTORY_ENTRIES);
        expect(h.state.value.back[0]?.page).toBe(10);

        h.documentSessionKey.value = 'session-2';
        await nextTick();
        expect(h.history.canNavigateBack.value).toBe(false);
        expect(h.history.canNavigateForward.value).toBe(false);
        h.scope.stop();
    });

    it('remaps back, forward, and rest across page deletions and collapses adjacent duplicates', () => {
        const initial: IViewNavigationHistoryState = {
            sessionKey: 'session-1',
            back: [anchorAt(1), anchorAt(3), anchorAt(5), anchorAt(6)],
            forward: [anchorAt(4), anchorAt(8)],
            rest: anchorAt(3),
            minDistance: 'any',
        };
        // Delete pages 3 and 5 from an 8-page document:
        // old -> new: 1->1, 2->2, 3->null, 4->3, 5->null, 6->4, 7->5, 8->6
        const delta: IPageIdentityDelta = {
            previousPageCount: 8,
            pages: [
                {fromPageNumber: 1},
                {fromPageNumber: 2},
                {fromPageNumber: 4},
                {fromPageNumber: 6},
                {fromPageNumber: 7},
                {fromPageNumber: 8},
            ],
        };
        const remapped = remapViewNavigationHistoryState(initial, delta);
        expect(remapped.back.map((entry) => entry.page)).toEqual([1, 4]);
        expect(remapped.forward.map((entry) => entry.page)).toEqual([3, 6]);
        expect(remapped.rest).toBeNull();
        expect(remapped.minDistance).toBe('far');
    });
});
