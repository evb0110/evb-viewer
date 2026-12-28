import { watchDebounced } from '@vueuse/core';
import type { Ref, ShallowRef } from 'vue';
import type { IPdfSemanticAnchor } from '@contracts/recentReadingView';
import type { TPdfViewMode } from '@contracts/shared';
import { mapPageNumberThroughPageIdentityDelta, type IPageIdentityDelta } from '@contracts/electronApiPageOps';
import { requirePageNumber } from '@contracts/pageNumbers';
import {
    createPageNavigationRequest,
    type IDocumentNavigationRequest,
    type IDocumentNavigationTicket,
} from '@app/modules/document-viewer/public/navigation';
import type { IDocumentOpenSurfaceSession } from '@app/modules/document-viewer/public/openSurface';
import type { IDocumentViewerExpose } from '@app/modules/pdf-viewer/public/viewerTypes';
import { getSpreadStartForPage } from '@app/utils/pdfViewMode';

export const MAX_VIEW_NAVIGATION_HISTORY_ENTRIES = 50;
export const VIEW_NAVIGATION_HISTORY_SETTLE_MS = 1000;
const FAR_NAVIGATION_ROW_THRESHOLD = 3;

export type TNavigationHistoryDistance = 'far' | 'any';

interface IHistoryEntry {
    readonly anchor: IPdfSemanticAnchor;
    readonly distance: TNavigationHistoryDistance;
}

export interface IViewNavigationHistoryState {
    readonly sessionKey: string | null;
    readonly back: readonly IHistoryEntry[];
    readonly forward: readonly IHistoryEntry[];
    readonly rest: IPdfSemanticAnchor | null;
    readonly minDistance: TNavigationHistoryDistance;
}

export type TNavigationHistoryPeek =
    | { readonly kind: 'rest'; readonly anchor: IPdfSemanticAnchor }
    | {
          readonly kind: 'stack';
          readonly index: number;
          readonly anchor: IPdfSemanticAnchor;
          readonly distance: TNavigationHistoryDistance;
      };

export function createEmptyViewNavigationHistoryState(sessionKey: string | null = null): IViewNavigationHistoryState {
    return Object.freeze({
        sessionKey,
        back: Object.freeze([]),
        forward: Object.freeze([]),
        rest: null,
        minDistance: 'far',
    });
}

export function resolveSessionHistoryState(state: IViewNavigationHistoryState, sessionKey: string | null): IViewNavigationHistoryState {
    if (sessionKey === null || state.sessionKey !== sessionKey) {
        return createEmptyViewNavigationHistoryState(sessionKey);
    }
    return state;
}

export function createPageTopAnchor(page: number): IPdfSemanticAnchor {
    return {
        page,
        pageXFraction: 0.5,
        pageYFraction: 0,
        viewportXFraction: 0.5,
        viewportYFraction: 0,
        affinity: 'start',
    };
}

function clampPage(page: number, totalPages: number) {
    const normalizedTotal = Math.max(1, Math.trunc(totalPages));
    const normalizedPage = Number.isFinite(page) ? Math.trunc(page) : 1;
    return Math.min(Math.max(normalizedPage, 1), normalizedTotal);
}

function getRowIndex(page: number, viewMode: TPdfViewMode, totalPages: number) {
    const clamped = clampPage(page, totalPages);
    if (viewMode === 'single') {
        return clamped - 1;
    }
    if (viewMode === 'facing-first-single') {
        return clamped === 1 ? 0 : Math.floor(clamped / 2);
    }
    return Math.floor((clamped - 1) / 2);
}

export function isSameNavigationRow(pageA: number, pageB: number, viewMode: TPdfViewMode, totalPages: number) {
    const normalizedTotal = Math.max(1, Math.trunc(totalPages));
    return (
        getSpreadStartForPage(clampPage(pageA, normalizedTotal), viewMode, normalizedTotal) ===
        getSpreadStartForPage(clampPage(pageB, normalizedTotal), viewMode, normalizedTotal)
    );
}

