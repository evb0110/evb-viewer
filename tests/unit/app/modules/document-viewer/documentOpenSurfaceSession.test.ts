import { createPageNavigationRequest } from '@app/modules/document-viewer/navigation/documentNavigationRequest';
import { describe, expect, it } from 'vitest';
import {
    createDocumentOpenSurfaceSession,
    shouldProjectDocumentViewportScroll,
    whenDocumentOpeningPlaced,
} from '@app/modules/document-viewer/runtime/documentOpenSurfaceSession';
import type { IDocumentOpenSurfaceRenderFence } from '@app/modules/document-viewer/runtime/documentOpenSurfaceSession';

const DEFAULT_LAYOUT_GEOMETRY = {
    width: 612,
    height: 792,
    margin: 20,
};

function beginSurface(session: ReturnType<typeof createDocumentOpenSurfaceSession>, documentId = 'a.pdf', documentRevision = 'rev-a') {
    return session.begin({
        documentId,
        documentRevision,
        ...(documentRevision.startsWith('open-intent:') ? { provisional: true } : {}),
    });
}

function commitDefaultGeometry(
    session: ReturnType<typeof createDocumentOpenSurfaceSession>,
    generation: number,
    overrides: Partial<typeof DEFAULT_LAYOUT_GEOMETRY> = {},
) {
    return session.commitGeometry(generation, {
        ...DEFAULT_LAYOUT_GEOMETRY,
        ...overrides,
    });
}

function createRenderFence(
    session: ReturnType<typeof createDocumentOpenSurfaceSession>,
    generation: number,
    documentRevision = 'rev-a',
    overrides: Partial<{
        renderVersion: number;
        requestId: number;
        pageNumber: number;
    }> = {},
) {
    return session.createRenderFence({
        generation,
        documentRevision,
        renderVersion: 1,
        requestId: 1,
        pageNumber: 1,
        ...overrides,
    })!;
}

function commitReadySurface(session: ReturnType<typeof createDocumentOpenSurfaceSession>, fence: IDocumentOpenSurfaceRenderFence) {
    session.commitCanvas(fence);
    session.commitViewport(createViewportCommit(fence));
    session.markReady(fence);
}

function openingGeometry(
    documentId: string,
    pageCount: number,
    overrides: Partial<{
        pageNumber: number;
        width: number;
        height: number;
        rotation: number;
    }> = {},
) {
    return {
        documentId,
        pageNumber: 1,
        pageCount,
        width: 612,
        height: 792,
        rotation: 0,
        ...overrides,
    };
}

function openingFrame(
    generation: number,
    overrides: Partial<{
        ownerId: string;
        pageNumber: number;
        intentKey: string;
        style: {
            width: string;
            height: string;
        };
    }> = {},
) {
    return {
        generation,
        ownerId: 'pdf',
        pageNumber: 1,
        intentKey: 'fit-width:1',
        style: {
            width: '612px',
            height: '792px',
        },
        ...overrides,
    };
}

function createViewportCommit(fence: IDocumentOpenSurfaceRenderFence) {
    return {
        generation: fence.generation,
        documentRevision: fence.documentRevision,
        viewportIntentId: fence.viewportIntentId,
        documentGeometryRevision: 1,
        interactionEpoch: 0,
        pageNumber: fence.pageNumber,
        left: 0,
        top: 0,
    };
}

