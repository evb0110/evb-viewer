import {beforeEach, describe, expect, it, vi} from 'vitest';
import {computed, nextTick, ref, shallowRef} from 'vue';
import {requireDocumentRef} from '@contracts/documentRef';
import {requireDocumentRevisionToken, type TDocumentRevisionToken} from '@contracts/documentRevision';
import {createElectronPlatformApiFixture} from '@tests/helpers/createElectronPlatformApiFixture';
import type {IPdfDocumentTransition, TPdfDocumentSession} from '@app/modules/pdf-viewer/runtime/sessions/pdfDocumentSession';
import {
    createPdfSourceJob,
    settlePdfSourceJob,
    type TPdfSourceJobIntent,
} from '@app/modules/pdf-viewer/runtime/sessions/pdfDocumentSessionSlot';

/** Publishes a source to the session as the document does: the returned outcome is its job's. */
function admitSource(session: TPdfDocumentSession, intent: TPdfSourceJobIntent, source: unknown = session.currentJob?.source ?? null) {
    return session.admit(createPdfSourceJob(intent, {src: shallowRef(source as never)})).finished;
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

class MockPdfDataRangeTransport {
    public onDataRange = vi.fn();
    public abort = vi.fn();

    constructor(length: number, initialData: Uint8Array) {
        void length;
        void initialData;
    }
}

const pdfjsState = {
    version: '6.3.311',
    GlobalWorkerOptions: {workerSrc: ''},
    VerbosityLevel: {ERRORS: 0},
    getDocument: vi.fn(),
    PDFDataRangeTransport: MockPdfDataRangeTransport,
};

vi.mock('pdfjs-dist', () => pdfjsState);

const electronApi = createElectronPlatformApiFixture({documentFiles: {readFileRange: vi.fn()}});
vi.mock('@app/utils/platform', () => ({getPlatformAPI: () => electronApi}));

const {createPdfDocumentSession} = await import('@app/modules/pdf-viewer/runtime/sessions/pdfDocumentSession');
const {usePdfViewerSaveTransaction} = await import('@app/modules/pdf-viewer/runtime/save/usePdfViewerSaveTransaction');

function createDocumentProxy(id: string, numPages = 1) {
    return {
        id,
        numPages,
        getPage: vi.fn(async () => ({
            getViewport: () => ({
                width: 100,
                height: 200,
            }),
            cleanup: vi.fn(),
        })),
        loadingTask: {destroy: vi.fn(async () => undefined)},
        cleanup: vi.fn(async () => undefined),
    };
}

/** Resolves the PDF.js loading task only when the test asks for it. */
function createDeferredLoadingTask(document: ReturnType<typeof createDocumentProxy>) {
    let resolveTask!: (value: unknown) => void;
    const promise = new Promise((resolve) => {
        resolveTask = resolve;
    });
    return {
        task: {
            promise,
            destroy: vi.fn(async () => undefined),
        },
        settle: () => resolveTask(document),
    };
}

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
        prepareRevisionSwap: vi.fn((identity: {documentId: string; documentRevision: TDocumentRevisionToken}) => {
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
        vi.stubGlobal('URL', {
            ...URL,
            createObjectURL: () => 'blob:pdf',
            revokeObjectURL: () => undefined,
        });
    });

    it('opens a remounted rendering subscriber after its predecessor wedged mid-open', async () => {
        const wedgedDocument = createDocumentProxy('wedged');
        const wedged = createDeferredLoadingTask(wedgedDocument);
        const recoveredDocument = createDocumentProxy('recovered');
        pdfjsState.getDocument.mockReturnValueOnce(wedged.task).mockReturnValue({
            promise: Promise.resolve(recoveredDocument),
            destroy: vi.fn(),
        });

        const source = computed(() => new Blob(['pdf'], {type: 'application/pdf'}) as never);
        const predecessor = createPdfDocumentSession({src: source});
        const predecessorView = predecessor.attachView();
        const predecessorPhases: IPdfDocumentTransition[] = [];
        predecessorView.subscribe((transition) => {
            predecessorPhases.push(transition);
        });

        // The predecessor open never resolves: it parks in `loading`.
        const wedgedLoad = predecessor.loadPublishedSource()?.finished;
        await vi.waitFor(() => {
            expect(pdfjsState.getDocument).toHaveBeenCalledTimes(1);
        });
        expect(predecessorPhases.map((phase) => phase.phase)).toEqual(['loading']);
        const wedgedFence = predecessorPhases[0]!.fence;
        await predecessor.dispose();

        const successor = createPdfDocumentSession({src: source});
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
        expect(successor.document.value).toBe(recoveredDocument);
        expect(renderingFence).not.toBeNull();
        expect(successorView.isCurrent(renderingFence!)).toBe(true);

        // A disposed predecessor resolving afterwards cannot invalidate or
        // tear down the remounted rendering session.
        wedged.settle();
        await wedgedLoad;
        expect(predecessorPhases).toHaveLength(1);
        expect(predecessorView.isCurrent(wedgedFence)).toBe(false);
        expect(successor.document.value).toBe(recoveredDocument);
        expect(renderingPhases.at(-1)).toBe('settled');
    });

    it('fences a stale ready transition before a later rendering subscriber can tear down', async () => {
        pdfjsState.getDocument.mockReturnValue({
            promise: Promise.resolve(createDocumentProxy('a')),
            destroy: vi.fn(),
        });
        const source = computed(() => new Blob(['pdf'], {type: 'application/pdf'}) as never);
        const session = createPdfDocumentSession({src: source});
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
    });

    it('moves the reading page of a linked view that could not stage the page mutation', async () => {
        const previousRevision = requireDocumentRevisionToken('drt1:before-delete');
        const nextRevision = requireDocumentRevisionToken('drt1:after-delete');
        const {chassisAuthority} = createRevisionSwapAuthority(previousRevision);
        const session = createPdfDocumentSession({
            src: computed(() => new Blob(['pdf'], {type: 'application/pdf'}) as never),
            documentRevisionToken: computed(() => previousRevision),
        });
        const staged = session.attachView({chassisAuthority});
        const unstaged = session.attachView();
        pdfjsState.getDocument.mockImplementation(() => ({
            promise: Promise.resolve(createDocumentProxy(crypto.randomUUID(), 200)),
            destroy: vi.fn(),
        }));
        await session.loadPublishedSource()?.finished;
        // Page 1 is deleted; the staging view reads page 9, the other page 5.
        const pageIdentityDelta = {
            previousPageCount: 200,
            pages: Array.from({length: 199}, (_, index) => ({fromPageNumber: index + 2})),
        };
        expect(staged.preparePageMutationRevisionSwap(String(nextRevision), [1], 8, undefined, pageIdentityDelta)).toBe(true);
        expect(unstaged.preparePageMutationRevisionSwap(String(nextRevision), [1], 4, undefined, pageIdentityDelta)).toBe(false);

        expect(staged.carryAnchorThroughPageMutation({page: 9})).toEqual({page: 8});
        expect(unstaged.carryAnchorThroughPageMutation({page: 5})).toEqual({page: 4});
        // The deleted page itself reads the nearest page that remains.
        expect(unstaged.carryAnchorThroughPageMutation({page: 1})).toEqual({page: 1});
        await session.dispose();
    });

    it('seeds the opening geometry when an open begins and keeps measured geometry through a rewrite', async () => {
        const revision = requireDocumentRevisionToken('drt1:opening-seed');
        const {surface, chassisAuthority} = createRevisionSwapAuthority(revision);
        (surface.snapshot.value as Record<string, unknown>).openingPageGeometry = {
            documentId: 'scan.pdf',
            pageNumber: 1,
            pageCount: 1,
            width: 300,
            height: 400,
            rotation: 0,
            pages: [{widthPoints: 300, heightPoints: 400, rotation: 0, userUnit: 1}],
        };
        Object.assign(surface, {viewportSession: ref({requestedPage: 1})});
        const opening = createDeferredLoadingTask(createDocumentProxy('opened'));
        const rewrite = createDeferredLoadingTask(createDocumentProxy('rewritten'));
        pdfjsState.getDocument.mockReturnValueOnce(opening.task).mockReturnValueOnce(rewrite.task);
        const session = createPdfDocumentSession({
            src: computed(() => new Blob(['pdf'], {type: 'application/pdf'}) as never),
            documentRevisionToken: computed(() => revision),
        });
        session.attachView({
            chassisAuthority,
            originalDocumentId: computed(() => 'scan.pdf'),
            currentPage: computed(() => 1),
        });

        // While PDF.js reads, the page has the opening shape.
        const opened = admitSource(session, 'open', new Blob(['pdf'], {type: 'application/pdf'}));
        await vi.waitFor(() => expect(pdfjsState.getDocument).toHaveBeenCalledTimes(1));
        expect(session.pageMetrics.value[0]?.width).toBe(300);
        opening.settle();
        await expect(opened).resolves.toEqual({status: 'presented'});
        // PDF.js measured the page at 100 points; the rewrite keeps that, not the opening shape.
        expect(session.pageMetrics.value[0]?.width).toBe(100);
        const rewritten = admitSource(session, 'reload');
        await vi.waitFor(() => expect(pdfjsState.getDocument).toHaveBeenCalledTimes(2));
        expect(session.pageMetrics.value[0]?.width).not.toBe(300);
        rewrite.settle();
        await expect(rewritten).resolves.toEqual({status: 'presented'});
        expect(session.pageMetrics.value[0]?.width).toBe(100);
        await session.dispose();
    });

    it('starts a replacement from the source watcher while the previous load is unresolved', async () => {
        const sourceA = new Blob(['a'], {type: 'application/pdf'});
        const sourceB = new Blob(['b'], {type: 'application/pdf'});
        const pendingA = createDeferredLoadingTask(createDocumentProxy('a'));
        const documentB = createDocumentProxy('b');
        pdfjsState.getDocument.mockReturnValueOnce(pendingA.task).mockReturnValueOnce({
            promise: Promise.resolve(documentB),
            destroy: vi.fn(async () => undefined),
        });
        const source = ref<Blob | null>(sourceA);
        const session = createPdfDocumentSession({src: computed(() => source.value as never)});
        session.attachView();

        session.loadPublishedSource();
        await vi.waitFor(() => {
            expect(pdfjsState.getDocument).toHaveBeenCalledTimes(1);
        });

        source.value = sourceB;
        void admitSource(session, 'reload', sourceB);

        await vi.waitFor(() => {
            expect(pdfjsState.getDocument).toHaveBeenCalledTimes(2);
        });

        expect(session.document.value).toBe(documentB);
        pendingA.settle();
        await session.dispose();
    });

    it('treats a changed path revision as a new document load', async () => {
        electronApi.documentFiles.readFileRange.mockResolvedValue(Uint8Array.of(1, 2, 3, 4));
        pdfjsState.getDocument
            .mockReturnValueOnce({
                promise: Promise.resolve(createDocumentProxy('revision-a')),
                destroy: vi.fn(async () => undefined),
            })
            .mockReturnValueOnce({
                promise: Promise.resolve(createDocumentProxy('revision-b')),
                destroy: vi.fn(async () => undefined),
            });
        const source = ref({
            kind: 'path' as const,
            path: requireDocumentRef('/tmp/revisioned.pdf'),
            size: 2048,
            revision: 'revision-a',
        });
        const loadingTransitions: IPdfDocumentTransition[] = [];
        const session = createPdfDocumentSession({src: computed(() => source.value as never)});
        session.attachView().subscribe((transition) => {
            if (transition.phase === 'loading') {
                loadingTransitions.push(transition);
            }
        });

        await session.loadPublishedSource()?.finished;
        source.value = {
            ...source.value,
            revision: 'revision-b',
        };
        void admitSource(session, 'reload', source.value as never);

        await vi.waitFor(() => {
            expect(pdfjsState.getDocument).toHaveBeenCalledTimes(2);
        });

        expect(loadingTransitions.at(-1)?.isSameDocumentRewrite).toBe(false);
        expect(session.document.value).toMatchObject({id: 'revision-b'});
        await session.dispose();
    });

    it('clears a pending source without waiting for its loader to resolve', async () => {
        const pendingA = createDeferredLoadingTask(createDocumentProxy('a'));
        pdfjsState.getDocument.mockReturnValueOnce(pendingA.task);
        const source = ref<Blob | null>(new Blob(['a'], {type: 'application/pdf'}));
        const emitDocument = vi.fn();
        const session = createPdfDocumentSession({src: computed(() => source.value as never)});
        session.attachView({emitDocument});

        session.loadPublishedSource();
        await vi.waitFor(() => {
            expect(pdfjsState.getDocument).toHaveBeenCalledTimes(1);
        });

        source.value = null;
        void admitSource(session, 'clear', null);

        await vi.waitFor(() => {
            expect(pendingA.task.destroy).toHaveBeenCalledOnce();
        });
        expect(session.document.value).toBeNull();
        expect(session.loadState.value.status).toBe('idle');
        expect(emitDocument).toHaveBeenLastCalledWith(null);

        pendingA.settle();
        await session.dispose();
    });

    it('keeps the newly presented PDF when an older clear finishes', async () => {
        const a = createDocumentProxy('old');
        const b = createDocumentProxy('new');
        pdfjsState.getDocument
            .mockReturnValueOnce({promise: Promise.resolve(a), destroy: vi.fn()})
            .mockReturnValueOnce({promise: Promise.resolve(b), destroy: vi.fn()});
        const source = shallowRef<Blob | null>(new Blob(['a'], {type: 'application/pdf'}));
        const session = createPdfDocumentSession({src: computed(() => source.value as never)});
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
            source.value = null;
            const clear = admitSource(session, 'clear', null);
            await clearStarted.promise;
            source.value = new Blob(['b'], {type: 'application/pdf'});
            await expect(admitSource(session, 'open', source.value)).resolves.toEqual({status: 'presented'});
            expect(session.document.value).toMatchObject({id: 'new'});

            releaseClear.resolve();
            await clear;
            await new Promise<void>((resolve) => setImmediate(resolve));
            expect(session.document.value).toMatchObject({id: 'new'});
        } finally {
            releaseClear.resolve();
            await session.dispose();
        }
    });

    it('presents a new document while the outgoing one still reads its page geometry', async () => {
        const geometryRequested = Promise.withResolvers<void>();
        const heldPage = Promise.withResolvers<never>();
        const a = {
            ...createDocumentProxy('a'),
            getPage: vi.fn(() => {
                geometryRequested.resolve();
                return heldPage.promise;
            }),
            // Destroying the document terminates its PDF.js worker, which rejects the pending page request.
            loadingTask: {destroy: vi.fn(async () => heldPage.reject(new DOMException('Worker was terminated.', 'AbortError')))},
        };
        const b = createDocumentProxy('b');
        pdfjsState.getDocument
            .mockReturnValueOnce({promise: Promise.resolve(a), destroy: vi.fn()})
            .mockReturnValueOnce({promise: Promise.resolve(b), destroy: vi.fn()});
        const source = shallowRef<Blob | null>(new Blob(['a'], {type: 'application/pdf'}));
        const session = createPdfDocumentSession({src: computed(() => source.value as never)});
        const emitDocument = vi.fn();
        session.attachView({emitDocument});

        try {
            void admitSource(session, 'open', source.value);
            await geometryRequested.promise;
            source.value = new Blob(['b'], {type: 'application/pdf'});
            void admitSource(session, 'open', source.value);

            await vi.waitFor(() => expect(emitDocument).toHaveBeenLastCalledWith(b), {timeout: 500});
            expect(emitDocument).not.toHaveBeenCalledWith(a);
        } finally {
            await session.dispose();
        }
    });

    it('suppresses a superseded load rejection but emits the current load failure', async () => {
        const staleLoad = Promise.withResolvers<ReturnType<typeof createDocumentProxy>>();
        const currentFailure = new Error('current PDF parse failed');
        pdfjsState.getDocument
            .mockReturnValueOnce({
                promise: staleLoad.promise,
                destroy: vi.fn(async () => undefined),
            })
            .mockReturnValueOnce({
                promise: Promise.resolve(createDocumentProxy('replacement')),
                destroy: vi.fn(async () => undefined),
            })
            .mockImplementationOnce(() => ({
                promise: Promise.reject(currentFailure),
                destroy: vi.fn(async () => undefined),
            }));
        const source = computed(() => new Blob(['pdf'], {type: 'application/pdf'}) as never);
        const emitLoadError = vi.fn();
        const session = createPdfDocumentSession({src: source});
        session.attachView({emitLoadError});

        const superseded = session.loadPublishedSource()?.finished;
        await vi.waitFor(() => {
            expect(pdfjsState.getDocument).toHaveBeenCalledTimes(1);
        });
        await admitSource(session, 'open');
        staleLoad.reject(new Error('superseded PDF parse failed'));
        await superseded;

        expect(session.document.value).toMatchObject({id: 'replacement'});
        expect(emitLoadError).not.toHaveBeenCalled();

        await admitSource(session, 'open');

        expect(emitLoadError).toHaveBeenCalledExactlyOnceWith(currentFailure);
        expect(session.loadError.value).toBe(currentFailure);
    });
});

