import { beforeEach, describe, expect, it, vi } from 'vitest';
import { computed, nextTick, ref, shallowRef } from 'vue';
import { requireDocumentRef } from '@contracts/documentRef';
import { requireDocumentRevisionToken, type TDocumentRevisionToken } from '@contracts/documentRevision';
import { createPlatformApiFixture } from '@tests/helpers/createPlatformApiFixture';
import type { IPdfDocumentTransition, TPdfDocumentSession } from '@app/modules/pdf-viewer/runtime/sessions/pdfDocumentSession';
import { createDocumentOpenSurfaceSession, type IDocumentOpenSurfaceSession } from '@app/modules/document-viewer/public/openSurface';
import { createDocumentViewerRuntime } from '@app/modules/document-viewer/public/viewerRuntime';
import {
    createPdfSourceJob,
    settlePdfSourceJob,
    type TPdfSourceJobIntent,
} from '@app/modules/pdf-viewer/runtime/sessions/pdfDocumentSessionSlot';
import { createMockBrowserPdfLoader, createMockRustPdfDocuments } from './pdfDocumentSessionTestHarness';

/** Publishes a source to the session as the document does: the returned outcome is its job's. */
function admitSource(session: TPdfDocumentSession, intent: TPdfSourceJobIntent, source: unknown = session.currentJob?.source ?? null) {
    return session.admit(createPdfSourceJob(intent, { src: shallowRef(source as never) })).finished;
}

vi.mock('@app/utils/browserLogger', () => ({
    BrowserLogger: {
        diagnostic: vi.fn(),
        diagnosticThrottled: vi.fn(),
        error: vi.fn(),
        warn: vi.fn(),
        warnThrottled: vi.fn(),
        debug: vi.fn(),
    },
}));

const rustDocuments = createMockRustPdfDocuments();
const browserPdfLoader = createMockBrowserPdfLoader();

vi.mock('@app/platform/browser-api/public', () => ({
    loadBrowserPdfDocument: browserPdfLoader.loadBrowserPdfDocument,
}));

const electronApi = createPlatformApiFixture({
    overrides: {
        documentFiles: {
            getDocumentRevision: rustDocuments.getDocumentRevision,
            getPdfViewerData: rustDocuments.getPdfViewerData,
            getPdfPageImage: rustDocuments.getPdfPageImage,
        },
    },
});
vi.mock('@app/utils/platform', () => ({ getPlatformAPI: () => electronApi }));

const { createPdfDocumentSession } = await import('@app/modules/pdf-viewer/runtime/sessions/pdfDocumentSession');
const { usePdfViewerSaveTransaction } = await import('@app/modules/pdf-viewer/runtime/save/usePdfViewerSaveTransaction');

/** A committed open surface that accepts a staged page-mutation revision swap. */
function createRevisionSwapAuthority(revision: TDocumentRevisionToken) {
    const surfaceSnapshot = ref({
        generation: 7,
        phase: 'ready',
        identity: {
            documentId: 'scan.pdf',
            documentRevision: revision,
        },
    });
    const surface = {
        snapshot: surfaceSnapshot,
        prepareRevisionSwap: vi.fn((identity: { documentId: string; documentRevision: TDocumentRevisionToken }) => {
            surfaceSnapshot.value = {
                ...surfaceSnapshot.value,
                identity,
            };
            return true;
        }),
        completeRevisionSwap: vi.fn(() => true),
        cancelRevisionSwap: vi.fn(() => true),
        acquireSource: vi.fn(() => 7),
    };
    const source = ref<unknown>(null);
    const chassisAuthority = {
        openSurface: surface,
        source,
        bindSource: vi.fn((pageSource: unknown) => {
            source.value = pageSource;
        }),
        surfaceBudget: undefined,
    };
    return {
        surface,
        chassisAuthority: chassisAuthority as never,
    };
}