function samePosition(a: IPdfSemanticAnchor, b: IPdfSemanticAnchor) {
    return a.page === b.page && Math.abs(a.pageXFraction - b.pageXFraction) < 1e-7 && Math.abs(a.pageYFraction - b.pageYFraction) < 1e-7;
}

export function shouldRecordNavigationJump(
    from: IPdfSemanticAnchor,
    to: IPdfSemanticAnchor,
    minDistance: TNavigationHistoryDistance,
    viewMode: TPdfViewMode,
    totalPages: number,
) {
    if (minDistance === 'any') {
        return !samePosition(from, to);
    }
    return (
        Math.abs(getRowIndex(to.page, viewMode, totalPages) - getRowIndex(from.page, viewMode, totalPages)) >= FAR_NAVIGATION_ROW_THRESHOLD
    );
}

function pushHistoryAnchor(
    stack: readonly IHistoryEntry[],
    entry: IHistoryEntry,
    viewMode: TPdfViewMode,
    totalPages: number,
): readonly IHistoryEntry[] {
    const top = stack.at(-1);
    if (
        top?.distance === 'far' &&
        entry.distance === 'far' &&
        isSameNavigationRow(top.anchor.page, entry.anchor.page, viewMode, totalPages)
    ) {
        return Object.freeze([...stack.slice(0, -1), entry]);
    }
    return Object.freeze([...stack, entry].slice(-MAX_VIEW_NAVIGATION_HISTORY_ENTRIES));
}

function findPrior(stack: readonly IHistoryEntry[], here: IPdfSemanticAnchor, viewMode: TPdfViewMode, totalPages: number) {
    return stack.findLastIndex(({ anchor, distance }) =>
        distance === 'any' ? !samePosition(anchor, here) : !isSameNavigationRow(anchor.page, here.page, viewMode, totalPages),
    );
}

export function peekNavigationBack(
    state: IViewNavigationHistoryState,
    here: IPdfSemanticAnchor,
    viewMode: TPdfViewMode,
    totalPages: number,
): TNavigationHistoryPeek | null {
    if (totalPages < 1) {
        return null;
    }
    if (state.rest && shouldRecordNavigationJump(state.rest, here, state.minDistance, viewMode, totalPages)) {
        return {
            kind: 'rest',
            anchor: state.rest,
        };
    }
    const index = findPrior(state.back, here, viewMode, totalPages);
    if (index < 0) {
        return null;
    }
    return {
        kind: 'stack',
        index,
        ...state.back[index]!,
    };
}

export function peekNavigationForward(
    state: IViewNavigationHistoryState,
    here: IPdfSemanticAnchor,
    viewMode: TPdfViewMode,
    totalPages: number,
): Extract<TNavigationHistoryPeek, { kind: 'stack' }> | null {
    if (totalPages < 1) {
        return null;
    }
    if (state.rest && shouldRecordNavigationJump(state.rest, here, state.minDistance, viewMode, totalPages)) {
        return null;
    }
    const index = findPrior(state.forward, here, viewMode, totalPages);
    if (index < 0) {
        return null;
    }
    return {
        kind: 'stack',
        index,
        ...state.forward[index]!,
    };
}

export function settleViewNavigationHistoryState(
    state: IViewNavigationHistoryState,
    sessionKey: string,
    live: IPdfSemanticAnchor,
    viewMode: TPdfViewMode,
    totalPages: number,
    nextMinDistance: TNavigationHistoryDistance = 'far',
): IViewNavigationHistoryState {
    const current = resolveSessionHistoryState(state, sessionKey);
    if (current.rest && shouldRecordNavigationJump(current.rest, live, current.minDistance, viewMode, totalPages)) {
        return Object.freeze({
            sessionKey,
            back: pushHistoryAnchor(current.back, { anchor: current.rest, distance: current.minDistance }, viewMode, totalPages),
            forward: Object.freeze([]),
            rest: live,
            minDistance: nextMinDistance,
        });
    }
    return Object.freeze({
        sessionKey,
        back: current.back,
        forward: current.forward,
        rest: live,
        minDistance: nextMinDistance,
    });
}