describe('PdfDocumentSession linked views', () => {
    beforeEach(() => {
        vi.clearAllMocks();
        vi.stubGlobal('URL', {
            ...URL,
            createObjectURL: () => 'blob:pdf',
            revokeObjectURL: () => undefined,
        });
    });

    function observe(view: ReturnType<ReturnType<typeof createPdfDocumentSession>['attachView']>) {
        const phases: string[] = [];
        view.subscribe((transition) => {
            phases.push(transition.phase);
        });
        return phases;
    }

    it('opens the PDF once and presents it in every view', async () => {
        pdfjsState.getDocument.mockReturnValue({
            promise: Promise.resolve(createDocumentProxy('shared')),
            destroy: vi.fn(),
        });
        const session = createPdfDocumentSession({src: computed(() => new Blob(['pdf'], {type: 'application/pdf'}) as never)});
        const left = observe(session.attachView());
        const right = observe(session.attachView());

        await session.loadPublishedSource()?.finished;

        expect(pdfjsState.getDocument).toHaveBeenCalledOnce();
        expect(left).toEqual(['loading', 'ready', 'settled']);
        expect(right).toEqual(['loading', 'ready', 'settled']);
        await session.dispose();
    });

    it('keeps a Save current when its view stops being active and refuses it once the source is replaced', async () => {
        const first = createDocumentProxy('first');
        const second = createDocumentProxy('second');
        pdfjsState.getDocument
            .mockReturnValueOnce({
                promise: Promise.resolve(first),
                destroy: vi.fn(),
            })
            .mockReturnValueOnce({
                promise: Promise.resolve(second),
                destroy: vi.fn(),
            });
        const src = ref(new Blob(['first'], {type: 'application/pdf'}));
        const active = ref(true);
        const session = createPdfDocumentSession({src: computed(() => src.value as never)});
        const view = observe(session.attachView({isActive: computed(() => active.value)}));
        await session.loadPublishedSource()?.finished;
        const transaction = usePdfViewerSaveTransaction({pdfDocument: session.pdfDocument});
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
        src.value = new Blob(['second'], {type: 'application/pdf'});
        void admitSource(session, 'reload', src.value);
        await vi.waitFor(() => expect(session.pdfDocument.value).toBe(second));
        await expect(save.assertAnnotationSaveCurrent?.()).rejects.toThrow('PDF document changed after the save frontier was captured');
        await session.dispose();
    });

    it('keeps the PDF.js document until the last view leaves', async () => {
        const document = createDocumentProxy('shared');
        pdfjsState.getDocument.mockReturnValue({
            promise: Promise.resolve(document),
            destroy: vi.fn(),
        });
        const session = createPdfDocumentSession({src: computed(() => new Blob(['pdf'], {type: 'application/pdf'}) as never)});
        const left = session.attachView();
        const right = session.attachView();
        await session.loadPublishedSource()?.finished;

        await left.dispose();
        expect(session.pdfDocument.value).toBe(document);

        await right.dispose();
        expect(session.pdfDocument.value).toBeNull();
        await vi.waitFor(() => expect(document.loadingTask.destroy).toHaveBeenCalledOnce());
    });
    it('presents a new document, not the outgoing one, to a view that mounts while the last view is still leaving', async () => {
        const a = createDocumentProxy('a');
        const b = createDocumentProxy('b');
        pdfjsState.getDocument
            .mockReturnValueOnce({promise: Promise.resolve(a), destroy: vi.fn()})
            .mockReturnValueOnce({promise: Promise.resolve(b), destroy: vi.fn()});
        const source = shallowRef<Blob | null>(new Blob(['a'], {type: 'application/pdf'}));
        const session = createPdfDocumentSession({src: computed(() => source.value as never)});
        const first = session.attachView();
        const firstLeft = Promise.withResolvers<void>();
        first.registerDisposable(() => firstLeft.promise);
        await session.loadPublishedSource()?.finished;
        const leaving = first.dispose();

        try {
            source.value = new Blob(['b'], {type: 'application/pdf'});
            void admitSource(session, 'open', source.value);
            const shown: unknown[] = [];
            session.attachView({emitDocument: (document) => shown.push(document)}).present();
            firstLeft.resolve();
            await leaving;

            await vi.waitFor(() => expect(shown.at(-1)).toBe(b));
            expect(shown).not.toContain(a);
        } finally {
            firstLeft.resolve();
            await session.dispose();
        }
    });
});

