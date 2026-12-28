import { createViewportAuthority } from '@app/modules/pdf-viewer/runtime/viewport/createViewportAuthority';
import { createPageNavigationRequest } from '@app/modules/document-viewer/public/navigation';
import type { IPdfViewportIntent } from '@app/modules/pdf-viewer/runtime/viewport/createViewportAuthority';
import { describe, expect, it, vi } from 'vitest';

const anchor = {
    page: 1,
    pageXFraction: 0.5,
    pageYFraction: 0,
    viewportXFraction: 0.5,
    viewportYFraction: 0,
    affinity: 'start' as const,
};

function intent(id: string, page: number): Omit<IPdfViewportIntent, 'interactionEpoch'> {
    return {
        id,
        kind: 'navigate',
        documentRevision: 1,
        navigation: createPageNavigationRequest(page, 'toolbar'),
    };
}

/** A navigation with a surface ticket places before its raster is ready. */
function ticketedIntent(id: string, page: number): Omit<IPdfViewportIntent, 'interactionEpoch'> {
    const request = createPageNavigationRequest(page, 'toolbar');
    return {
        ...intent(id, page),
        navigation: request,
        navigationTicket: {
            generation: 1,
            documentRevision: 'revision-1',
            id,
            request,
            signal: new AbortController().signal,
            finished: Promise.resolve({
                kind: 'arrived',
                page,
            }),
        },
    };
}