function remapHistoryStack(stack: readonly IHistoryEntry[], delta: IPageIdentityDelta): readonly IHistoryEntry[] {
    const remapped: IHistoryEntry[] = [];
    for (const entry of stack) {
        const nextPage = mapPageNumberThroughPageIdentityDelta(delta, requirePageNumber(entry.anchor.page));
        if (nextPage === null) {
            continue;
        }
        const mappedEntry = nextPage === entry.anchor.page ? entry : { ...entry, anchor: { ...entry.anchor, page: nextPage } };
        const previous = remapped[remapped.length - 1];
        if (previous && samePosition(previous.anchor, mappedEntry.anchor)) {
            remapped[remapped.length - 1] = mappedEntry;
            continue;
        }
        remapped.push(mappedEntry);
    }
    return Object.freeze(remapped);
}

export function remapViewNavigationHistoryState(
    state: IViewNavigationHistoryState,
    delta: IPageIdentityDelta,
): IViewNavigationHistoryState {
    if (state.back.length === 0 && state.forward.length === 0 && state.rest === null) {
        return state;
    }
    const nextRestPage = state.rest ? mapPageNumberThroughPageIdentityDelta(delta, requirePageNumber(state.rest.page)) : null;
    const nextRest =
        state.rest && nextRestPage !== null
            ? nextRestPage === state.rest.page
                ? state.rest
                : { ...state.rest, page: nextRestPage }
            : null;
    return Object.freeze({
        sessionKey: state.sessionKey,
        back: remapHistoryStack(state.back, delta),
        forward: remapHistoryStack(state.forward, delta),
        rest: nextRest,
        minDistance: nextRest === null ? 'far' : state.minDistance,
    });
}

function isExplicitJumpSource(source: IDocumentNavigationRequest['source']) {
    return source === 'bookmark' || source === 'thumbnail' || source === 'annotation' || source === 'search';
}

function getTicketHistoryAnchor(ticket: IDocumentNavigationTicket): IPdfSemanticAnchor | null {
    if (ticket.request.source !== 'history' || ticket.request.target.kind !== 'page') {
        return null;
    }
    return ticket.request.target.anchor ?? createPageTopAnchor(ticket.request.target.page);
}

function clampAnchorToDocument(anchor: IPdfSemanticAnchor, totalPages: number): IPdfSemanticAnchor {
    const clampedPage = clampPage(anchor.page, totalPages);
    return clampedPage === anchor.page ? anchor : { ...anchor, page: clampedPage };
}

export interface IViewNavigationHistoryDeps {
    state: ShallowRef<IViewNavigationHistoryState>;
    documentSessionKey: Readonly<Ref<string | null>>;
    isShown: Readonly<Ref<boolean>>;
    openSurface: IDocumentOpenSurfaceSession;
    currentPage: Readonly<Ref<number>>;
    navigationPage: Readonly<Ref<number>>;
    totalPages: Readonly<Ref<number>>;
    viewMode: Readonly<Ref<TPdfViewMode>>;
    documentViewerRef: Readonly<Ref<IDocumentViewerExpose | null>>;
}

