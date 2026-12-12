import { describe, expect, it } from 'vitest';
import {
    createEmptyDocumentViewportSession,
    reduceDocumentViewportSession,
    resolveDocumentViewportCurrentPage,
} from '@app/modules/document-viewer/runtime/documentOpenSurfaceReducer';
import type {
    IDocumentViewportCommitFence,
    IDocumentViewportRenderFence,
    IDocumentViewportSessionState,
    TDocumentViewportSessionEvent,
} from '@app/modules/document-viewer/runtime/documentOpenSurfaceReducer';

const identity = {
    documentId: 'document-a',
    revision: 'revision-a',
} as const;

function renderFence(
    state: IDocumentViewportSessionState,
    overrides: Partial<IDocumentViewportRenderFence> = {},
): IDocumentViewportRenderFence {
    return {
        generation: state.generation,
        revision: state.identity?.revision ?? 'missing',
        pageNumber: state.requestedPage,
        viewportIntentId: state.viewportIntent?.id ?? 'missing',
        renderVersion: 1,
        requestId: 1,
        ...overrides,
    };
}

function viewportFence(
    state: IDocumentViewportSessionState,
    overrides: Partial<IDocumentViewportCommitFence> = {},
): IDocumentViewportCommitFence {
    return {
        generation: state.generation,
        revision: state.identity?.revision ?? 'missing',
        pageNumber: state.requestedPage,
        viewportIntentId: state.viewportIntent?.id ?? 'missing',
        geometryRevision: 1,
        interactionEpoch: 1,
        ...overrides,
    };
}

class SessionHarness {
    state = createEmptyDocumentViewportSession();

    dispatch(event: TDocumentViewportSessionEvent) {
        const result = reduceDocumentViewportSession(this.state, event);
        if (result.accepted) {
            this.state = result.state;
        }
        return result;
    }

    openWithMetadata(pageNumber = 1, pageCount = 10) {
        const result = this.dispatch({
            type: 'open-requested',
            identity,
            viewportIntentId: 'open-intent',
            initialPage: pageNumber,
        });
        this.dispatch({
            type: 'metadata-ready',
            generation: this.state.generation,
            pageCount,
        });
        return result;
    }

    settleCurrentPage() {
        const render = renderFence(this.state);
        expect(
            this.dispatch({
                type: 'render-started',
                fence: render,
            }).accepted,
        ).toBe(true);
        expect(
            this.dispatch({
                type: 'canvas-committed',
                fence: render,
            }).accepted,
        ).toBe(true);
        expect(
            this.dispatch({
                type: 'viewport-committed',
                fence: viewportFence(this.state),
            }).accepted,
        ).toBe(true);
        expect(
            this.dispatch({
                type: 'visual-ready',
                fence: render,
            }).accepted,
        ).toBe(true);
    }
}