describe('PdfDocumentSession residency across views', () => {
    beforeEach(() => {
        vi.clearAllMocks();
        vi.stubGlobal('URL', {
            ...URL,
            createObjectURL: () => 'blob:pdf',
            revokeObjectURL: () => undefined,
        });
    });

    it('reclaims caches when the last active view leaves only after the other views have cancelled their work', async () => {
        const document = createDocumentProxy('shared');
        pdfjsState.getDocument.mockReturnValue({
            promise: Promise.resolve(document),
            destroy: vi.fn(),
        });
        const cancellation = Promise.withResolvers<undefined>();
        const rightActive = ref(true);
        const session = createPdfDocumentSession({src: computed(() => new Blob(['pdf'], {type: 'application/pdf'}) as never)});
        const left = session.attachView();
        const invalidation = vi.fn(() => cancellation.promise);
        session
            .attachView({isActive: computed(() => rightActive.value)})
            .subscribe((transition) => (transition.phase === 'invalidated' ? invalidation() : undefined));
        await session.loadPublishedSource()?.finished;

        rightActive.value = false;
        await vi.waitFor(() => expect(invalidation).toHaveBeenCalledOnce());
        await left.dispose();
        await Promise.resolve();
        expect(document.cleanup).not.toHaveBeenCalled();

        cancellation.resolve(undefined);
        await vi.waitFor(() => expect(document.cleanup).toHaveBeenCalled());
        await session.dispose();
    });

    it('keeps A intact and presents B to no view when a queued adoption is released while ready holds the barrier', async () => {
        const docA = createDocumentProxy('doc-a');
        const docB = createDocumentProxy('doc-b');
        let loadIndex = 0;
        pdfjsState.getDocument.mockImplementation(() => ({
            promise: Promise.resolve(loadIndex++ === 0 ? docA : docB),
            destroy: vi.fn(),
        }));
        const sourceA = new Blob(['a'], {type: 'application/pdf'});
        const sourceB = new Blob(['b'], {type: 'application/pdf'});
        const source = shallowRef<Blob | null>(sourceA);
        const session = createPdfDocumentSession({src: computed(() => source.value as never)});
        const firstShown: unknown[] = [];
        const first = session.attachView({emitDocument: (document) => firstShown.push(document)});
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
            const jobB = createPdfSourceJob('adopt', {src: shallowRef(sourceB as never)});
            session.admit(jobB);

            // A late split view mounting while B is still queued must not enter beginLoad before admission.
            const splitBeforeShown: unknown[] = [];
            const splitBeforePhases: string[] = [];
            const splitBefore = session.attachView({emitDocument: (document) => splitBeforeShown.push(document)});
            splitBefore.subscribe((transition) => {
                splitBeforePhases.push(transition.phase);
            });
            splitBefore.present();
            expect(splitBefore.isViewLoading.value).toBe(false);
            expect(splitBeforePhases).toEqual([]);

            // Close / window close releases queued adoption B before the barrier drains.
            settlePdfSourceJob(jobB, {status: 'released'});
            await expect(jobB.finished).resolves.toEqual({status: 'released'});

            // A late split view mounting after B is released presents intact A, never B.
            const splitAfterShown: unknown[] = [];
            const splitAfter = session.attachView({emitDocument: (document) => splitAfterShown.push(document)});
            splitAfter.present();

            holdReadyA.resolve();
            await loadA;
            await nextTick();
            await new Promise<void>((resolve) => setImmediate(resolve));

            expect(pdfjsState.getDocument).toHaveBeenCalledTimes(1);
            expect(session.document.value).toBe(docA);
            expect(docA.loadingTask.destroy).not.toHaveBeenCalled();
            expect(firstShown).not.toContain(docB);
            expect(firstShown.at(-1)).toBe(docA);
            expect(splitBeforeShown).not.toContain(docB);
            expect(splitBeforeShown.at(-1)).toBe(docA);
            expect(splitBefore.isViewLoading.value).toBe(false);
            expect(splitBeforePhases).toEqual(['loading', 'ready', 'settled']);
            expect(splitAfterShown).not.toContain(docB);
            expect(splitAfterShown.at(-1)).toBe(docA);
        } finally {
            holdReadyA.resolve();
            await session.dispose();
        }
    });

    it('does not invalidate an active view when hide and re-show occur while earlier ready holds the barrier', async () => {
        const docA = createDocumentProxy('doc-a');
        pdfjsState.getDocument.mockReturnValue({
            promise: Promise.resolve(docA),
            destroy: vi.fn(),
        });
        const active = ref(true);
        const session = createPdfDocumentSession({src: computed(() => new Blob(['a'], {type: 'application/pdf'}) as never)});
        const view = session.attachView({isActive: computed(() => active.value)});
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
            await expect(loadA).resolves.toEqual({status: 'presented'});
            await nextTick();
            await new Promise<void>((resolve) => setImmediate(resolve));

            expect(phases).toEqual(['loading', 'ready', 'settled']);
            expect(visiblePageSurvived).toBe(true);
            expect(readyFence).not.toBeNull();
            expect(view.isCurrent(readyFence!)).toBe(true);
            expect(docA.cleanup).not.toHaveBeenCalled();
        } finally {
            holdReadyA.resolve();
            await session.dispose();
        }
    });
});