describe('PdfDocumentSession transitions', () => {
    beforeEach(() => {
        vi.clearAllMocks();
        rustDocuments.reset();
        browserPdfLoader.reset();
    });

    it('opens a remounted rendering subscriber after its predecessor wedged mid-open', async () => {
        const wedged = browserPdfLoader.enqueueDeferredOpen({ ignoreAbort: true });
        const recovered = browserPdfLoader.enqueueOpen();

        const source = computed(() => new Blob(['pdf'], { type: 'application/pdf' }) as never);
        const predecessor = createPdfDocumentSession({ src: source });
        const predecessorView = predecessor.attachView();
        const predecessorPhases: IPdfDocumentTransition[] = [];
        predecessorView.subscribe((transition) => {
            predecessorPhases.push(transition);
        });

        // The predecessor open never resolves: it parks in `loading`.
        const wedgedLoad = predecessor.loadPublishedSource()?.finished;
        await vi.waitFor(() => {
            expect(browserPdfLoader.loadBrowserPdfDocument).toHaveBeenCalledTimes(1);
        });
        expect(predecessorPhases.map((phase) => phase.phase)).toEqual(['loading']);
        const wedgedFence = predecessorPhases[0]!.fence;
        await predecessor.dispose();

        const successor = createPdfDocumentSession({ src: source });
        const successorView = successor.attachView();
        const viewportPhases: string[] = [];
        const renderingPhases: string[] = [];
        let renderingFence: IPdfDocumentTransition['fence'] | null = null;
        successorView.subscribe((transition) => {
            viewportPhases.push(transition.phase);
        });
        successorView.subscribe((transition) => {
            renderingPhases.push(transition.phase);
            if (transition.phase === 'ready') {
                renderingFence = transition.fence;
            }
        });

        await successor.loadPublishedSource()?.finished;

        expect(viewportPhases).toEqual(renderingPhases);
        expect(successor.document.value).toBe(recovered.document);
        expect(renderingFence).not.toBeNull();
        expect(successorView.isCurrent(renderingFence!)).toBe(true);

        // A disposed predecessor resolving afterwards cannot invalidate or
        // tear down the remounted rendering session.
        wedged.settle();
        await wedgedLoad;
        await vi.waitFor(() => expect(wedged.destroySpy).toHaveBeenCalledOnce());
        expect(predecessorPhases).toHaveLength(1);
        expect(predecessorView.isCurrent(wedgedFence)).toBe(false);
        expect(successor.document.value).toBe(recovered.document);
        expect(renderingPhases.at(-1)).toBe('settled');
        await successor.dispose();
    });

    it('fences a stale ready transition before a later rendering subscriber can tear down', async () => {
        browserPdfLoader.enqueueOpen();
        const source = computed(() => new Blob(['pdf'], { type: 'application/pdf' }) as never);
        const session = createPdfDocumentSession({ src: source });
        const view = session.attachView();
        const renderingPhases: string[] = [];

        view.subscribe(async (transition) => {
            if (transition.phase === 'ready') {
                await session.invalidate('superseded-during-viewport-placement');
            }
        });
        view.subscribe((transition) => {
            renderingPhases.push(transition.phase);
        });

        await session.loadPublishedSource()?.finished;

        expect(renderingPhases).toEqual(['loading', 'invalidated']);
        expect(renderingPhases).not.toContain('ready');
        await session.dispose();
    });

    it('moves the reading page of a linked view that could not stage the page mutation', async () => {
        const previousRevision = requireDocumentRevisionToken('drt1:before-delete');
        const nextRevision = requireDocumentRevisionToken('drt1:after-delete');
        const { chassisAuthority } = createRevisionSwapAuthority(previousRevision);
        const session = createPdfDocumentSession({
            src: computed(() => new Blob(['pdf'], { type: 'application/pdf' }) as never),
            documentRevisionToken: computed(() => previousRevision),
        });
        const staged = session.attachView({ chassisAuthority });
        const unstaged = session.attachView();
        browserPdfLoader.setDefaultOpen({ pageCount: 200 });
        await session.loadPublishedSource()?.finished;
        // Page 1 is deleted; the staging view reads page 9, the other page 5.
        const pageIdentityDelta = {
            previousPageCount: 200,
            pages: Array.from({ length: 199 }, (_, index) => ({ fromPageNumber: index + 2 })),
        };
        expect(staged.preparePageMutationRevisionSwap(String(nextRevision), [1], 8, undefined, pageIdentityDelta)).toBe(true);
        expect(unstaged.preparePageMutationRevisionSwap(String(nextRevision), [1], 4, undefined, pageIdentityDelta)).toBe(false);

        expect(staged.carryAnchorThroughPageMutation({ page: 9 })).toEqual({ page: 8 });
        expect(unstaged.carryAnchorThroughPageMutation({ page: 5 })).toEqual({ page: 4 });
        // The deleted page itself reads the nearest page that remains.
        expect(unstaged.carryAnchorThroughPageMutation({ page: 1 })).toEqual({ page: 1 });
        await session.dispose();
    });

    it('seeds the opening geometry when an open begins and keeps measured geometry through a rewrite', async () => {
        const revision = requireDocumentRevisionToken('drt1:opening-seed');
        const { surface, chassisAuthority } = createRevisionSwapAuthority(revision);
        (surface.snapshot.value as Record<string, unknown>).openingPageGeometry = {
            documentId: 'scan.pdf',
            pageNumber: 1,
            pageCount: 1,
            width: 300,
            height: 400,
            rotation: 0,
            pages: [{ widthPoints: 300, heightPoints: 400, rotation: 0, userUnit: 1 }],
        };
        Object.assign(surface, { viewportSession: ref({ requestedPage: 1 }) });
        const opening = browserPdfLoader.enqueueDeferredOpen();
        const rewrite = browserPdfLoader.enqueueDeferredOpen();
        const session = createPdfDocumentSession({
            src: computed(() => new Blob(['pdf'], { type: 'application/pdf' }) as never),
            documentRevisionToken: computed(() => revision),
        });
        session.attachView({
            chassisAuthority,
            originalDocumentId: computed(() => 'scan.pdf'),
            currentPage: computed(() => 1),
        });

        // While the engine reads, the page has the opening shape.
        const opened = admitSource(session, 'open', new Blob(['pdf'], { type: 'application/pdf' }));
        await vi.waitFor(() => expect(browserPdfLoader.loadBrowserPdfDocument).toHaveBeenCalledTimes(1));
        expect(session.pageMetrics.value[0]?.width).toBe(300);
        opening.settle();
        await expect(opened).resolves.toEqual({ status: 'presented' });
        // The engine measured the page at 100 points; the rewrite keeps that, not the opening shape.
        expect(session.pageMetrics.value[0]?.width).toBe(100);
        const rewritten = admitSource(session, 'reload');
        await vi.waitFor(() => expect(browserPdfLoader.loadBrowserPdfDocument).toHaveBeenCalledTimes(2));
        expect(session.pageMetrics.value[0]?.width).not.toBe(300);
        rewrite.settle();
        await expect(rewritten).resolves.toEqual({ status: 'presented' });
        expect(session.pageMetrics.value[0]?.width).toBe(100);
        await session.dispose();
    });

    it('starts a replacement from the source watcher while the previous load is unresolved', async () => {
        const sourceA = new Blob(['a'], { type: 'application/pdf' });
        const sourceB = new Blob(['b'], { type: 'application/pdf' });
        const pendingA = browserPdfLoader.enqueueDeferredOpen();
        const documentB = browserPdfLoader.enqueueOpen();
        const source = ref<Blob | null>(sourceA);
        const session = createPdfDocumentSession({ src: computed(() => source.value as never) });
        session.attachView();

        session.loadPublishedSource();
        await vi.waitFor(() => {
            expect(browserPdfLoader.loadBrowserPdfDocument).toHaveBeenCalledTimes(1);
        });

        source.value = sourceB;
        void admitSource(session, 'reload', sourceB);

        await vi.waitFor(() => {
            expect(browserPdfLoader.loadBrowserPdfDocument).toHaveBeenCalledTimes(2);
            expect(session.document.value).toBe(documentB.document);
        });

        expect(pendingA.signal?.aborted).toBe(true);
        pendingA.settle();
        expect(session.document.value).toBe(documentB.document);
        await session.dispose();
    });

    it('treats a changed path revision as a new document load', async () => {
        const path = requireDocumentRef('/tmp/revisioned.pdf');
        const revisionA = requireDocumentRevisionToken('revision-a');
        const revisionB = requireDocumentRevisionToken('revision-b');
        rustDocuments.setDocument(path, {
            revision: revisionA,
            pageCount: 1,
            page: () => ({ width: 100, height: 200 }),
        });
        const source = ref({
            kind: 'path' as const,
            path,
            size: 2048,
            revision: revisionA,
        });
        const loadingTransitions: IPdfDocumentTransition[] = [];
        const session = createPdfDocumentSession({ src: computed(() => source.value as never) });
        session.attachView().subscribe((transition) => {
            if (transition.phase === 'loading') {
                loadingTransitions.push(transition);
            }
        });

        await session.loadPublishedSource()?.finished;
        const firstDocument = session.document.value;
        expect(firstDocument).not.toBeNull();
        expect(firstDocument?.numPages).toBe(1);

        rustDocuments.advanceRevision(path, revisionB, {
            pageCount: 2,
            page: () => ({ width: 150, height: 250 }),
        });
        source.value = {
            ...source.value,
            revision: revisionB,
        };
        const reloaded = admitSource(session, 'reload', source.value as never);

        await expect(reloaded).resolves.toEqual({ status: 'presented' });
        expect(rustDocuments.countQueries('document')).toBe(2);
        expect(rustDocuments.getPdfViewerData).toHaveBeenCalledWith(
            path,
            expect.objectContaining({
                query: { kind: 'document' },
                expectedDocumentRevisionToken: revisionA,
            }),
        );
        expect(rustDocuments.getPdfViewerData).toHaveBeenCalledWith(
            path,
            expect.objectContaining({
                query: { kind: 'document' },
                expectedDocumentRevisionToken: revisionB,
            }),
        );
        expect(loadingTransitions.at(-1)?.isSameDocumentRewrite).toBe(false);
        expect(session.document.value).not.toBe(firstDocument);
        expect(session.document.value?.numPages).toBe(2);
        expect(firstDocument?.destroyed).toBe(true);
        await session.dispose();
    });

    it('preserves ready surfaces and geometry through same-path preserved adoption while downgrading non-ready views', async () => {
        const path = requireDocumentRef('/tmp/preserved-save.pdf');
        const revisionA = requireDocumentRevisionToken('revision-a');
        const revisionB = requireDocumentRevisionToken('revision-b');
        rustDocuments.setDocument(path, {
            revision: revisionA,
            pageCount: 2,
            page: (pageNumber) => ({ width: 100 + pageNumber * 10, height: 200 }),
        });
        const documentRevisionToken = ref<TDocumentRevisionToken | null>(revisionA);
        const source = shallowRef({
            kind: 'path' as const,
            path,
            size: 2048,
            revision: revisionA,
        });
        const readySurface = createDocumentOpenSurfaceSession();
        const pendingSurface = createDocumentOpenSurfaceSession();
        const readyRuntime = createDocumentViewerRuntime(ref('pdf'), readySurface);
        const pendingRuntime = createDocumentViewerRuntime(ref('pdf'), pendingSurface);

        const markSurfaceReady = (surface: IDocumentOpenSurfaceSession, rev: string, pageNumber: number) => {
            const gen = surface.snapshot.value.generation;
            surface.metadataReady(2);
            surface.commitGeometry(gen, { width: 120, height: 200, margin: 16 });
            const fence = surface.createRenderFence({
                generation: gen,
                documentRevision: rev,
                renderVersion: gen,
                requestId: gen,
                pageNumber,
            })!;
            surface.commitCanvas(fence);
            surface.commitViewport({
                generation: gen,
                documentRevision: rev,
                viewportIntentId: fence.viewportIntentId,
                documentGeometryRevision: 1,
                interactionEpoch: 0,
                pageNumber,
                left: 0,
                top: 280,
            });
            expect(surface.markReady(fence)).toBe(true);
            return gen;
        };
        readySurface.begin({ documentId: path, documentRevision: revisionA }, null, 2);
        pendingSurface.begin({ documentId: path, documentRevision: revisionA }, null, 1);

        const readyTransitions: IPdfDocumentTransition[] = [];
        const pendingTransitions: IPdfDocumentTransition[] = [];
        const emittedReadyDocuments: unknown[] = [];
        const observedNumPagesDuringReadyLoad: number[] = [];
        const observedReadySurfaceMidLoad: Array<{
            phase: string;
            generation: number;
            revisionSwapPending: boolean | undefined;
            paintMode: string;
        }> = [];

        const session = createPdfDocumentSession({
            src: computed(() => source.value as never),
            documentRevisionToken: computed(() => documentRevisionToken.value),
        });
        const readyView = session.attachView({
            chassisAuthority: readyRuntime,
            openSurfaceDocumentId: () => path,
            currentPage: computed(() => 2),
            emitDocument: (doc) => emittedReadyDocuments.push(doc),
        });
        const pendingView = session.attachView({
            chassisAuthority: pendingRuntime,
            openSurfaceDocumentId: () => path,
            currentPage: computed(() => 1),
        });

        await expect(admitSource(session, 'open', source.value)).resolves.toEqual({ status: 'presented' });
        const firstDocument = session.document.value;
        expect(firstDocument).not.toBeNull();
        // View 1 settles into ready on the open generation; View 2 remains pending.
        const readyGenBeforeSave = markSurfaceReady(readySurface, revisionA, 2);
        expect(pendingSurface.snapshot.value.phase).toBe('pending');
        emittedReadyDocuments.length = 0;

        // A freshly remounted view whose shared openSurface is still marked ready from a prior
        // mount has never presented a document itself and must not reuse that ready surface.
        const remountedSurface = createDocumentOpenSurfaceSession();
        const remountedRuntime = createDocumentViewerRuntime(ref('pdf'), remountedSurface);
        remountedSurface.begin({ documentId: path, documentRevision: revisionA }, null, 1);
        const remountedPriorGen = markSurfaceReady(remountedSurface, revisionA, 1);
        const remountedTransitions: IPdfDocumentTransition[] = [];
        const remountedView = session.attachView({
            chassisAuthority: remountedRuntime,
            openSurfaceDocumentId: () => path,
            currentPage: computed(() => 1),
        });
        remountedView.subscribe((transition) => {
            remountedTransitions.push(transition);
        });

        readyView.subscribe((transition) => {
            readyTransitions.push(transition);
            if (transition.phase === 'loading') {
                observedNumPagesDuringReadyLoad.push(session.numPages.value);
                observedReadySurfaceMidLoad.push({
                    phase: readySurface.snapshot.value.phase,
                    generation: readySurface.snapshot.value.generation,
                    revisionSwapPending: readySurface.snapshot.value.revisionSwapPending,
                    paintMode: readyRuntime.livePagePaintMode.value,
                });
            }
        });
        pendingView.subscribe((transition) => {
            pendingTransitions.push(transition);
        });

        const holdSecondDoc = Promise.withResolvers<void>();
        rustDocuments.advanceRevision(path, revisionB, {
            pageCount: 2,
            page: (pageNumber) => ({ width: 100 + pageNumber * 10, height: 200 }),
            onQuery: async (query, { defaultResolve }) => {
                if (query.kind === 'document') {
                    await holdSecondDoc.promise;
                }
                return defaultResolve();
            },
        });
        documentRevisionToken.value = revisionB;
        source.value = {
            ...source.value,
            size: 2096,
            revision: revisionB,
        };
        const adopted = admitSource(session, 'adopt-preserved', source.value);

        await vi.waitFor(() => {
            expect(readyTransitions.some((entry) => entry.phase === 'loading')).toBe(true);
        });
        // While the replacement reader opens, the ready view keeps its generation, ready phase,
        // visible paint mode, page count, and presented document.
        expect(observedReadySurfaceMidLoad).toEqual([
            {
                phase: 'ready',
                generation: readyGenBeforeSave,
                revisionSwapPending: true,
                paintMode: 'visible',
            },
        ]);
        expect(observedNumPagesDuringReadyLoad).toEqual([2]);
        expect(session.numPages.value).toBe(2);
        expect(emittedReadyDocuments).not.toContain(null);
        expect(readyTransitions.find((entry) => entry.phase === 'invalidated')?.isSameDocumentRewrite).toBe(true);
        expect(readyTransitions.find((entry) => entry.phase === 'loading')?.plan).toMatchObject({
            isReload: true,
            isSelectiveReload: false,
            preserveVisibleContent: true,
            preservePageStructure: true,
            preservePageMetrics: true,
        });
        // The non-ready view and the unpresented remounted view both downgraded cleanly.
        expect(pendingTransitions.find((entry) => entry.phase === 'loading')?.plan).toMatchObject({
            isReload: true,
            isSelectiveReload: false,
            preserveVisibleContent: false,
            preservePageStructure: false,
            preservePageMetrics: false,
        });
        expect(remountedTransitions.find((entry) => entry.phase === 'loading')?.plan).toMatchObject({
            isReload: true,
            isSelectiveReload: false,
            preserveVisibleContent: false,
            preservePageStructure: false,
            preservePageMetrics: false,
        });
        expect(remountedSurface.snapshot.value.generation).toBeGreaterThan(remountedPriorGen);

        holdSecondDoc.resolve();
        await expect(adopted).resolves.toEqual({ status: 'presented' });
        expect(session.document.value).not.toBe(firstDocument);
        expect(firstDocument?.destroyed).toBe(true);
        expect(rustDocuments.getPdfViewerData).toHaveBeenCalledWith(
            path,
            expect.objectContaining({
                query: { kind: 'document' },
                expectedDocumentRevisionToken: revisionB,
            }),
        );
        expect(readySurface.snapshot.value).toMatchObject({
            generation: readyGenBeforeSave,
            phase: 'ready',
            presentation: 'committed',
            revisionSwapPending: false,
            identity: {
                documentId: path,
                documentRevision: revisionB,
            },
        });
        expect(readyRuntime.livePagePaintMode.value).toBe('visible');
        expect(emittedReadyDocuments).toEqual([session.document.value]);
        await session.dispose();
    });

    it('keeps non-preserved adopt and different-path adopt-preserved on the destructive reload path', async () => {
        const pathA = requireDocumentRef('/tmp/non-preserved-a.pdf');
        const pathB = requireDocumentRef('/tmp/non-preserved-b.pdf');
        const revisionA = requireDocumentRevisionToken('revision-a');
        const revisionB = requireDocumentRevisionToken('revision-b');
        rustDocuments.setDocument(pathA, { revision: revisionA, pageCount: 2 });
        rustDocuments.setDocument(pathB, { revision: revisionB, pageCount: 2 });
        const documentRevisionToken = ref<TDocumentRevisionToken | null>(revisionA);
        const source = shallowRef({
            kind: 'path' as const,
            path: pathA,
            size: 2048,
            revision: revisionA,
        });
        const surface = createDocumentOpenSurfaceSession();
        const runtime = createDocumentViewerRuntime(ref('pdf'), surface);
        const session = createPdfDocumentSession({
            src: computed(() => source.value as never),
            documentRevisionToken: computed(() => documentRevisionToken.value),
        });
        const emittedDocuments: unknown[] = [];
        const transitions: IPdfDocumentTransition[] = [];
        const view = session.attachView({
            chassisAuthority: runtime,
            openSurfaceDocumentId: () => pathA,
            currentPage: computed(() => 1),
            emitDocument: (doc) => emittedDocuments.push(doc),
        });
        const markReadyOnCurrentGeneration = (rev: string) => {
            const gen = surface.snapshot.value.generation;
            surface.metadataReady(2);
            surface.commitGeometry(gen, { width: 100, height: 200, margin: 16 });
            const fence = surface.createRenderFence({
                generation: gen,
                documentRevision: rev,
                renderVersion: gen,
                requestId: gen,
                pageNumber: 1,
            })!;
            surface.commitCanvas(fence);
            surface.commitViewport({
                generation: gen,
                documentRevision: rev,
                viewportIntentId: fence.viewportIntentId,
                documentGeometryRevision: 1,
                interactionEpoch: 0,
                pageNumber: 1,
                left: 0,
                top: 0,
            });
            expect(surface.markReady(fence)).toBe(true);
            return gen;
        };

        await expect(admitSource(session, 'open', source.value)).resolves.toEqual({ status: 'presented' });
        const readyGen = markReadyOnCurrentGeneration(revisionA);

        emittedDocuments.length = 0;
        view.subscribe((transition) => {
            transitions.push(transition);
        });

        // 1) Non-preserved adopt on same path clears presentation and opens a new surface generation.
        rustDocuments.advanceRevision(pathA, revisionB, { pageCount: 2 });
        documentRevisionToken.value = revisionB;
        source.value = { ...source.value, revision: revisionB };
        await expect(admitSource(session, 'adopt', source.value)).resolves.toEqual({ status: 'presented' });
        expect(transitions.find((entry) => entry.phase === 'invalidated')?.isSameDocumentRewrite).toBe(false);
        expect(transitions.find((entry) => entry.phase === 'loading')?.plan.preserveVisibleContent).toBe(false);
        expect(emittedDocuments).toContain(null);
        expect(surface.snapshot.value.generation).toBeGreaterThan(readyGen);

        // 2) Different-path adopt-preserved (e.g. Save As to a new working copy) also must not preserve.
        const secondReadyGen = markReadyOnCurrentGeneration(revisionB);
        transitions.length = 0;
        source.value = { kind: 'path', path: pathB, size: 2048, revision: revisionB };
        await expect(admitSource(session, 'adopt-preserved', source.value)).resolves.toEqual({ status: 'presented' });
        expect(transitions.find((entry) => entry.phase === 'invalidated')?.isSameDocumentRewrite).toBe(false);
        expect(transitions.find((entry) => entry.phase === 'loading')?.plan.preserveVisibleContent).toBe(false);
        expect(surface.snapshot.value.generation).toBeGreaterThan(secondReadyGen);
        await session.dispose();
    });

    it('cancels the revision swap and clears presentation when a preserved adoption fails or is superseded', async () => {
        const path = requireDocumentRef('/tmp/preserved-failure.pdf');
        const revisionA = requireDocumentRevisionToken('revision-a');
        const revisionB = requireDocumentRevisionToken('revision-b');
        const revisionC = requireDocumentRevisionToken('revision-c');
        rustDocuments.setDocument(path, { revision: revisionA, pageCount: 2 });
        const documentRevisionToken = ref<TDocumentRevisionToken | null>(revisionA);
        const source = shallowRef({
            kind: 'path' as const,
            path,
            size: 2048,
            revision: revisionA,
        });
        const surface = createDocumentOpenSurfaceSession();
        const runtime = createDocumentViewerRuntime(ref('pdf'), surface);
        const emitDocument = vi.fn();
        const emitTotalPages = vi.fn();
        const emitLoadError = vi.fn();
        const session = createPdfDocumentSession({
            src: computed(() => source.value as never),
            documentRevisionToken: computed(() => documentRevisionToken.value),
        });
        const view = session.attachView({
            chassisAuthority: runtime,
            openSurfaceDocumentId: () => path,
            currentPage: computed(() => 1),
            emitDocument,
            emitTotalPages,
            emitLoadError,
        });
        await expect(admitSource(session, 'open', source.value)).resolves.toEqual({ status: 'presented' });
        const makeReady = (rev: string) => {
            const gen = surface.snapshot.value.generation;
            surface.metadataReady(2);
            surface.commitGeometry(gen, { width: 100, height: 200, margin: 16 });
            const fence = surface.createRenderFence({
                generation: gen,
                documentRevision: rev,
                renderVersion: gen,
                requestId: gen,
                pageNumber: 1,
            })!;
            surface.commitCanvas(fence);
            surface.commitViewport({
                generation: gen,
                documentRevision: rev,
                viewportIntentId: fence.viewportIntentId,
                documentGeometryRevision: 1,
                interactionEpoch: 0,
                pageNumber: 1,
                left: 0,
                top: 0,
            });
            expect(surface.markReady(fence)).toBe(true);
            return gen;
        };
        makeReady(revisionA);
        emitDocument.mockClear();
        emitTotalPages.mockClear();
        emitLoadError.mockClear();

        // 1) Failure clears the revision swap, presented document, and reports load error.
        const loadFailure = new Error('saved reader failed');
        rustDocuments.advanceRevision(path, revisionB, {
            pageCount: 2,
            onQuery: (query, { defaultResolve }) => {
                if (query.kind === 'document') {
                    return Promise.reject(loadFailure);
                }
                return defaultResolve();
            },
        });
        documentRevisionToken.value = revisionB;
        source.value = { ...source.value, revision: revisionB };
        await expect(admitSource(session, 'adopt-preserved', source.value)).resolves.toEqual({
            status: 'failed',
            error: loadFailure,
        });
        expect(emitLoadError).toHaveBeenCalledExactlyOnceWith(loadFailure);
        expect(emitDocument).toHaveBeenLastCalledWith(null);
        expect(emitTotalPages).toHaveBeenLastCalledWith(0);
        expect(surface.snapshot.value.revisionSwapPending).toBe(false);

        // 2) Superseding an in-flight preserved adoption with a non-preserved adopt cancels the swap
        //    and does not leak preserveVisibleContent to the superseding adopt.
        rustDocuments.setDocument(path, { revision: revisionA, pageCount: 2 });
        documentRevisionToken.value = revisionA;
        source.value = { ...source.value, revision: revisionA };
        await expect(admitSource(session, 'open', source.value)).resolves.toEqual({ status: 'presented' });
        const readyGen = makeReady(revisionA);

        const holdB = Promise.withResolvers<void>();
        const startedB = Promise.withResolvers<void>();
        rustDocuments.setDocument(path, {
            revision: revisionB,
            pageCount: 2,
            onQuery: async (query, { defaultResolve }) => {
                if (query.kind === 'document') {
                    startedB.resolve();
                    await holdB.promise;
                }
                return defaultResolve();
            },
        });
        documentRevisionToken.value = revisionB;
        source.value = { ...source.value, revision: revisionB };
        const loadingPlans: Array<{ revision: string | null; preserveVisibleContent: boolean }> = [];
        view.subscribe((transition) => {
            if (transition.phase === 'loading') {
                loadingPlans.push({
                    revision: transition.fence.documentRevision,
                    preserveVisibleContent: transition.plan.preserveVisibleContent,
                });
            }
        });
        const preservedJob = admitSource(session, 'adopt-preserved', source.value);
        await startedB.promise;
        expect(surface.snapshot.value.revisionSwapPending).toBe(true);

        rustDocuments.setDocument(path, { revision: revisionC, pageCount: 2 });
        documentRevisionToken.value = revisionC;
        source.value = { ...source.value, revision: revisionC };
        const supersedingAdopt = admitSource(session, 'adopt', source.value);
        holdB.resolve();

        await expect(preservedJob).resolves.toEqual({ status: 'superseded' });
        await expect(supersedingAdopt).resolves.toEqual({ status: 'presented' });
        expect(surface.snapshot.value.revisionSwapPending).toBe(false);
        expect(surface.snapshot.value.generation).toBeGreaterThan(readyGen);
        expect(loadingPlans.at(-1)).toEqual({
            revision: revisionC,
            preserveVisibleContent: false,
        });

        // 3) Disposing a view mid-preserved-adoption cancels its revision swap so a remounted view
        //    starts a fresh generation instead of inheriting a dangling revisionSwapPending.
        const readyBeforeUnmountGen = makeReady(revisionC);
        const holdUnmount = Promise.withResolvers<void>();
        const startedUnmount = Promise.withResolvers<void>();
        rustDocuments.setDocument(path, {
            revision: revisionB,
            pageCount: 2,
            onQuery: async (query, { defaultResolve }) => {
                if (query.kind === 'document') {
                    startedUnmount.resolve();
                    await holdUnmount.promise;
                }
                return defaultResolve();
            },
        });
        documentRevisionToken.value = revisionB;
        source.value = { ...source.value, revision: revisionB };
        const unmountJob = admitSource(session, 'adopt-preserved', source.value);
        await startedUnmount.promise;
        expect(surface.snapshot.value.revisionSwapPending).toBe(true);

        await view.dispose();
        holdUnmount.resolve();
        await expect(unmountJob).resolves.toEqual({ status: 'released' });
        expect(surface.snapshot.value.revisionSwapPending).toBe(false);
        expect(
            surface.acquireSource(
                {
                    documentId: path,
                    documentRevision: revisionB,
                },
                readyBeforeUnmountGen,
            ),
        ).toBeGreaterThan(readyBeforeUnmountGen);
        await session.dispose();
    });

    it('clears a pending source without waiting for its loader to resolve', async () => {
        const pendingA = browserPdfLoader.enqueueDeferredOpen();
        const source = ref<Blob | null>(new Blob(['a'], { type: 'application/pdf' }));
        const emitDocument = vi.fn();
        const session = createPdfDocumentSession({ src: computed(() => source.value as never) });
        session.attachView({ emitDocument });

        session.loadPublishedSource();
        await vi.waitFor(() => {
            expect(browserPdfLoader.loadBrowserPdfDocument).toHaveBeenCalledTimes(1);
        });

        source.value = null;
        void admitSource(session, 'clear', null);

        await vi.waitFor(() => {
            expect(pendingA.signal?.aborted).toBe(true);
            expect(session.loadState.value.status).toBe('idle');
        });
        expect(session.document.value).toBeNull();
        expect(emitDocument).toHaveBeenLastCalledWith(null);

        pendingA.settle();
        await session.dispose();
    });

    it('keeps the newly presented PDF when an older clear finishes', async () => {
        const docA = browserPdfLoader.enqueueOpen({ pageCount: 1 });
        const docB = browserPdfLoader.enqueueOpen({ pageCount: 2 });
        const source = shallowRef<Blob | null>(new Blob(['a'], { type: 'application/pdf' }));
        const session = createPdfDocumentSession({ src: computed(() => source.value as never) });
        const view = session.attachView();
        const clearStarted = Promise.withResolvers<void>();
        const releaseClear = Promise.withResolvers<void>();
        view.subscribe((transition) => {
            if (transition.phase !== 'invalidated' || transition.reason !== 'source-cleared') {
                return;
            }
            clearStarted.resolve();
            return releaseClear.promise;
        });

        try {
            await session.loadPublishedSource()?.finished;
            expect(session.document.value).toBe(docA.document);
            source.value = null;
            const clear = admitSource(session, 'clear', null);
            await clearStarted.promise;
            source.value = new Blob(['b'], { type: 'application/pdf' });
            await expect(admitSource(session, 'open', source.value)).resolves.toEqual({ status: 'presented' });
            expect(session.document.value).toBe(docB.document);

            releaseClear.resolve();
            await clear;
            await new Promise<void>((resolve) => setImmediate(resolve));
            expect(session.document.value).toBe(docB.document);
        } finally {
            releaseClear.resolve();
            await session.dispose();
        }
    });

    it('presents a new document while the outgoing one still reads its page geometry', async () => {
        const geometryRequested = Promise.withResolvers<void>();
        const heldPage = Promise.withResolvers<never>();
        const docA = browserPdfLoader.enqueueOpen({
            onQuery: (query, { defaultResolve }) => {
                if (query.kind === 'page') {
                    geometryRequested.resolve();
                    return heldPage.promise;
                }
                return defaultResolve();
            },
        });
        const docB = browserPdfLoader.enqueueOpen();
        const source = shallowRef<Blob | null>(new Blob(['a'], { type: 'application/pdf' }));
        const session = createPdfDocumentSession({ src: computed(() => source.value as never) });
        const emitDocument = vi.fn();
        session.attachView({ emitDocument });

        try {
            void admitSource(session, 'open', source.value);
            await geometryRequested.promise;
            source.value = new Blob(['b'], { type: 'application/pdf' });
            void admitSource(session, 'open', source.value);

            await vi.waitFor(
                () => {
                    expect(docB.document).not.toBeNull();
                    expect(emitDocument).toHaveBeenLastCalledWith(docB.document);
                },
                { timeout: 500 },
            );
            expect(emitDocument).not.toHaveBeenCalledWith(docA.document);
            expect(docA.destroySpy).toHaveBeenCalledOnce();
        } finally {
            await session.dispose();
        }
    });

    it('suppresses a superseded load rejection but emits the current load failure', async () => {
        const staleLoad = browserPdfLoader.enqueueDeferredOpen();
        const replacement = browserPdfLoader.enqueueOpen();
        const currentFailure = new Error('current PDF parse failed');
        browserPdfLoader.enqueueRejectedOpen(currentFailure);
        const source = computed(() => new Blob(['pdf'], { type: 'application/pdf' }) as never);
        const emitLoadError = vi.fn();
        const session = createPdfDocumentSession({ src: source });
        session.attachView({ emitLoadError });

        const superseded = session.loadPublishedSource()?.finished;
        await vi.waitFor(() => {
            expect(browserPdfLoader.loadBrowserPdfDocument).toHaveBeenCalledTimes(1);
        });
        await admitSource(session, 'open');
        staleLoad.reject(new Error('superseded PDF parse failed'));
        await superseded;

        expect(session.document.value).toBe(replacement.document);
        expect(emitLoadError).not.toHaveBeenCalled();

        await admitSource(session, 'open');

        expect(emitLoadError).toHaveBeenCalledExactlyOnceWith(currentFailure);
        expect(session.loadError.value).toBe(currentFailure);
        await session.dispose();
    });
});