describe('DocumentViewportSession', () => {
    it('accepts rapid pre-metadata navigation, keeps only latest intent, and clamps on metadata', () => {
        const harness = new SessionHarness();
        harness.dispatch({
            type: 'open-requested',
            identity,
            viewportIntentId: 'open-intent',
        });

        const first = harness.dispatch({
            type: 'navigation-requested',
            pageNumber: 12,
            viewportIntentId: 'nav-1',
        });
        const latest = harness.dispatch({
            type: 'navigation-requested',
            pageNumber: 99,
            viewportIntentId: 'nav-2',
        });

        expect(first.accepted).toBe(true);
        expect(latest.accepted).toBe(true);
        expect(harness.state.requestedPage).toBe(99);
        expect(harness.state.viewportIntent).toMatchObject({
            id: 'nav-2',
            pageNumber: 99,
        });
        expect(harness.state.visual).toMatchObject({
            kind: 'page',
            presentation: 'skeleton',
            pageNumber: 99,
        });

        harness.dispatch({
            type: 'metadata-ready',
            generation: harness.state.generation,
            pageCount: 20,
        });
        expect(harness.state.requestedPage).toBe(20);
        expect(harness.state.viewportIntent).toMatchObject({
            id: 'nav-2',
            pageNumber: 20,
        });
        expect(harness.state.visual).toMatchObject({
            kind: 'page',
            presentation: 'skeleton',
            pageNumber: 20,
        });
    });

    it('keeps the target not-ready until both canvas and viewport commit', () => {
        const harness = new SessionHarness();
        harness.openWithMetadata();
        harness.settleCurrentPage();
        harness.dispatch({
            type: 'navigation-requested',
            pageNumber: 2,
            viewportIntentId: 'nav-canvas-first',
        });
        const render = renderFence(harness.state, { requestId: 2 });
        harness.dispatch({
            type: 'render-started',
            fence: render,
        });
        harness.dispatch({
            type: 'canvas-committed',
            fence: render,
        });

        expect(harness.state.visual).toMatchObject({
            kind: 'page',
            presentation: 'skeleton',
            pageNumber: 2,
        });
        expect(harness.state.committedPage).toBe(1);

        harness.dispatch({
            type: 'viewport-committed',
            fence: viewportFence(harness.state),
        });
        expect(harness.state.visual).toMatchObject({
            kind: 'page',
            presentation: 'canvas',
            pageNumber: 2,
        });
    });

    it.each([
        ['before', 'viewport'],
        ['after', 'render'],
    ] as const)(
        'commits same-page refinements %s visual readiness with %s first without leaving an unmatched staged fence',
        (timing, first) => {
            const harness = new SessionHarness();
            harness.openWithMetadata();
            harness.settleCurrentPage();
            harness.dispatch({
                type: 'navigation-requested',
                pageNumber: 2,
                viewportIntentId: 'nav-refinement',
            });
            const initialRender = renderFence(harness.state);
            harness.dispatch({
                type: 'render-started',
                fence: initialRender,
            });
            harness.dispatch({
                type: 'canvas-committed',
                fence: initialRender,
            });
            harness.dispatch({
                type: 'viewport-committed',
                fence: viewportFence(harness.state),
            });
            if (timing === 'after') {
                harness.dispatch({
                    type: 'visual-ready',
                    fence: initialRender,
                });
            }
            const previousRender = harness.state.committedRenderFence;
            const previousViewport = harness.state.committedViewportFence;
            const refinementRender = renderFence(harness.state, {
                renderVersion: 2,
                requestId: 2,
            });
            const refinementViewport = viewportFence(harness.state, { geometryRevision: 2 });

            expect(
                harness.dispatch({
                    type: 'page-observed',
                    generation: harness.state.generation,
                    pageNumber: 6,
                }).accepted,
            ).toBe(true);
            expect(resolveDocumentViewportCurrentPage(harness.state)).toBe(6);
            harness.dispatch({
                type: 'render-started',
                fence: refinementRender,
            });
            if (first === 'viewport') {
                expect(
                    harness.dispatch({
                        type: 'viewport-committed',
                        fence: refinementViewport,
                    }).accepted,
                ).toBe(true);
                expect(harness.state.lifecycle).toBe('transitioning');
                expect(harness.state.stagedViewportFence).toBeNull();
                expect(harness.state.committedRenderFence).toEqual(previousRender);
                expect(harness.state.committedViewportFence).toEqual(refinementViewport);
                expect(resolveDocumentViewportCurrentPage(harness.state)).toBe(2);
            }

            expect(
                harness.dispatch({
                    type: 'canvas-committed',
                    fence: refinementRender,
                }).accepted,
            ).toBe(true);
            expect(harness.state.stagedRenderFence).toBeNull();
            expect(harness.state.stagedViewportFence).toBeNull();
            expect(harness.state.committedRenderFence).toEqual(refinementRender);
            expect(harness.state.committedViewportFence).toEqual(first === 'viewport' ? refinementViewport : previousViewport);
            expect(resolveDocumentViewportCurrentPage(harness.state)).toBe(first === 'render' ? 6 : 2);
            if (first === 'render') {
                expect(
                    harness.dispatch({
                        type: 'viewport-committed',
                        fence: refinementViewport,
                    }).accepted,
                ).toBe(true);
                expect(resolveDocumentViewportCurrentPage(harness.state)).toBe(2);
            }
            expect(harness.state.committedViewportFence).toEqual(refinementViewport);
            if (timing === 'before') {
                expect(
                    harness.dispatch({
                        type: 'visual-ready',
                        fence: refinementRender,
                    }).accepted,
                ).toBe(true);
            }
            expect(harness.state.lifecycle).toBe('ready');
            expect(harness.state.stagedRenderFence).toBeNull();
            expect(harness.state.stagedViewportFence).toBeNull();
        },
    );

    it('separates settled page observation from commands and lets user scroll supersede navigation', () => {
        const harness = new SessionHarness();
        harness.openWithMetadata(1, 20);
        harness.settleCurrentPage();

        expect(
            harness.dispatch({
                type: 'page-observed',
                generation: harness.state.generation,
                pageNumber: 6,
            }).accepted,
        ).toBe(true);
        expect(harness.state).toMatchObject({
            lifecycle: 'ready',
            requestedPage: 1,
            committedPage: 1,
            observedPage: 6,
        });

        harness.dispatch({
            type: 'navigation-requested',
            pageNumber: 12,
            viewportIntentId: 'nav-superseded',
        });
        expect(harness.state).toMatchObject({
            lifecycle: 'transitioning',
            requestedPage: 12,
            committedPage: 1,
            observedPage: 6,
        });
        expect(harness.state.committedRenderFence?.pageNumber).toBe(1);
        expect(harness.state.committedViewportFence?.pageNumber).toBe(1);

        expect(
            harness.dispatch({
                type: 'viewport-committed',
                fence: viewportFence(harness.state),
            }).accepted,
        ).toBe(true);
        expect(harness.state.stagedViewportFence?.pageNumber).toBe(12);
        expect(harness.state.committedViewportFence?.pageNumber).toBe(1);

        const superseded = harness.dispatch({
            type: 'navigation-superseded-by-user',
            generation: harness.state.generation,
            pageNumber: 8,
        });
        expect(superseded.accepted).toBe(true);
        expect(harness.state).toMatchObject({
            lifecycle: 'ready',
            requestedPage: 1,
            committedPage: 1,
            observedPage: 8,
            viewportIntent: { pageNumber: 1 },
            renderFence: null,
            stagedRenderFence: null,
            stagedViewportFence: null,
            visual: {
                kind: 'page',
                pageNumber: 1,
                presentation: 'canvas',
            },
        });
    });

    it('rejects stale generation, render, revision, page, and viewport-intent commits', () => {
        const harness = new SessionHarness();
        harness.openWithMetadata();
        const activeRender = renderFence(harness.state);
        harness.dispatch({
            type: 'render-started',
            fence: activeRender,
        });
        const staleFences: IDocumentViewportRenderFence[] = [
            {
                ...activeRender,
                generation: 0,
            },
            {
                ...activeRender,
                revision: 'old-revision',
            },
            {
                ...activeRender,
                pageNumber: 2,
            },
            {
                ...activeRender,
                viewportIntentId: 'old-intent',
            },
            {
                ...activeRender,
                requestId: 999,
            },
        ];
        for (const fence of staleFences) {
            expect(
                harness.dispatch({
                    type: 'canvas-committed',
                    fence,
                }).accepted,
            ).toBe(false);
        }
        expect(
            harness.dispatch({
                type: 'viewport-committed',
                fence: viewportFence(harness.state, { viewportIntentId: 'old-intent' }),
            }).accepted,
        ).toBe(false);
        expect(harness.state.committedRenderFence).toBeNull();
        expect(harness.state.committedViewportFence).toBeNull();
        expect(harness.state.stagedRenderFence).toBeNull();
        expect(harness.state.stagedViewportFence).toBeNull();
    });
});