describe('ViewportAuthority', () => {
    it('keeps a last-page jump over the settled centre until the reader scrolls', async () => {
        const authority = createViewportAuthority({
            getDocumentRevision: () => 1,
            getInteractionEpoch: () => 0,
            getGeometryRevision: () => 1,
            resolveIndicatorPage: () => 8,
            resolve: async () => ({ anchor: { ...anchor, page: 10 }, left: 0, top: 900 }),
            awaitMetrics: async () => undefined,
            awaitVisual: async () => undefined,
            apply: () => ({ left: 0, top: 900 }),
        });
        await authority.submit(intent('end', 10));
        const centre = { ...anchor, page: 9, affinity: 'center' as const };
        authority.observeSettledAnchor(centre);
        expect(authority.currentPage.value).toBe(10);
        authority.observeUserScroll(centre);
        expect(authority.currentPage.value).toBe(8);
    });

    it('keeps the committed destination until a navigation target is visually ready', async () => {
        let releaseVisual!: () => void;
        const events: string[] = [];
        const authority = createViewportAuthority({
            getDocumentRevision: () => 1,
            getInteractionEpoch: () => 0,
            getGeometryRevision: () => 1,
            resolve: async (request) => ({
                anchor: {
                    ...anchor,
                    page: request.navigation!.target.kind === 'page' ? request.navigation!.target.page : 1,
                },
                left: 0,
                top: 900,
            }),
            awaitMetrics: async () => {
                events.push('metrics');
            },
            awaitVisual: () =>
                new Promise<void>((resolve) => {
                    events.push('visual-requested');
                    releaseVisual = resolve;
                }),
            beforeApply: async () => {
                events.push('before-apply');
            },
            apply: () => {
                events.push('applied');
            },
        });

        const pending = authority.submit(intent('visual', 2));
        await vi.waitFor(() => expect(events).toContain('visual-requested'));
        expect(events).not.toContain('applied');
        expect(authority.currentPage.value).toBe(1);
        releaseVisual();
        await expect(pending).resolves.toMatchObject({ outcome: 'settled' });
        expect(events).toEqual(['metrics', 'visual-requested', 'before-apply', 'applied']);
        expect(authority.currentPage.value).toBe(2);
        expect(authority.pendingTargetPage.value).toBeNull();
    });

    it('applies a current navigation target when staged raster readiness fails', async () => {
        const writes: string[] = [];
        const authority = createViewportAuthority({
            getDocumentRevision: () => 1,
            getInteractionEpoch: () => 0,
            getGeometryRevision: () => 1,
            resolve: async (request) => ({
                anchor: {
                    ...anchor,
                    page: request.navigation!.target.kind === 'page' ? request.navigation!.target.page : 1,
                },
                left: 0,
                top: 900,
            }),
            awaitMetrics: async () => {},
            awaitVisual: async () => {
                throw new DOMException('PDF navigation readiness not reached', 'AbortError');
            },
            apply: (request) => {
                writes.push(request.id);
            },
        });

        await expect(authority.submit(intent('readiness-fallback', 2))).resolves.toMatchObject({ outcome: 'settled' });
        expect(writes).toEqual(['readiness-fallback']);
        expect(authority.currentPage.value).toBe(2);
    });

    it('commits nothing the view refused to write', async () => {
        let refuse = false;
        let releaseVisual!: () => void;
        const committed: number[] = [];
        const authority = createViewportAuthority({
            getDocumentRevision: () => 1,
            getInteractionEpoch: () => 0,
            getGeometryRevision: () => 1,
            resolve: async () => ({
                anchor: {
                    ...anchor,
                    page: 2,
                },
                left: 0,
                top: 900,
            }),
            awaitMetrics: async () => {},
            awaitVisual: () =>
                new Promise<void>((resolve) => {
                    releaseVisual = resolve;
                }),
            apply: (_request, commit) =>
                refuse
                    ? null
                    : {
                          left: commit.left,
                          top: commit.top,
                      },
            onPositionCommitted: (commit) => committed.push(commit.top),
        });

        const pending = authority.submit(ticketedIntent('refused-refine', 2));
        await vi.waitFor(() => expect(committed).toEqual([900]));
        refuse = true;
        expect(
            authority.refineLayout((placed) => ({
                anchor: placed,
                left: 0,
                top: 700,
            })),
        ).toEqual({ outcome: 'cancelled' });
        expect(committed).toEqual([900]);
        releaseVisual();
        await expect(pending).resolves.toMatchObject({ outcome: 'settled' });

        await expect(authority.submit(ticketedIntent('refused-placement', 4))).resolves.toMatchObject({
            outcome: 'cancelled',
            positionCommit: null,
        });
        expect(committed).toEqual([900]);
        expect(authority.currentPage.value).toBe(2);
    });

    it('serializes intents, executes aborts, and permits only latest commit', async () => {
        const writes: string[] = [];
        const authority = createViewportAuthority({
            getDocumentRevision: () => 1,
            getInteractionEpoch: () => 0,
            getGeometryRevision: () => 1,
            resolve: async (request) => ({
                anchor: {
                    ...anchor,
                    page: request.navigation!.target.kind === 'page' ? request.navigation!.target.page : 1,
                },
                left: 0,
                top: 10,
            }),
            awaitMetrics: (request, signal) =>
                request.id === 'A'
                    ? new Promise<void>((_resolve, reject) =>
                          signal.addEventListener('abort', () => reject(new DOMException('aborted', 'AbortError')), { once: true }),
                      )
                    : Promise.resolve(),
            apply: (request) => {
                writes.push(request.id);
            },
            awaitVisual: async () => {},
        });

        const stale = authority.submit(intent('A', 30));
        await Promise.resolve();
        const latest = authority.submit(intent('B', 928));
        await expect(stale).resolves.toMatchObject({ outcome: 'cancelled' });
        await expect(latest).resolves.toMatchObject({ outcome: 'settled' });
        expect(writes).toEqual(['B']);
        expect(authority.currentPage.value).toBe(928);
        expect(authority.getTerminalOutcome('A')).toBe('cancelled');
    });

    it('lets user scroll dominate delayed async work', async () => {
        let release!: () => void;
        const writes: string[] = [];
        const authority = createViewportAuthority({
            getDocumentRevision: () => 1,
            getInteractionEpoch: () => 0,
            getGeometryRevision: () => 1,
            resolveIndicatorPage: (_anchor, previousPage) => previousPage,
            resolve: async () => ({
                anchor,
                left: 0,
                top: 10,
            }),
            awaitMetrics: () =>
                new Promise<void>((resolve) => {
                    release = resolve;
                }),
            apply: (request) => {
                writes.push(request.id);
            },
            awaitVisual: async () => {},
        });
        const pending = authority.submit(intent('restore', 8));
        await Promise.resolve();
        authority.observeUserScroll({
            ...anchor,
            page: 3,
        });
        release();
        await expect(pending).resolves.toMatchObject({ outcome: 'cancelled' });
        expect(writes).toEqual([]);
        expect(authority.currentPage.value).toBe(1);
        expect(authority.committedAnchor.value?.page).toBe(3);
    });
});