describe('PdfDocumentSession linked views', () => {
    beforeEach(() => {
        vi.clearAllMocks();
        rustDocuments.reset();
        browserPdfLoader.reset();
    });

    function observe(view: ReturnType<ReturnType<typeof createPdfDocumentSession>['attachView']>) {
        const phases: string[] = [];
        view.subscribe((transition) => {
            phases.push(transition.phase);
        });
        return phases;
    }

    it('opens the PDF once and presents it in every view', async () => {
        browserPdfLoader.enqueueOpen();
        const session = createPdfDocumentSession({ src: computed(() => new Blob(['pdf'], { type: 'application/pdf' }) as never) });
        const left = observe(session.attachView());
        const right = observe(session.attachView());

        await session.loadPublishedSource()?.finished;

        expect(browserPdfLoader.loadBrowserPdfDocument).toHaveBeenCalledOnce();
        expect(left).toEqual(['loading', 'ready', 'settled']);
        expect(right).toEqual(['loading', 'ready', 'settled']);
        await session.dispose();
    });

    it('keeps a Save current when its view stops being active and refuses it once the source is replaced', async () => {
        const first = browserPdfLoader.enqueueOpen();
        const second = browserPdfLoader.enqueueOpen();
        const src = ref(new Blob(['first'], { type: 'application/pdf' }));
        const active = ref(true);
        const session = createPdfDocumentSession({ src: computed(() => src.value as never) });
        const view = observe(session.attachView({ isActive: computed(() => active.value) }));
        await session.loadPublishedSource()?.finished;
        expect(session.pdfDocument.value).toBe(first.document);
        const transaction = usePdfViewerSaveTransaction({ pdfDocument: session.pdfDocument });
        const save = await transaction.runSaveTransaction({
            mode: 'persist',
            nativeCapabilities: {
                hasNativePdfMutationCapability: false,
                canPersistNativeMetadataMutations: false,
            },
            dirtyState: {
                annotationDirty: false,
                hasAnnotationChanges: false,
                shapeStateDirty: false,
            },
            documentStructure: {
                pageLabelsDirty: false,
                pageLabelRanges: [],
                bookmarksDirty: false,
                bookmarkItems: [],
                untitledBookmarkLabel: 'Untitled',
                totalPages: 1,
            },
        });

        // Switching to another tab deactivates the view; the document it saves is unchanged.
        active.value = false;
        await vi.waitFor(() => expect(view.at(-1)).toBe('invalidated'));
        await expect(save.assertAnnotationSaveCurrent?.()).resolves.toBeUndefined();

        active.value = true;
        src.value = new Blob(['second'], { type: 'application/pdf' });
        void admitSource(session, 'reload', src.value);
        await vi.waitFor(() => expect(session.pdfDocument.value).toBe(second.document));
        await expect(save.assertAnnotationSaveCurrent?.()).rejects.toThrow('PDF document changed after the save frontier was captured');
        await session.dispose();
    });

    it('keeps the PDF document until the last view leaves', async () => {
        const shared = browserPdfLoader.enqueueOpen();
        const session = createPdfDocumentSession({ src: computed(() => new Blob(['pdf'], { type: 'application/pdf' }) as never) });
        const left = session.attachView();
        const right = session.attachView();
        await session.loadPublishedSource()?.finished;

        await left.dispose();
        expect(session.pdfDocument.value).toBe(shared.document);

        await right.dispose();
        expect(session.pdfDocument.value).toBeNull();
        await vi.waitFor(() => expect(shared.destroySpy).toHaveBeenCalledOnce());
        expect(shared.document?.destroyed).toBe(true);
    });

    it('presents a new document, not the outgoing one, to a view that mounts while the last view is still leaving', async () => {
        const docA = browserPdfLoader.enqueueOpen();
        const docB = browserPdfLoader.enqueueOpen();
        const source = shallowRef<Blob | null>(new Blob(['a'], { type: 'application/pdf' }));
        const session = createPdfDocumentSession({ src: computed(() => source.value as never) });
        const first = session.attachView();
        const firstLeft = Promise.withResolvers<void>();
        first.registerDisposable(() => firstLeft.promise);
        await session.loadPublishedSource()?.finished;
        const leaving = first.dispose();

        try {
            source.value = new Blob(['b'], { type: 'application/pdf' });
            void admitSource(session, 'open', source.value);
            const shown: unknown[] = [];
            session.attachView({ emitDocument: (document) => shown.push(document) }).present();
            firstLeft.resolve();
            await leaving;

            await vi.waitFor(() => expect(shown.at(-1)).toBe(docB.document));
            expect(docB.document).not.toBeNull();
            expect(shown).not.toContain(docA.document);
        } finally {
            firstLeft.resolve();
            await session.dispose();
        }
    });
});