export const useViewNavigationHistory = (deps: IViewNavigationHistoryDeps) => {
    const currentState = computed(() => resolveSessionHistoryState(deps.state.value, deps.documentSessionKey.value));
    const isSurfaceReady = computed(() => deps.openSurface.snapshot.value.phase === 'ready');
    const isInteractive = computed(() => deps.documentSessionKey.value !== null && deps.totalPages.value > 0);
    const readerInteractionEpoch = computed(() => deps.documentViewerRef.value?.getReaderInteractionEpoch?.() ?? 0);
    const navigationTicketId = computed(() => deps.openSurface.navigationTicket.value?.id ?? null);

    function readLiveAnchor(): IPdfSemanticAnchor | null {
        const total = Math.trunc(deps.totalPages.value);
        if (total < 1) {
            return null;
        }
        const captured = deps.documentViewerRef.value?.captureReadingAnchor?.() ?? null;
        if (captured) {
            return clampAnchorToDocument(captured, total);
        }
        return createPageTopAnchor(clampPage(deps.currentPage.value, total));
    }

    function commitState(next: IViewNavigationHistoryState) {
        deps.state.value = next;
    }

    function settle(nextMinDistance: TNavigationHistoryDistance = 'far', options: { allowInFlightTicket?: boolean } = {}) {
        const sessionKey = deps.documentSessionKey.value;
        const total = Math.trunc(deps.totalPages.value);
        if (
            !deps.isShown.value ||
            sessionKey === null ||
            total < 1 ||
            !isSurfaceReady.value ||
            (!options.allowInFlightTicket && deps.openSurface.navigationTicket.value !== null)
        ) {
            return;
        }
        const live = readLiveAnchor();
        if (!live) {
            return;
        }
        commitState(settleViewNavigationHistoryState(deps.state.value, sessionKey, live, deps.viewMode.value, total, nextMinDistance));
    }

    // Initialize the baseline resting spot as soon as a ready surface settles
    // after an open, restore, or history step, so an immediate scroll or jump
    // within the first second still remembers where the reader left from.
    watch(
        [isSurfaceReady, navigationTicketId, deps.isShown, deps.documentSessionKey, () => currentState.value.rest === null],
        ([ready, ticketId, shown, sessionKey, needsRest]) => {
            if (!ready || ticketId !== null || !shown || sessionKey === null || !needsRest || deps.totalPages.value < 1) {
                return;
            }
            const state = resolveSessionHistoryState(deps.state.value, sessionKey);
            if (state.rest === null) {
                const live = readLiveAnchor();
                if (live) {
                    commitState(
                        Object.freeze({
                            ...state,
                            sessionKey,
                            rest: live,
                        }),
                    );
                }
            }
        },
        { flush: 'post', immediate: true },
    );

    // Keyed on ticket id so metadata clamp refinements (which republish the
    // same id) are not treated as a second command.
    watch(
        navigationTicketId,
        (nextId, previousId) => {
            if (nextId === null) {
                return;
            }
            const ticket = deps.openSurface.navigationTicket.value;
            const sessionKey = deps.documentSessionKey.value;
            const total = Math.trunc(deps.totalPages.value);
            if (!ticket || sessionKey === null || total < 1) {
                return;
            }
            const state = resolveSessionHistoryState(deps.state.value, sessionKey);
            const { source } = ticket.request;
            if (source === 'restore' || source === 'history') {
                commitState(
                    Object.freeze({
                        ...state,
                        sessionKey,
                        rest: null,
                        minDistance: 'far',
                    }),
                );
                return;
            }
            if (isExplicitJumpSource(source)) {
                const shouldFlushNow = previousId === null && (source !== 'search' || state.minDistance === 'far');
                if (shouldFlushNow) {
                    settle('any', { allowInFlightTicket: true });
                    // Ensure minDistance flips to 'any' even if the surface was
                    // not ready to capture a live anchor yet.
                    const updated = resolveSessionHistoryState(deps.state.value, sessionKey);
                    if (updated.minDistance !== 'any') {
                        commitState(
                            Object.freeze({
                                ...updated,
                                sessionKey,
                                minDistance: 'any',
                            }),
                        );
                    }
                }
                void ticket.finished.then((outcome) => {
                    const activeTicket = deps.openSurface.navigationTicket.value;
                    const activeIsExplicitJump = activeTicket !== null && isExplicitJumpSource(activeTicket.request.source);
                    if (outcome.kind !== 'arrived' && deps.documentSessionKey.value === sessionKey && !activeIsExplicitJump) {
                        const latest = resolveSessionHistoryState(deps.state.value, sessionKey);
                        if (latest.minDistance === 'any') {
                            commitState(
                                Object.freeze({
                                    ...latest,
                                    sessionKey,
                                    minDistance: 'far',
                                }),
                            );
                        }
                    }
                });
            }
        },
        { flush: 'sync' },
    );

    watchDebounced(
        [readerInteractionEpoch, navigationTicketId, deps.currentPage, deps.isShown],
        () => {
            settle();
        },
        { debounce: VIEW_NAVIGATION_HISTORY_SETTLE_MS },
    );

    // The indicator may advance before the captured reading point leaves the sheet.
    const here = computed(() => {
        const ticket = deps.openSurface.navigationTicket.value;
        if (ticket) {
            const target = getTicketHistoryAnchor(ticket);
            return target ? clampAnchorToDocument(target, deps.totalPages.value) : createPageTopAnchor(deps.navigationPage.value);
        }
        // Capture also depends on scrolling within a single page.
        void readerInteractionEpoch.value;
        void deps.currentPage.value;
        return readLiveAnchor() ?? createPageTopAnchor(deps.navigationPage.value);
    });

    const canNavigateBack = computed(() => {
        if (!isInteractive.value) {
            return false;
        }
        return peekNavigationBack(currentState.value, here.value, deps.viewMode.value, deps.totalPages.value) !== null;
    });

    const canNavigateForward = computed(() => {
        if (!isInteractive.value) {
            return false;
        }
        return peekNavigationForward(currentState.value, here.value, deps.viewMode.value, deps.totalPages.value) !== null;
    });

    function step(direction: 'back' | 'forward'): boolean {
        const sessionKey = deps.documentSessionKey.value;
        const total = Math.trunc(deps.totalPages.value);
        if (sessionKey === null || total < 1) {
            return false;
        }
        const viewMode = deps.viewMode.value;
        const state = resolveSessionHistoryState(deps.state.value, sessionKey);
        const ticket = deps.openSurface.navigationTicket.value;
        const hit =
            direction === 'back'
                ? peekNavigationBack(state, here.value, viewMode, total)
                : peekNavigationForward(state, here.value, viewMode, total);
        if (!hit) {
            return false;
        }

        const live = ticket && !getTicketHistoryAnchor(ticket) ? null : here.value;

        let nextBack = state.back;
        let nextForward = state.forward;
        if (direction === 'back') {
            if (hit.kind === 'rest') {
                nextForward = live ? Object.freeze([{ anchor: live, distance: state.minDistance }]) : Object.freeze([]);
            } else {
                nextBack = Object.freeze(state.back.slice(0, hit.index));
                nextForward = live
                    ? pushHistoryAnchor(state.forward, { anchor: live, distance: hit.distance }, viewMode, total)
                    : state.forward;
            }
        } else if (hit.kind === 'stack') {
            nextForward = Object.freeze(state.forward.slice(0, hit.index));
            nextBack = live ? pushHistoryAnchor(state.back, { anchor: live, distance: hit.distance }, viewMode, total) : state.back;
        }

        const previousState = deps.state.value;
        const committedState = Object.freeze({
            sessionKey,
            back: nextBack,
            forward: nextForward,
            rest: null,
            minDistance: 'far' as const,
        });
        commitState(committedState);
        const clamped = clampAnchorToDocument(hit.anchor, total);
        const nextTicket = deps.openSurface.navigate(createPageNavigationRequest(clamped.page, 'history', clamped));
        if (!nextTicket) {
            commitState(previousState);
            return false;
        }
        void nextTicket.finished.then((outcome) => {
            const latest = deps.state.value;
            const stacksUnchanged =
                latest.sessionKey === committedState.sessionKey &&
                latest.back === committedState.back &&
                latest.forward === committedState.forward;
            if (
                (outcome.kind === 'failed' || (outcome.kind === 'superseded' && outcome.by === 'user-input')) &&
                stacksUnchanged &&
                deps.openSurface.snapshot.value.committedViewport?.viewportIntentId !== nextTicket.id
            ) {
                commitState(previousState);
            }
        });
        return true;
    }

    return {
        canNavigateBack,
        canNavigateForward,
        goBack: () => step('back'),
        goForward: () => step('forward'),
    };
};