describe('document open surface session', () => {
    it('starts a restored open transaction at its semantic page and rejects mismatched cached geometry', () => {
        const session = createDocumentOpenSurfaceSession();
        const generation = session.begin(
            {
                documentId: 'scan.djvu',
                documentRevision: 'open-intent:restore',
            },
            {
                documentId: 'scan.djvu',
                pageNumber: 1,
                pageCount: 1532,
                width: 612,
                height: 792,
                rotation: 0,
            },
            880,
        );

        expect(session.viewportSession.value).toMatchObject({
            generation,
            lifecycle: 'opening',
            requestedPage: 880,
            viewportIntent: { pageNumber: 880 },
        });
        expect(session.snapshot.value.openingPageGeometry).toBeNull();
    });

    it('projects free scroll as observation and recovers a pending navigation without a skeleton state', () => {
        const session = createDocumentOpenSurfaceSession();
        const generation = beginSurface(session, 'scan.pdf', 'revision-1');
        session.metadataReady(20);
        commitDefaultGeometry(session, generation);
        const fence = createRenderFence(session, generation, 'revision-1');
        commitReadySurface(session, fence);

        expect(session.observeViewportPage(6)).toBe(6);
        expect(session.viewportSession.value).toMatchObject({
            lifecycle: 'ready',
            requestedPage: 1,
            committedPage: 1,
            observedPage: 6,
        });
        expect(session.invalidateResidentVisual(1)).toBe(false);
        expect(session.viewportSession.value).toMatchObject({
            lifecycle: 'ready',
            requestedPage: 1,
            committedPage: 1,
            observedPage: 6,
        });

        session.requestNavigation(12);
        expect(session.viewportSession.value.lifecycle).toBe('transitioning');
        const targetFence = createRenderFence(session, generation, 'revision-1', {
            renderVersion: 1,
            requestId: 2,
            pageNumber: 12,
        });
        expect(session.commitViewport(createViewportCommit(targetFence))).toBe(true);
        expect(session.viewportSession.value.stagedViewportFence?.pageNumber).toBe(12);
        expect(session.viewportSession.value.committedViewportFence?.pageNumber).toBe(1);
        expect(session.observeViewportPage(8, { supersedeNavigation: true })).toBe(8);
        expect(session.viewportSession.value).toMatchObject({
            lifecycle: 'ready',
            requestedPage: 1,
            committedPage: 1,
            observedPage: 8,
            stagedRenderFence: null,
            stagedViewportFence: null,
        });
        expect(session.snapshot.value).toMatchObject({
            phase: 'ready',
            presentation: 'committed',
        });
    });

    it('invalidates an out-of-range committed page when refreshed metadata shrinks', () => {
        const session = createDocumentOpenSurfaceSession();
        const generation = beginSurface(session, 'edited.pdf', 'pdf:1');
        session.metadataReady(12);
        commitDefaultGeometry(session, generation);
        const openingFence = createRenderFence(session, generation, 'pdf:1');
        commitReadySurface(session, openingFence);
        session.requestNavigation(7);
        const pageSevenFence = createRenderFence(session, generation, 'pdf:1', {
            renderVersion: 1,
            requestId: 2,
            pageNumber: 7,
        });
        commitReadySurface(session, pageSevenFence);
        session.requestNavigation(8);
        expect(session.observeViewportPage(7, { supersedeNavigation: true })).toBe(7);
        expect(session.viewportSession.value).toMatchObject({
            lifecycle: 'ready',
            requestedPage: 7,
            committedPage: 7,
            viewportIntent: { pageNumber: 7 },
        });

        expect(() => session.metadataReady(3)).not.toThrow();
        expect(session.viewportSession.value).toMatchObject({
            lifecycle: 'transitioning',
            requestedPage: 3,
            committedPage: null,
            observedPage: null,
            pageCount: 3,
            renderFence: null,
            stagedRenderFence: null,
            stagedViewportFence: null,
            committedRenderFence: null,
            committedViewportFence: null,
            viewportIntent: { pageNumber: 3 },
            visual: {
                kind: 'page',
                pageNumber: 3,
                presentation: 'skeleton',
            },
        });
        expect(session.snapshot.value).toMatchObject({
            phase: 'geometry-committed',
            presentation: 'page-shell',
            committedRender: null,
            committedViewport: null,
        });
        expect(session.commitCanvas(pageSevenFence)).toBe(false);
        expect(session.commitViewport(createViewportCommit(pageSevenFence))).toBe(false);
        expect(session.markReady(pageSevenFence)).toBe(false);
        expect(session.viewportSession.value.visual).toMatchObject({
            kind: 'page',
            pageNumber: 3,
            presentation: 'skeleton',
        });
        expect(session.snapshot.value).toMatchObject({
            phase: 'geometry-committed',
            presentation: 'page-shell',
            committedRender: null,
            committedViewport: null,
        });

        const pageThreeFence = createRenderFence(session, generation, 'pdf:1', {
            renderVersion: 1,
            requestId: 3,
            pageNumber: 3,
        });
        commitReadySurface(session, pageThreeFence);
        expect(session.viewportSession.value).toMatchObject({
            lifecycle: 'ready',
            requestedPage: 3,
            committedPage: 3,
            pageCount: 3,
        });
    });

    it('orders same-page commands by ticket and rejects the earlier placement', async () => {
        const session = createDocumentOpenSurfaceSession();
        beginSurface(session);
        session.metadataReady(10);
        const first = session.navigate({
            ...createPageNavigationRequest(7, 'search'),
            target: {
                kind: 'text-anchor',
                page: 7,
                text: 'first passage',
            },
        })!;
        const second = session.navigate({
            ...createPageNavigationRequest(7, 'search'),
            target: {
                kind: 'text-anchor',
                page: 7,
                text: 'second passage',
            },
        })!;
        await expect(first.finished).resolves.toEqual({
            kind: 'superseded',
            by: 'command',
        });
        expect(first.signal.aborted).toBe(true);
        expect(session.navigationTicket.value?.request.target).toEqual(second.request.target);
        expect(
            session.reportNavigation(first, {
                kind: 'placed',
                page: 7,
                left: 0,
                top: 700,
                geometryRevision: 1,
                interactionEpoch: 0,
            }),
        ).toBe(false);
        expect(
            session.reportNavigation(second, {
                kind: 'placed',
                page: 7,
                left: 0,
                top: 770,
                geometryRevision: 1,
                interactionEpoch: 0,
            }),
        ).toBe(true);
        expect(session.viewportSession.value.observedPage).toBe(7);
        expect(session.snapshot.value.committedViewport?.top).toBe(770);
        expect(session.snapshot.value.phase).not.toBe('ready');
    });

    it('owns unresolved destinations before resolution and ends pending work on close', async () => {
        const session = createDocumentOpenSurfaceSession();
        beginSurface(session);
        const named = session.navigate({
            ...createPageNavigationRequest(1, 'bookmark'),
            target: {
                kind: 'named-dest',
                destination: 'chapter',
            },
        })!;
        expect(session.viewportSession.value.viewportIntent?.pageNumber).toBeNull();
        const replacement = session.navigate(createPageNavigationRequest(9, 'toolbar'))!;
        expect(
            session.reportNavigation(named, {
                kind: 'resolved',
                page: 3,
            }),
        ).toBe(false);
        expect(session.navigationTicket.value?.id).toBe(replacement.id);
        session.reset();
        await expect(replacement.finished).resolves.toEqual({ kind: 'document-ended' });
        expect(
            session.reportNavigation(replacement, {
                kind: 'arrived',
                page: 9,
            }),
        ).toBe(false);
        expect(session.navigationTicket.value).toBeNull();
        expect(session.viewportSession.value.lifecycle).toBe('empty');
    });

    it('keeps a newer command when placement publishes synchronously to an observer', async () => {
        const session = createDocumentOpenSurfaceSession();
        beginSurface(session);
        const first = session.navigate(createPageNavigationRequest(7, 'toolbar'))!;
        const stop = watch(
            () => session.viewportSession.value.observedPage,
            (page) => {
                if (page === 7) {
                    session.navigate(createPageNavigationRequest(9, 'toolbar'));
                }
            },
            { flush: 'sync' },
        );
        expect(
            session.reportNavigation(first, {
                kind: 'placed',
                page: 7,
                left: 0,
                top: 700,
                geometryRevision: 1,
                interactionEpoch: 0,
            }),
        ).toBe(false);
        stop();
        await expect(first.finished).resolves.toEqual({
            kind: 'superseded',
            by: 'command',
        });
        expect(session.navigationTicket.value?.request.target).toEqual({
            kind: 'page',
            page: 9,
        });
        expect(session.viewportSession.value.observedPage).toBe(7);
    });

    it('finishes a failed page request and accepts navigation to another page', async () => {
        const session = createDocumentOpenSurfaceSession();
        beginSurface(session);
        const failed = session.navigate(createPageNavigationRequest(7, 'toolbar'))!;
        expect(
            session.reportNavigation(failed, {
                kind: 'failed',
                reason: 'raster-failed',
            }),
        ).toBe(true);
        await expect(failed.finished).resolves.toEqual({
            kind: 'failed',
            reason: 'raster-failed',
        });
        expect(session.navigationTicket.value).toBeNull();
        const retry = session.navigate(createPageNavigationRequest(9, 'toolbar'));
        expect(retry?.request.target).toEqual({
            kind: 'page',
            page: 9,
        });
        expect(session.viewportSession.value.lifecycle).toBe('transitioning');
    });

    it('takes opening geometry only for the page the open presents', () => {
        const session = createDocumentOpenSurfaceSession();
        const generation = beginSurface(session, 'scan.djvu', 'open-intent:1');

        expect(session.requestNavigation(18)).toBe(18);
        // The first page's shape is not page 18's: the open stays on its bare
        // background rather than show page 18 at page 1's size.
        expect(
            session.commitOpeningPageGeometry(
                generation,
                openingGeometry('scan.djvu', 100, {
                    pageNumber: 1,
                    width: 600,
                    height: 800,
                    rotation: 0,
                }),
            ),
        ).toBe(false);
        expect(session.snapshot.value.openingPageGeometry).toBeNull();
        expect(session.snapshot.value.presentation).toBe('idle');

        expect(
            session.commitOpeningPageGeometry(
                generation,
                openingGeometry('scan.djvu', 100, {
                    pageNumber: 18,
                    width: 500,
                    height: 900,
                    rotation: 0,
                }),
            ),
        ).toBe(true);
        expect(session.snapshot.value.openingPageGeometry).toMatchObject({
            pageNumber: 18,
            width: 500,
            height: 900,
        });
    });
    it('rejects opening geometry that belongs to a different document identity', () => {
        const session = createDocumentOpenSurfaceSession();
        const wrongGeometry = {
            documentId: 'wrong.pdf',
            pageNumber: 7,
            pageCount: 10,
            width: 612,
            height: 792,
            rotation: 0,
        };
        const generation = session.begin(
            {
                documentId: 'expected.pdf',
                documentRevision: 'open-intent:1',
            },
            wrongGeometry,
        );

        expect(session.snapshot.value.openingPageGeometry).toBeNull();
        expect(session.viewportSession.value.requestedPage).toBe(1);
        expect(session.commitOpeningPageGeometry(generation, wrongGeometry)).toBe(false);
        expect(session.snapshot.value.openingPageGeometry).toBeNull();
    });

    it('atomically promotes a provisional revision without revoking its visual generation', () => {
        const session = createDocumentOpenSurfaceSession();
        const generation = beginSurface(session, 'pending.pdf', 'open-intent:1');
        session.requestNavigation(6);
        const provisionalFence = createRenderFence(session, generation, 'open-intent:1', {
            renderVersion: 1,
            requestId: 1,
            pageNumber: 6,
        });
        const provisionalViewport = createViewportCommit(provisionalFence);

        const claimedGeneration = session.acquireSource(
            {
                documentId: 'pending.pdf',
                documentRevision: 'canonical-revision',
            },
            session.snapshot.value.generation,
        );

        expect(claimedGeneration).toBe(generation);
        expect(session.snapshot.value.identity?.documentRevision).toBe('canonical-revision');
        expect(session.viewportSession.value).toMatchObject({
            generation,
            requestedPage: 6,
            identity: {
                documentId: 'pending.pdf',
                revision: 'canonical-revision',
            },
        });
        expect(
            session.createRenderFence({
                ...provisionalFence,
                generation: claimedGeneration!,
            }),
        ).toBeNull();
        expect(session.commitCanvas(provisionalFence)).toBe(false);
        expect(session.commitViewport(provisionalViewport)).toBe(false);
        expect(
            session.createRenderFence({
                ...provisionalFence,
                generation: claimedGeneration!,
                documentRevision: 'canonical-revision',
            })?.documentRevision,
        ).toBe('canonical-revision');
    });

    it('rejects caller revision mismatches instead of relabelling render evidence', () => {
        const session = createDocumentOpenSurfaceSession();
        const generation = beginSurface(session, 'pending.pdf', 'load:1');
        const input = {
            generation,
            documentRevision: 'open-intent:1',
            renderVersion: 1,
            requestId: 1,
            pageNumber: 1,
        };

        expect(session.createRenderFence(input)).toBeNull();
        expect(
            session.createRenderFence({
                ...input,
                documentRevision: 'load:1',
            }),
        ).toEqual({
            ...input,
            documentRevision: 'load:1',
            viewportIntentId: 'open:1',
        });
    });

    it("opens the loader's source in a new generation when a provisional visual is already committed", () => {
        const session = createDocumentOpenSurfaceSession();
        const generation = beginSurface(session, 'pending.pdf', 'open-intent:1');
        commitDefaultGeometry(session, generation);
        const fence = createRenderFence(session, generation, 'open-intent:1');
        expect(session.commitCanvas(fence)).toBe(true);
        expect(session.commitViewport(createViewportCommit(fence))).toBe(true);
        const claimedGeneration = session.acquireSource(
            {
                documentId: 'pending.pdf',
                documentRevision: 'load:1',
            },
            generation,
        );
        expect(claimedGeneration).toBe(generation + 1);
        expect(session.snapshot.value.generation).toBe(claimedGeneration);
        expect(session.snapshot.value.identity?.documentRevision).toBe('load:1');
        expect(session.markReady(fence)).toBe(false);
    });

    it('rejects a stale source acquisition after another document owns the surface', () => {
        const session = createDocumentOpenSurfaceSession();
        const first = session.begin({
            documentId: 'a.pdf',
            documentRevision: 'rev-a',
        });
        const second = session.begin({
            documentId: 'b.pdf',
            documentRevision: 'rev-b',
        });
        expect(
            session.acquireSource(
                {
                    documentId: 'a.pdf',
                    documentRevision: 'late-a',
                },
                first,
            ),
        ).toBeNull();
        expect(
            session.acquireSource(
                {
                    documentId: 'a.pdf',
                    documentRevision: 'late-a',
                },
                second,
            ),
        ).toBeNull();
        expect(session.snapshot.value.generation).toBe(second);
        expect(session.snapshot.value.identity?.documentId).toBe('b.pdf');
    });

    it('rejects every late commit after teardown reset and a replacement begin', () => {
        const session = createDocumentOpenSurfaceSession();
        const firstGeneration = session.begin(
            {
                documentId: 'a.pdf',
                documentRevision: 'rev-a',
            },
            {
                documentId: 'a.pdf',
                pageNumber: 1,
                pageCount: 1,
                width: 612,
                height: 792,
                rotation: 0,
            },
        );
        expect(
            session.commitGeometry(firstGeneration, {
                width: 612,
                height: 792,
                margin: 20,
            }),
        ).toBe(true);
        const staleFence = session.createRenderFence({
            generation: firstGeneration,
            documentRevision: 'rev-a',
            renderVersion: 1,
            requestId: 1,
            pageNumber: 1,
        });
        expect(staleFence).not.toBeNull();

        session.reset();
        const replacementGeneration = session.begin({
            documentId: 'b.pdf',
            documentRevision: 'rev-b',
        });

        expect(session.commitCanvas(staleFence!)).toBe(false);
        expect(
            session.commitOpeningPageGeometry(
                firstGeneration,
                openingGeometry('a.pdf', 1, {
                    pageNumber: 1,
                    width: 612,
                    height: 792,
                    rotation: 0,
                }),
            ),
        ).toBe(false);
        expect(session.snapshot.value).toMatchObject({
            generation: replacementGeneration,
            identity: {
                documentId: 'b.pdf',
                documentRevision: 'rev-b',
            },
            phase: 'pending',
            openingPageGeometry: null,
            openingPageFrame: null,
            committedRender: null,
            committedViewport: null,
        });
    });

    it('requires exact committed render identity before releasing the surface', () => {
        const session = createDocumentOpenSurfaceSession();
        const generation = beginSurface(session, 'a.pdf', 'rev-a');
        expect(
            session.commitGeometry(generation, {
                width: 612,
                height: 792,
                margin: 20,
            }),
        ).toBe(true);
        const committedFence = createRenderFence(session, generation, 'rev-a', {
            renderVersion: 3,
            requestId: 7,
            pageNumber: 1,
        });
        const differentRequest = {
            ...committedFence,
            requestId: 8,
        };

        expect(session.commitCanvas(committedFence)).toBe(true);
        expect(session.markReady(differentRequest)).toBe(false);
        expect(session.snapshot.value.phase).toBe('canvas-committed');
        expect(
            session.commitViewport(
                createViewportCommit({
                    ...differentRequest,
                    pageNumber: 2,
                }),
            ),
        ).toBe(false);
        expect(session.snapshot.value.phase).toBe('canvas-committed');
        expect(session.snapshot.value.committedViewport).toBeNull();
        expect(session.commitViewport(createViewportCommit(committedFence))).toBe(true);
        expect(session.snapshot.value.phase).toBe('viewport-committed');
        expect(session.markReady(committedFence)).toBe(true);
        expect(session.snapshot.value).toMatchObject({
            phase: 'ready',
            presentation: 'committed',
        });
    });

    it('settles ready-phase navigation from the current requested-page render and viewport commits', () => {
        const session = createDocumentOpenSurfaceSession();
        const generation = beginSurface(session, 'scan.djvu', 'djvu:1');
        session.metadataReady(12);
        session.commitGeometry(generation, {
            width: 612,
            height: 792,
            margin: 16,
        });
        const openingFence = createRenderFence(session, generation, 'djvu:1');
        session.commitCanvas(openingFence);
        session.commitViewport(createViewportCommit(openingFence));
        expect(session.markReady(openingFence)).toBe(true);

        expect(session.requestNavigation(7)).toBe(7);
        const navigationFence = createRenderFence(session, generation, 'djvu:1', {
            renderVersion: 1,
            requestId: 2,
            pageNumber: 7,
        });
        expect(session.commitCanvas(openingFence)).toBe(false);
        expect(session.commitCanvas(navigationFence)).toBe(true);
        expect(session.commitViewport(createViewportCommit(navigationFence))).toBe(true);
        expect(session.markReady(navigationFence)).toBe(true);

        expect(session.viewportSession.value).toMatchObject({
            lifecycle: 'ready',
            requestedPage: 7,
            committedPage: 7,
            visual: {
                kind: 'page',
                pageNumber: 7,
                presentation: 'canvas',
            },
        });
        expect(session.snapshot.value).toMatchObject({
            phase: 'ready',
            presentation: 'committed',
            committedRender: navigationFence,
            committedViewport: { pageNumber: 7 },
        });
    });

    it('does not bind a late opening-page completion to a newer early-navigation intent', () => {
        const session = createDocumentOpenSurfaceSession();
        const generation = beginSurface(session, 'scan.pdf', 'pdf:1');
        session.metadataReady(20);
        commitDefaultGeometry(session, generation);
        const openingFence = createRenderFence(session, generation, 'pdf:1');
        const openingViewport = createViewportCommit(openingFence);

        expect(session.requestNavigation(7)).toBe(7);
        expect(
            session.createRenderFence({
                generation,
                documentRevision: 'pdf:1',
                renderVersion: 2,
                requestId: 2,
                pageNumber: 1,
            }),
        ).toBeNull();
        expect(session.commitCanvas(openingFence)).toBe(false);
        expect(session.commitViewport(openingViewport)).toBe(false);
        expect(session.snapshot.value).toMatchObject({
            phase: 'geometry-committed',
            committedRender: null,
            committedViewport: null,
        });
        expect(session.viewportSession.value).toMatchObject({
            lifecycle: 'opening',
            requestedPage: 7,
            committedRenderFence: null,
            committedViewportFence: null,
        });

        const navigationFence = createRenderFence(session, generation, 'pdf:1', {
            renderVersion: 1,
            requestId: 3,
            pageNumber: 7,
        });
        expect(navigationFence.viewportIntentId).not.toBe(openingFence.viewportIntentId);
        expect(session.commitCanvas(navigationFence)).toBe(true);
        expect(session.commitViewport(createViewportCommit(navigationFence))).toBe(true);
        expect(session.markReady(navigationFence)).toBe(true);
        expect(session.viewportSession.value.committedPage).toBe(7);
    });

    it('terminalizes a page-source failure that occurs before a render fence exists', () => {
        const session = createDocumentOpenSurfaceSession();
        const generation = beginSurface(session, 'oversized.pdf', 'native:1');
        session.metadataReady(431);
        session.commitGeometry(generation, {
            width: 612,
            height: 792,
            margin: 16,
        });
        const openingFence = createRenderFence(session, generation, 'native:1');
        commitReadySurface(session, openingFence);

        session.requestNavigation(5);
        expect(session.viewportSession.value.renderFence).toBeNull();
        expect(session.failPageTransition(5, 'Native preview failed')).toBe(true);
        expect(session.snapshot.value).toMatchObject({
            phase: 'failed',
            presentation: 'failed',
            failure: 'Native preview failed',
        });
        expect(session.viewportSession.value).toMatchObject({
            lifecycle: 'failed',
            requestedPage: 5,
            failure: 'Native preview failed',
            visual: {
                kind: 'page',
                pageNumber: 5,
                presentation: 'error',
                error: 'Native preview failed',
            },
        });
        expect(session.failPageTransition(4, 'stale')).toBe(false);
    });

    it('does not expose an empty-to-document page shell before frame and geometry commit', () => {
        const session = createDocumentOpenSurfaceSession();
        const generation = beginSurface(session, 'a.pdf', 'rev-a');

        expect(session.snapshot.value).toMatchObject({ presentation: 'idle' });
        expect(session.commitOpeningPageFrame(generation, openingFrame(generation))).toBe(true);
        expect(session.snapshot.value.presentation).toBe('idle');
        expect(
            session.commitOpeningPageGeometry(
                generation,
                openingGeometry('a.pdf', 431, {
                    pageNumber: 1,
                    width: 612,
                    height: 792,
                    rotation: 0,
                }),
            ),
        ).toBe(true);
        expect(session.snapshot.value.presentation).toBe('page-shell');
        expect(
            session.commitGeometry(generation, {
                width: 612,
                height: 792,
                margin: 20,
            }),
        ).toBe(true);
        expect(session.snapshot.value.presentation).toBe('page-shell');
    });

    it('prevents one owner from overwriting another owner frame', () => {
        const session = createDocumentOpenSurfaceSession();
        const generation = beginSurface(session, 'scan.djvu', 'open-intent:1');
        expect(
            session.commitOpeningPageFrame(
                generation,
                openingFrame(generation, {
                    ownerId: 'page-source:1',
                    pageNumber: 1,
                    intentKey: 'page-source:fit-width:1',
                    style: {
                        width: '612px',
                        height: '792px',
                    },
                }),
            ),
        ).toBe(true);
        expect(
            session.commitOpeningPageFrame(
                generation,
                openingFrame(generation, {
                    ownerId: 'pdf',
                    pageNumber: 1,
                    intentKey: 'fit-width:1',
                    style: {
                        width: '1px',
                        height: '1px',
                    },
                }),
            ),
        ).toBe(false);
        expect(session.snapshot.value.openingPageFrame?.ownerId).toBe('page-source:1');
    });

    it('atomically retires the opening frame when the committed surface becomes ready', () => {
        const session = createDocumentOpenSurfaceSession();
        const generation = beginSurface(session, 'scan.djvu', 'open-intent:ready');
        expect(
            session.commitOpeningPageFrame(generation, {
                generation,
                ownerId: 'page-source:1',
                pageNumber: 1,
                intentKey: 'page-source:fit-width:1',
                style: {
                    height: '792px',
                    width: '612px',
                },
            }),
        ).toBe(true);
        expect(
            session.commitGeometry(generation, {
                height: 792,
                margin: 16,
                width: 612,
            }),
        ).toBe(true);
        const fence = createRenderFence(session, generation, 'open-intent:ready');
        expect(session.commitCanvas(fence)).toBe(true);
        expect(session.commitViewport(createViewportCommit(fence))).toBe(true);

        expect(session.markReady(fence)).toBe(true);
        expect(session.snapshot.value).toMatchObject({
            openingPageFrame: null,
            phase: 'ready',
            presentation: 'committed',
        });
    });

    it('keeps the committed viewport and generation while swapping a ready surface revision', () => {
        const session = createDocumentOpenSurfaceSession();
        const generation = beginSurface(session, 'scan.pdf', 'revision-1');
        session.metadataReady(5);
        commitDefaultGeometry(session, generation);
        commitReadySurface(session, createRenderFence(session, generation, 'revision-1'));

        expect(
            session.prepareRevisionSwap(
                {
                    documentId: 'scan.pdf',
                    documentRevision: 'revision-2',
                },
                1,
                [1],
            ),
        ).toBe(true);
        expect(session.navigationTicket.value).toBeNull();
        expect(session.snapshot.value).toMatchObject({
            generation,
            identity: {
                documentId: 'scan.pdf',
                documentRevision: 'revision-2',
            },
            revisionSwapPending: true,
            phase: 'ready',
            presentation: 'committed',
            geometry: DEFAULT_LAYOUT_GEOMETRY,
            committedRender: {
                pageNumber: 1,
                documentRevision: 'revision-2',
            },
            committedViewport: {
                pageNumber: 1,
                documentRevision: 'revision-2',
            },
        });
        expect(session.viewportSession.value).toMatchObject({
            lifecycle: 'ready',
            requestedPage: 1,
            committedPage: 1,
            committedRenderFence: {
                revision: 'revision-2',
                pageNumber: 1,
            },
            committedViewportFence: {
                revision: 'revision-2',
                pageNumber: 1,
            },
        });
        expect(
            session.acquireSource(
                {
                    documentId: 'scan.pdf',
                    documentRevision: 'revision-2',
                },
                generation,
            ),
        ).toBe(generation);

        const replacementFence = createRenderFence(session, generation, 'revision-2', { pageNumber: 1 });
        expect(session.commitCanvas(replacementFence)).toBe(true);
        expect(session.commitViewport(createViewportCommit(replacementFence))).toBe(true);
        expect(session.markReady(replacementFence)).toBe(true);
        expect(session.completeRevisionSwap(generation, 'revision-2')).toBe(true);
        expect(session.snapshot.value).toMatchObject({
            generation,
            identity: { documentRevision: 'revision-2' },
            revisionSwapPending: false,
            phase: 'ready',
        });
    });

    it('keeps a ready surface committed for an unchanged-geometry preserved revision swap without selective invalidation pages', () => {
        const session = createDocumentOpenSurfaceSession();
        const generation = beginSurface(session, 'scan.pdf', 'revision-1');
        session.metadataReady(5);
        commitDefaultGeometry(session, generation);
        commitReadySurface(session, createRenderFence(session, generation, 'revision-1'));

        expect(
            session.prepareRevisionSwap(
                {
                    documentId: 'scan.pdf',
                    documentRevision: 'revision-2',
                },
                1,
                [],
            ),
        ).toBe(true);
        expect(session.snapshot.value).toMatchObject({
            generation,
            identity: {
                documentId: 'scan.pdf',
                documentRevision: 'revision-2',
            },
            revisionSwapPending: true,
            phase: 'ready',
            presentation: 'committed',
            geometry: DEFAULT_LAYOUT_GEOMETRY,
        });
        expect(
            session.acquireSource(
                {
                    documentId: 'scan.pdf',
                    documentRevision: 'revision-2',
                },
                generation,
            ),
        ).toBe(generation);
        expect(session.completeRevisionSwap(generation, 'revision-2')).toBe(true);
        expect(session.snapshot.value).toMatchObject({
            generation,
            identity: { documentRevision: 'revision-2' },
            revisionSwapPending: false,
            phase: 'ready',
        });

        // A pending (non-ready) surface still rejects revision swaps.
        const pendingSession = createDocumentOpenSurfaceSession();
        beginSurface(pendingSession, 'scan.pdf', 'revision-1');
        expect(
            pendingSession.prepareRevisionSwap(
                {
                    documentId: 'scan.pdf',
                    documentRevision: 'revision-2',
                },
                1,
                [],
            ),
        ).toBe(false);
    });

    it('restarts a failed replacement through the empty page-shell surface', () => {
        const session = createDocumentOpenSurfaceSession();
        const initialGeneration = session.begin({
            documentId: 'a.pdf',
            documentRevision: 'rev-a',
        });
        commitDefaultGeometry(session, initialGeneration);
        const initialFence = createRenderFence(session, initialGeneration, 'rev-a');
        commitReadySurface(session, initialFence);

        const failedGeneration = session.begin({
            documentId: 'b.pdf',
            documentRevision: 'rev-b',
        });
        expect(session.fail(failedGeneration, 'load failed')).toBe(true);
        const retryGeneration = session.begin({
            documentId: 'b.pdf',
            documentRevision: 'rev-b:retry',
        });

        expect(session.snapshot.value).toMatchObject({
            generation: retryGeneration,
            phase: 'pending',
            presentation: 'idle',
        });
    });

    it('rejects older requests after a newer canvas has committed', () => {
        const session = createDocumentOpenSurfaceSession();
        session.begin({
            documentId: 'a.pdf',
            documentRevision: 'rev-a',
        });
        const generation = session.snapshot.value.generation;
        commitDefaultGeometry(session, generation);
        const newer = createRenderFence(session, generation, 'rev-a', {
            renderVersion: 4,
            requestId: 10,
            pageNumber: 1,
        });
        const older = {
            ...newer,
            requestId: 9,
        };

        expect(session.commitCanvas(newer)).toBe(true);
        expect(session.commitCanvas(older)).toBe(false);
        expect(session.snapshot.value.committedRender).toEqual(newer);
    });

    it('keeps render ordering monotonic when the renderer feature hot-swaps', () => {
        const session = createDocumentOpenSurfaceSession();
        const generation = beginSurface(session, 'a.pdf', 'rev-a');
        commitDefaultGeometry(session, generation);
        const firstRenderer = session.claimRenderOwner();
        for (let requestId = 1; requestId <= 3; requestId += 1) {
            const fence = session.createOwnedRenderFence(firstRenderer, {
                generation,
                documentRevision: 'rev-a',
                requestId,
                pageNumber: 1,
            });
            expect(fence).not.toBeNull();
            expect(session.commitCanvas(fence!)).toBe(true);
        }

        const preHandoffFence = session.createOwnedRenderFence(firstRenderer, {
            generation,
            documentRevision: 'rev-a',
            requestId: 4,
            pageNumber: 1,
        })!;
        const replacementRenderer = session.claimRenderOwner();
        const replacementFence = session.createOwnedRenderFence(replacementRenderer, {
            generation,
            documentRevision: 'rev-a',
            requestId: 1,
            pageNumber: 1,
        });
        expect(replacementFence).not.toBeNull();
        expect(session.commitCanvas(preHandoffFence)).toBe(false);
        expect(
            session.createOwnedRenderFence(firstRenderer, {
                generation,
                documentRevision: 'rev-a',
                requestId: 5,
                pageNumber: 1,
            }),
        ).toBeNull();
        expect(session.commitCanvas(replacementFence!)).toBe(true);
        expect(session.snapshot.value.committedRender).toEqual(replacementFence);

        const latePreviousRendererFence = session.createOwnedRenderFence(firstRenderer, {
            generation,
            documentRevision: 'rev-a',
            requestId: 4,
            pageNumber: 1,
        });
        expect(latePreviousRendererFence).toBeNull();
        expect(session.snapshot.value.committedRender).toEqual(replacementFence);
    });

    it('commits an older attempt of another page, the resident canvas a navigation returns to', () => {
        const session = createDocumentOpenSurfaceSession();
        const generation = beginSurface(session, 'a.pdf', 'rev-a');
        commitDefaultGeometry(session, generation);
        const owner = session.claimRenderOwner();
        const newerRender = session.createOwnedRenderFence(owner, {
            generation,
            documentRevision: 'rev-a',
            requestId: 20,
            pageNumber: 1,
        })!;
        expect(session.commitCanvas(newerRender)).toBe(true);

        session.requestNavigation(2);
        const residentCanvas = session.createOwnedRenderFence(owner, {
            generation,
            documentRevision: 'rev-a',
            requestId: 5,
            pageNumber: 2,
        });
        expect(residentCanvas).not.toBeNull();
        expect(session.commitCanvas(residentCanvas!)).toBe(true);
        expect(session.snapshot.value.committedRender).toEqual(residentCanvas);

        // On its own page, an attempt older than the resident one stays out.
        expect(
            session.createOwnedRenderFence(owner, {
                generation,
                documentRevision: 'rev-a',
                requestId: 4,
                pageNumber: 2,
            }),
        ).toBeNull();
        expect(session.snapshot.value.committedRender).toEqual(residentCanvas);
    });

    it('does not replace a current-generation canvas commit with a late failure', () => {
        const session = createDocumentOpenSurfaceSession();
        const generation = beginSurface(session, 'a.pdf', 'rev-a');
        commitDefaultGeometry(session, generation);
        const fence = createRenderFence(session, generation, 'rev-a');
        expect(session.commitCanvas(fence)).toBe(true);

        expect(session.fail(generation, 'late recovery failure')).toBe(false);
        expect(session.snapshot.value.phase).toBe('canvas-committed');
        expect(session.snapshot.value.failure).toBeNull();
    });

    it('projects scroll position only from a fully committed viewport session', () => {
        const session = createDocumentOpenSurfaceSession();
        const generation = beginSurface(session, 'scan.djvu', 'revision-1');
        expect(shouldProjectDocumentViewportScroll(session.snapshot.value, session.viewportSession.value)).toBe(false);

        session.commitOpeningPageGeometry(
            generation,
            openingGeometry('scan.djvu', 20, {
                pageNumber: 1,
                width: 612,
                height: 792,
                rotation: 0,
            }),
        );
        session.commitGeometry(generation, {
            width: 612,
            height: 792,
            margin: 16,
        });
        const fence = createRenderFence(session, generation, 'revision-1');
        commitReadySurface(session, fence);

        expect(shouldProjectDocumentViewportScroll(session.snapshot.value, session.viewportSession.value)).toBe(true);

        session.requestNavigation(2);
        expect(shouldProjectDocumentViewportScroll(session.snapshot.value, session.viewportSession.value)).toBe(false);
    });

    it('accepts a late valid canvas from the failed generation and clears its failure', () => {
        const session = createDocumentOpenSurfaceSession();
        const generation = beginSurface(session, 'slow-scan.pdf', 'rev-1');
        commitDefaultGeometry(session, generation);
        session.fail(generation, 'initial render recovery exhausted');

        const fence = session.createRenderFence({
            generation,
            documentRevision: 'rev-1',
            renderVersion: 1,
            requestId: 9,
            pageNumber: 1,
        });

        expect(fence).not.toBeNull();
        expect(session.commitCanvas(fence!)).toBe(true);
        expect(session.commitViewport(createViewportCommit(fence!))).toBe(true);
        expect(session.markReady(fence!)).toBe(true);
        expect(session.snapshot.value).toMatchObject({
            generation,
            phase: 'ready',
            failure: null,
        });
    });

    it('settles an opening view on its first placement, before its raster', async () => {
        const session = createDocumentOpenSurfaceSession();
        let settled = false;
        // A surface with nothing opening has nothing to wait for.
        await whenDocumentOpeningPlaced(session);
        beginSurface(session);

        const ticket = session.navigate(createPageNavigationRequest(3, 'restore'))!;
        expect(session.viewportSession.value.lifecycle).toBe('opening');
        const placed = whenDocumentOpeningPlaced(session).then(() => {
            settled = true;
        });
        await Promise.resolve();
        expect(settled).toBe(false);
        expect(
            session.reportNavigation(ticket, {
                kind: 'placed',
                page: 3,
                left: 0,
                top: 1_600,
                geometryRevision: 1,
                interactionEpoch: 0,
            }),
        ).toBe(true);
        await placed;
        expect(settled).toBe(true);
        expect(ticket.signal.aborted).toBe(false);
    });
});