describe('PdfDocumentSession residency across views', () => {
    beforeEach(() => {
        vi.clearAllMocks();
        rustDocuments.reset();
        browserPdfLoader.reset();
    });

    it('reclaims caches when the last active view leaves only after the other views have cancelled their work', async () => {
        const shared = browserPdfLoader.enqueueOpen();
        const cancellation = Promise.withResolvers<undefined>();
        const rightActive = ref(true);
        const session = createPdfDocumentSession({ src: computed(() => new Blob(['pdf'], { type: 'application/pdf' }) as never) });
        const left = session.attachView();
        const invalidation = vi.fn(() => cancellation.promise);
        session
            .attachView({ isActive: computed(() => rightActive.value) })
            .subscribe((transition) => (transition.phase === 'invalidated' ? invalidation() : undefined));
        await session.loadPublishedSource()?.finished;

        rightActive.value = false;
        await vi.waitFor(() => expect(invalidation).toHaveBeenCalledOnce());
        await left.dispose();
        await Promise.resolve();
        expect(shared.cleanupSpy).not.toHaveBeenCalled();

        cancellation.resolve(undefined);
        await vi.waitFor(() => expect(shared.cleanupSpy).toHaveBeenCalled());
        await session.dispose();
    });

    it('keeps A intact and presents B to no view when a queued adoption is released while ready holds the barrier', async () => {
        const docA = browserPdfLoader.enqueueOpen();
        const docB = browserPdfLoader.enqueueOpen();
        const sourceA = new Blob(['a'], { type: 'application/pdf' });
        const sourceB = new Blob(['b'], { type: 'application/pdf' });
        const source = shallowRef<Blob | null>(sourceA);
        const session = createPdfDocumentSession({ src: computed(() => source.value as never) });
        const firstShown: unknown[] = [];
        const first = session.attachView({ emitDocument: (document) => firstShown.push(document) });
        const readyStarted = Promise.withResolvers<void>();
        const holdReadyA = Promise.withResolvers<void>();
        first.subscribe((transition) => {
            if (transition.phase !== 'ready') {
                return;
            }
            readyStarted.resolve();
            return holdReadyA.promise;
        });

        try {
            const loadA = session.loadPublishedSource()?.finished;
            await readyStarted.promise;

            // Queue adoption B behind A's deferred ready transition.
            source.value = sourceB;
            const jobB = createPdfSourceJob('adopt', { src: shallowRef(sourceB as never) });
            session.admit(jobB);

            // A late split view mounting while B is still queued must not enter beginLoad before admission.
            const splitBeforeShown: unknown[] = [];
            const splitBeforePhases: string[] = [];
            const splitBefore = session.attachView({ emitDocument: (document) => splitBeforeShown.push(document) });
            splitBefore.subscribe((transition) => {
                splitBeforePhases.push(transition.phase);
            });
            splitBefore.present();
            expect(splitBefore.isViewLoading.value).toBe(false);
            expect(splitBeforePhases).toEqual([]);

            // Close / window close releases queued adoption B before the barrier drains.
            settlePdfSourceJob(jobB, { status: 'released' });
            await expect(jobB.finished).resolves.toEqual({ status: 'released' });

            // A late split view mounting after B is released presents intact A, never B.
            const splitAfterShown: unknown[] = [];
            const splitAfter = session.attachView({ emitDocument: (document) => splitAfterShown.push(document) });
            splitAfter.present();

            holdReadyA.resolve();
            await loadA;
            await nextTick();
            await new Promise<void>((resolve) => setImmediate(resolve));

            expect(browserPdfLoader.loadBrowserPdfDocument).toHaveBeenCalledTimes(1);
            expect(docB.document).toBeNull();
            expect(session.document.value).toBe(docA.document);
            expect(docA.destroySpy).not.toHaveBeenCalled();
            expect(firstShown.filter(Boolean)).toEqual([docA.document]);
            expect(firstShown.at(-1)).toBe(docA.document);
            expect(splitBeforeShown.filter(Boolean)).toEqual([docA.document]);
            expect(splitBeforeShown.at(-1)).toBe(docA.document);
            expect(splitBefore.isViewLoading.value).toBe(false);
            expect(splitBeforePhases).toEqual(['loading', 'ready', 'settled']);
            expect(splitAfterShown.filter(Boolean)).toEqual([docA.document]);
            expect(splitAfterShown.at(-1)).toBe(docA.document);
        } finally {
            holdReadyA.resolve();
            await session.dispose();
        }
    });

    it('does not invalidate an active view when hide and re-show occur while earlier ready holds the barrier', async () => {
        const docA = browserPdfLoader.enqueueOpen();
        const active = ref(true);
        const session = createPdfDocumentSession({ src: computed(() => new Blob(['a'], { type: 'application/pdf' }) as never) });
        const view = session.attachView({ isActive: computed(() => active.value) });
        const readyStarted = Promise.withResolvers<void>();
        const holdReadyA = Promise.withResolvers<void>();
        const phases: string[] = [];
        let readyFence: IPdfDocumentTransition['fence'] | null = null;
        let visiblePageSurvived = false;
        view.subscribe((transition) => {
            phases.push(transition.phase);
            if (transition.phase === 'ready') {
                readyFence = transition.fence;
                visiblePageSurvived = true;
                readyStarted.resolve();
                return holdReadyA.promise;
            }
            if (transition.phase === 'invalidated' && !transition.isSameDocumentRewrite) {
                visiblePageSurvived = false;
            }
            return undefined;
        });

        try {
            const loadA = session.loadPublishedSource()?.finished;
            await readyStarted.promise;

            // Hide and rapidly re-show the view before ready releases the barrier.
            active.value = false;
            await nextTick();
            active.value = true;
            await nextTick();

            holdReadyA.resolve();
            await expect(loadA).resolves.toEqual({ status: 'presented' });
            await nextTick();
            await new Promise<void>((resolve) => setImmediate(resolve));

            expect(phases).toEqual(['loading', 'ready', 'settled']);
            expect(visiblePageSurvived).toBe(true);
            expect(readyFence).not.toBeNull();
            expect(view.isCurrent(readyFence!)).toBe(true);
            expect(docA.cleanupSpy).not.toHaveBeenCalled();
        } finally {
            holdReadyA.resolve();
            await session.dispose();
        }
    });
});
