import {beforeEach, describe, expect, it, vi} from 'vitest';
import {computed, ref, shallowRef} from 'vue';
import {requireDocumentRef} from '@contracts/documentRef';
import type {TDocumentRef} from '@contracts/documentRef';
import {requireDocumentRevisionToken} from '@contracts/documentRevision';
import {requirePageIndex} from '@contracts/pageNumbers';
import type {
    INativePdfMutationProjection,
    IPdfViewerNativeMaterializationRequest,
    IPdfViewerSaveTransactionDescriptors,
    IPdfViewerSaveTransactionResult,
} from '@app/modules/pdf-viewer/public';
import type {TDocumentOperationKind} from '@app/types/documentOperationKind';
import {AnnotationApplication} from '@app/modules/pdf-viewer/annotations/annotationApplication';
import {asAnnotationId} from '@app/modules/pdf-viewer/engine/annotations/domain/annotationEntity';
import {usePdfViewerSaveTransaction} from '@app/modules/pdf-viewer/runtime/save/usePdfViewerSaveTransaction';
import {createPrintableSourceDataResolver} from '@app/modules/workspace-shell/composables/createPrintableSourceDataResolver';
import {createWorkspaceDocumentController} from '@app/modules/workspace-shell/document-sessions/workspaceDocumentController';
import {TEST_PDF_SAVE_BYTE_ROUTE_DECISION} from '@tests/unit/app/modules/pdf-viewer/runtime/save/testPdfSaveByteRouteDecision';

const PRINT_FRONTIER_REVISION = requireDocumentRevisionToken('print-frontier-revision');
const WORKING_COPY_REF = requireDocumentRef('browser://documents/print-working');
const ORIGINAL_REF = requireDocumentRef('browser://documents/print-original');
const DOCUMENT_REVISION = requireDocumentRevisionToken('print-document-revision');

// The print transaction returns a mutation projection, never bytes. Staging it
// as a clone is what turns the live frontier into printable bytes, so the tests
// stand in for the stage-and-read pair and key the bytes off the clone ref.
const mocks = vi.hoisted(() => ({
    consumeNativePdfMutationProjection: vi.fn(),
    readDocumentBytes: vi.fn(),
    openBrowserPrintableRevision: vi.fn(),
}));

vi.mock('@app/modules/workspace-shell/composables/consumeNativePdfMutationProjection', () => ({
    consumeNativePdfMutationProjection: mocks.consumeNativePdfMutationProjection,
}));

vi.mock('@app/utils/documentBytes', () => ({readDocumentBytes: mocks.readDocumentBytes}));

vi.mock('@app/platform/browser-api/public', () => ({
    openBrowserPrintableRevision: mocks.openBrowserPrintableRevision,
}));

const clonedBytesByRef = new Map<TDocumentRef, Uint8Array>();
const cloneRefsByProjection: TDocumentRef[] = [];
let nextCloneIndex = 0;

const PRINT_PROJECTION: INativePdfMutationProjection = {
    mutations: {updates: []},
    noteTextUpdates: [],
    freeTextNotes: [],
    annotationDeletes: [],
    hasMetadataMutations: false,
    hasShapeMutations: false,
    hasMarkupMutations: false,
    phase: 'persist-native-pdf-mutations',
};

const PRINT_DESCRIPTORS: IPdfViewerSaveTransactionDescriptors = {
    nativeCapabilities: {
        hasNativePdfMutationCapability: true,
        canPersistNativeMetadataMutations: true,
    },
    dirtyState: {
        annotationDirty: true,
        hasAnnotationChanges: true,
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
};
vi.mock('@app/utils/platformDocuments', () => ({
    getDocumentWorkingCopyCapability: () => ({
        cleanupFile: async (path: TDocumentRef) => {
            clonedBytesByRef.delete(path);
        },
        createWorkingCopyFromPath: async (path: TDocumentRef) => {
            const clone = requireDocumentRef('browser://documents/print-unchanged-clone');
            clonedBytesByRef.set(clone, clonedBytesByRef.get(path)!);
            return clone;
        },
    }),
}));

interface IPrintTestViewer {
    runSaveTransaction(request: IPdfViewerNativeMaterializationRequest): Promise<IPdfViewerSaveTransactionResult>;
}

function createTransactionResult(
    finalBytes: Uint8Array,
    callbacks: Partial<IPdfViewerSaveTransactionResult> = {},
): IPdfViewerSaveTransactionResult {
    nextCloneIndex += 1;
    const cloneRef = requireDocumentRef(`browser://documents/print-clone-${String(nextCloneIndex)}`);
    clonedBytesByRef.set(cloneRef, finalBytes);
    cloneRefsByProjection.push(cloneRef);
    return {
        source: 'native-mutation-projection',
        nativeMutationProjection: PRINT_PROJECTION,
        fallbackDecision: TEST_PDF_SAVE_BYTE_ROUTE_DECISION,
        annotationSavePlan: TEST_PDF_SAVE_BYTE_ROUTE_DECISION.annotationPlan,
        ...callbacks,
    };
}

async function flushPendingWork() {
    for (let tick = 0; tick < 8; tick += 1) {
        await Promise.resolve();
    }
}

function createResolverHarness(
    options: {
        dirty?: boolean;
        pdfData?: Uint8Array | null;
        sourceBytes?: Uint8Array | null;
        viewer?: IPrintTestViewer | null;
        runWithDocumentOperationLease?: <T>(kind: TDocumentOperationKind, operation: () => Promise<T>) => Promise<T>;
    } = {},
) {
    const hasPendingUnsavedChanges = ref(options.dirty ?? true);
    const pdfData = shallowRef<Uint8Array | null>(options.pdfData ?? null);
    const pdfViewerRef = shallowRef<IPrintTestViewer | null>(options.viewer ?? null);
    const getSourcePdfData = vi.fn(async () => options.sourceBytes ?? Uint8Array.of(4, 4));
    const serializePdfForSave = vi.fn(async (data: Uint8Array) => data);
    const {getPrintableSourceData, createPrintableSourcePath, createPrintableSourceBlob} = createPrintableSourceDataResolver({
        hasPendingUnsavedChanges,
        pdfViewerRef,
        workingCopyPath: shallowRef(WORKING_COPY_REF),
        originalPath: shallowRef(ORIGINAL_REF),
        documentRevisionToken: shallowRef(DOCUMENT_REVISION),
        save: {
            getSourcePdfData: async () => pdfData.value ?? (await getSourcePdfData()),
            getNativeSaveTransactionOptions: () => ({
                ...PRINT_DESCRIPTORS,
                forceWriterSave: false,
            }),
        },
        ...(options.runWithDocumentOperationLease ? {runWithDocumentOperationLease: options.runWithDocumentOperationLease} : {}),
    });

    return {
        getPrintableSourceData,
        createPrintableSourcePath,
        createPrintableSourceBlob,
        hasPendingUnsavedChanges,
        pdfViewerRef,
        getSourcePdfData,
        serializePdfForSave,
    };
}

describe('createPrintableSourceDataResolver', () => {
    beforeEach(() => {
        clonedBytesByRef.clear();
        cloneRefsByProjection.length = 0;
        nextCloneIndex = 0;
        mocks.consumeNativePdfMutationProjection.mockReset();
        mocks.readDocumentBytes.mockReset();
        mocks.openBrowserPrintableRevision.mockReset();
        mocks.consumeNativePdfMutationProjection.mockImplementation(async () => cloneRefsByProjection.shift() ?? null);
        mocks.readDocumentBytes.mockImplementation(async (ref: TDocumentRef) => clonedBytesByRef.get(ref) ?? null);
        mocks.openBrowserPrintableRevision.mockImplementation(async (ref: TDocumentRef) => {
            const bytes = clonedBytesByRef.get(ref);
            if (!bytes) {
                throw new Error(`Missing browser revision for ${ref}`);
            }
            const snapshot = bytes.slice();
            return {
                blob: new Blob([snapshot], {type: 'application/pdf'}),
                assertCurrent: async () => {
                    if (clonedBytesByRef.get(ref) !== bytes) {
                        throw new Error('Stale revision');
                    }
                },
            };
        });
    });

    it('does not expose loaded source bytes as serialized output without a writer', async () => {
        const sourceBytes = Uint8Array.of(1, 2, 3);
        const getSourcePdfData = vi.fn(async () => sourceBytes);
        const {runSaveTransaction} = usePdfViewerSaveTransaction({});

        const result = await runSaveTransaction({
            mode: 'snapshot',
            ...PRINT_DESCRIPTORS,
            nativeCapabilities: {
                hasNativePdfMutationCapability: false,
                canPersistNativeMetadataMutations: false,
            },
            source: {getSourcePdfData},
        });

        expect(result.source).toBe('native-required-failure');
        expect(result.nativeRequiredFailure?.code).toBe('native-save-required');
        expect(result.nativeMutationProjection).toBeNull();
        expect(getSourcePdfData).not.toHaveBeenCalled();
    });

    it('prints the clean document bytes', async () => {
        const harness = createResolverHarness({
            dirty: false,
            pdfData: Uint8Array.of(7, 7, 7),
        });

        await expect(harness.getPrintableSourceData()).resolves.toEqual(Uint8Array.of(7, 7, 7));
    });

    it('reads the source when a clean document has no loaded bytes', async () => {
        const harness = createResolverHarness({
            dirty: false,
            pdfData: null,
            sourceBytes: Uint8Array.of(5, 5),
        });

        await expect(harness.getPrintableSourceData()).resolves.toEqual(Uint8Array.of(5, 5));
    });

    it('retains a detached path until print releases it, without holding the document lease or clearing dirty work', async () => {
        const controller = createWorkspaceDocumentController({tabId: 'tab-print-path'});
        const originalBytes = Uint8Array.of(4, 4);
        const printedBytes = Uint8Array.of(9, 8, 7);
        clonedBytesByRef.set(WORKING_COPY_REF, originalBytes);
        const harness = createResolverHarness({
            viewer: {runSaveTransaction: async () => createTransactionResult(printedBytes)},
            runWithDocumentOperationLease: controller.operationLease.runExclusive,
        });

        const snapshot = await harness.createPrintableSourcePath();
        expect(snapshot).not.toBeNull();
        expect(snapshot?.path).not.toBe(WORKING_COPY_REF);
        expect(clonedBytesByRef.get(snapshot!.path)).toEqual(printedBytes);
        expect(clonedBytesByRef.get(WORKING_COPY_REF)).toEqual(originalBytes);
        expect(harness.hasPendingUnsavedChanges.value).toBe(true);
        expect(controller.operationLease.isBusy.value).toBe(false);
        await snapshot!.dispose();
        expect(clonedBytesByRef.has(snapshot!.path)).toBe(false);
        expect(clonedBytesByRef.get(WORKING_COPY_REF)).toEqual(originalBytes);
    });

    it('releases the detached path when cancellation arrives during materialization', async () => {
        const abortController = new AbortController();
        const harness = createResolverHarness({
            viewer: {
                runSaveTransaction: async () => {
                    abortController.abort();
                    return createTransactionResult(Uint8Array.of(9));
                },
            },
        });

        await expect(harness.createPrintableSourcePath({signal: abortController.signal})).resolves.toBeNull();
        expect(clonedBytesByRef.size).toBe(0);
        expect(harness.hasPendingUnsavedChanges.value).toBe(true);
    });

    it('clones a verified unchanged working copy even when there is no mutation projection', async () => {
        const originalBytes = Uint8Array.of(6, 5);
        clonedBytesByRef.set(WORKING_COPY_REF, originalBytes);
        const harness = createResolverHarness({
            viewer: {
                runSaveTransaction: async () => ({
                    ...createTransactionResult(Uint8Array.of(0)),
                    nativeMutationProjection: null,
                    verifiedUnchangedWorkingCopy: true,
                }),
            },
        });

        const snapshot = await harness.createPrintableSourcePath();
        expect(snapshot?.path).not.toBe(WORKING_COPY_REF);
        expect(clonedBytesByRef.get(snapshot!.path)).toEqual(originalBytes);
        clonedBytesByRef.set(WORKING_COPY_REF, Uint8Array.of(1));
        expect(clonedBytesByRef.get(snapshot!.path)).toEqual(originalBytes);
        await snapshot!.dispose();
        expect(clonedBytesByRef.has(snapshot!.path)).toBe(false);
    });

    it('materializes a dirty document under the document operation lease without acknowledging the frontier', async () => {
        const leaseKinds: TDocumentOperationKind[] = [];
        const commitAnnotationSave = vi.fn();
        const runSaveTransaction = vi.fn(async () => createTransactionResult(Uint8Array.of(3, 2, 1), {commitAnnotationSave}));
        const harness = createResolverHarness({
            dirty: true,
            viewer: {runSaveTransaction},
            runWithDocumentOperationLease: async (kind, operation) => {
                leaseKinds.push(kind);
                return operation();
            },
        });

        await expect(harness.getPrintableSourceData()).resolves.toEqual(Uint8Array.of(3, 2, 1));

        expect(leaseKinds).toEqual(['print-materialize']);
        expect(commitAnnotationSave).not.toHaveBeenCalled();
        expect(harness.hasPendingUnsavedChanges.value).toBe(true);
    });

    it('refuses dirty output when native materialization fails instead of printing saved bytes', async () => {
        const harness = createResolverHarness({
            pdfData: Uint8Array.of(1, 2, 3),
            viewer: {
                runSaveTransaction: async () => ({
                    source: 'native-required-failure',
                    nativeMutationProjection: null,
                    nativeRequiredFailure: {
                        code: 'native-save-required',
                        phase: 'pre-write',
                        reason: 'native-error',
                        detail: 'Mutation validation failed',
                    },
                    fallbackDecision: TEST_PDF_SAVE_BYTE_ROUTE_DECISION,
                    annotationSavePlan: TEST_PDF_SAVE_BYTE_ROUTE_DECISION.annotationPlan,
                }),
            },
        });
        await expect(harness.getPrintableSourceData()).rejects.toThrow('Mutation validation failed');
        expect(harness.hasPendingUnsavedChanges.value).toBe(true);
    });

    it('releases detached output after reading it and preserves dirty work', async () => {
        const harness = createResolverHarness({viewer: {runSaveTransaction: async () => createTransactionResult(Uint8Array.of(7, 8))}});
        await expect(harness.getPrintableSourceData()).resolves.toEqual(Uint8Array.of(7, 8));
        expect(clonedBytesByRef.size).toBe(0);
        expect(harness.hasPendingUnsavedChanges.value).toBe(true);
    });

    it('holds the print transaction until an in-flight save acknowledges its own frontier', async () => {
        const controller = createWorkspaceDocumentController({tabId: 'tab-print'});
        const events: string[] = [];
        const saveAcknowledged = Promise.withResolvers<undefined>();
        const runSaveTransaction = vi.fn(async () => {
            events.push('print-transaction-start');
            return createTransactionResult(Uint8Array.of(9));
        });
        const harness = createResolverHarness({
            dirty: true,
            viewer: {runSaveTransaction},
            runWithDocumentOperationLease: controller.operationLease.runExclusive,
        });

        const save = controller.operationLease.runExclusive('save', async () => {
            events.push('save-transaction-start');
            await saveAcknowledged.promise;
            events.push('save-acknowledged');
        });
        const print = harness.getPrintableSourceData();

        await flushPendingWork();
        expect(runSaveTransaction).not.toHaveBeenCalled();
        expect(controller.operationLease.isBusy.value).toBe(true);

        saveAcknowledged.resolve(undefined);
        await save;
        await expect(print).resolves.toEqual(Uint8Array.of(9));

        expect(events).toEqual(['save-transaction-start', 'save-acknowledged', 'print-transaction-start']);
        expect(controller.operationLease.isBusy.value).toBe(false);
    });

    it('blocks a queued page mutation until the print materialization finishes', async () => {
        const controller = createWorkspaceDocumentController({tabId: 'tab-print'});
        const events: string[] = [];
        const printMaterialized = Promise.withResolvers<undefined>();
        const runSaveTransaction = vi.fn(async () => {
            events.push('print-transaction-start');
            await printMaterialized.promise;
            events.push('print-transaction-end');
            return createTransactionResult(Uint8Array.of(6));
        });
        const harness = createResolverHarness({
            dirty: true,
            viewer: {runSaveTransaction},
            runWithDocumentOperationLease: controller.operationLease.runExclusive,
        });

        const print = harness.getPrintableSourceData();
        await flushPendingWork();
        const pageMutation = controller.operationLease.runExclusive('page-operation', async () => {
            events.push('page-mutation');
        });

        await flushPendingWork();
        expect(events).toEqual(['print-transaction-start']);
        // The close and document-switch gates poll this flag, so a print that
        // holds the lease also holds off teardown.
        expect(controller.operationLease.isBusy.value).toBe(true);

        printMaterialized.resolve(undefined);
        await expect(print).resolves.toEqual(Uint8Array.of(6));
        await pageMutation;

        expect(events).toEqual(['print-transaction-start', 'print-transaction-end', 'page-mutation']);
    });

    it('skips a redundant materialization when a queued save already cleaned the document', async () => {
        const controller = createWorkspaceDocumentController({tabId: 'tab-print'});
        const saveCompleted = Promise.withResolvers<undefined>();
        const runSaveTransaction = vi.fn(async () => createTransactionResult(Uint8Array.of(1)));
        const harness = createResolverHarness({
            dirty: true,
            sourceBytes: Uint8Array.of(8, 8),
            viewer: {runSaveTransaction},
            runWithDocumentOperationLease: controller.operationLease.runExclusive,
        });

        const save = controller.operationLease.runExclusive('save', async () => {
            await saveCompleted.promise;
            harness.hasPendingUnsavedChanges.value = false;
        });
        const print = harness.getPrintableSourceData();

        await flushPendingWork();
        saveCompleted.resolve(undefined);
        await save;

        await expect(print).resolves.toEqual(Uint8Array.of(8, 8));
    });

    it('does not print persisted bytes when the viewer is gone by the time the lease is granted', async () => {
        const controller = createWorkspaceDocumentController({tabId: 'tab-print'});
        const closed = Promise.withResolvers<undefined>();
        const runSaveTransaction = vi.fn(async () => createTransactionResult(Uint8Array.of(1)));
        const harness = createResolverHarness({
            dirty: true,
            sourceBytes: Uint8Array.of(2, 2),
            viewer: {runSaveTransaction},
            runWithDocumentOperationLease: controller.operationLease.runExclusive,
        });

        const teardown = controller.operationLease.runExclusive('page-operation', async () => {
            await closed.promise;
            harness.pdfViewerRef.value = null;
        });
        const print = harness.getPrintableSourceData();

        await flushPendingWork();
        closed.resolve(undefined);
        await teardown;

        await expect(print).resolves.toBeNull();
        expect(runSaveTransaction).not.toHaveBeenCalled();
    });

    it('never starts a transaction when the print was canceled before it asked for the lease', async () => {
        const controller = createWorkspaceDocumentController({tabId: 'tab-print'});
        const runSaveTransaction = vi.fn(async () => createTransactionResult(Uint8Array.of(1)));
        const harness = createResolverHarness({
            dirty: true,
            viewer: {runSaveTransaction},
            runWithDocumentOperationLease: controller.operationLease.runExclusive,
        });
        const abortController = new AbortController();
        abortController.abort();

        await expect(harness.getPrintableSourceData({signal: abortController.signal})).resolves.toBeNull();

        expect(runSaveTransaction).not.toHaveBeenCalled();
        expect(controller.operationLease.isBusy.value).toBe(false);
    });

    it('drops a queued print materialization when the print is canceled while waiting for the lease', async () => {
        const controller = createWorkspaceDocumentController({tabId: 'tab-print'});
        const saveCompleted = Promise.withResolvers<undefined>();
        const runSaveTransaction = vi.fn(async () => createTransactionResult(Uint8Array.of(1)));
        const harness = createResolverHarness({
            dirty: true,
            viewer: {runSaveTransaction},
            runWithDocumentOperationLease: controller.operationLease.runExclusive,
        });
        const abortController = new AbortController();

        const save = controller.operationLease.runExclusive('save', async () => {
            await saveCompleted.promise;
        });
        const print = harness.getPrintableSourceData({signal: abortController.signal});

        await flushPendingWork();
        abortController.abort();
        saveCompleted.resolve(undefined);
        await save;

        await expect(print).resolves.toBeNull();
        expect(runSaveTransaction).not.toHaveBeenCalled();
        expect(controller.operationLease.isBusy.value).toBe(false);
    });

    it('releases the lease when the print transaction fails and keeps the failure visible to the caller', async () => {
        const controller = createWorkspaceDocumentController({tabId: 'tab-print'});
        const transactionError = new Error('Print materialization failed');
        const runSaveTransaction = vi.fn(async () => {
            throw transactionError;
        });
        const harness = createResolverHarness({
            dirty: true,
            sourceBytes: Uint8Array.of(4),
            viewer: {runSaveTransaction},
            runWithDocumentOperationLease: controller.operationLease.runExclusive,
        });

        await expect(harness.getPrintableSourceData()).rejects.toThrow('Print materialization failed');

        expect(controller.operationLease.isBusy.value).toBe(false);
        await expect(controller.operationLease.runExclusive('save', async () => 'save-ran')).resolves.toBe('save-ran');
    });

    it('runs one serialized transaction per repeated print', async () => {
        const controller = createWorkspaceDocumentController({tabId: 'tab-print'});
        const events: string[] = [];
        let printIndex = 0;
        const runSaveTransaction = vi.fn(async () => {
            printIndex += 1;
            const index = printIndex;
            events.push(`start-${index}`);
            await Promise.resolve();
            events.push(`end-${index}`);
            return createTransactionResult(Uint8Array.of(index));
        });
        const harness = createResolverHarness({
            dirty: true,
            viewer: {runSaveTransaction},
            runWithDocumentOperationLease: controller.operationLease.runExclusive,
        });

        const first = harness.getPrintableSourceData();
        const second = harness.getPrintableSourceData();

        await expect(first).resolves.toEqual(Uint8Array.of(1));
        await expect(second).resolves.toEqual(Uint8Array.of(2));
        expect(events).toEqual(['start-1', 'end-1', 'start-2', 'end-2']);
        expect(controller.operationLease.isBusy.value).toBe(false);
    });
    // Issue #93 acceptance check 2: two real save transactions, one real
    // annotation frontier. Without the lease the print transaction captured a
    // second frontier while the save was still in flight, and both frontiers
    // passed `assertAnnotationSaveCurrent` across the single acknowledgement,
    // because the CAS baseline hashes `{id, revision, deleted, pageIndex}` and
    // `acknowledgeSave` only advances `persistedRevision`.
    it('opens the print frontier only after the in-flight save acknowledges, and materializes the acknowledged source', async () => {
        const controller = createWorkspaceDocumentController({tabId: 'tab-print'});
        const application = new AnnotationApplication('print-frontier-document');
        const note = application.store.createNote({
            kind: 'note',
            identity: {id: asAnnotationId('print-frontier-note')},
            pageIndex: requirePageIndex(0),
            revision: 0,
            persistedRevision: -1,
            deleted: false,
            createdAt: null,
            modifiedAt: null,
            author: null,
            contents: 'unsaved note the print must not race',
            position: {
                left: 0.1,
                top: 0.2,
                width: 0.01,
                height: 0.01,
            },
            color: '#ffcc00',
            open: false,
        });
        const unsavedSourceBytes = Uint8Array.of(1, 1, 1);
        const savedSourceBytes = Uint8Array.of(2, 2, 2);
        const documentBytes = shallowRef(unsavedSourceBytes);
        const events: string[] = [];
        const materializedPersistedRevisions: number[] = [];
        const {runSaveTransaction} = usePdfViewerSaveTransaction({
            annotationApplication: shallowRef(application),
            documentRevisionToken: computed(() => PRINT_FRONTIER_REVISION),
        });
        const runTransaction = vi.fn(async (request: IPdfViewerNativeMaterializationRequest) => {
            events.push(`transaction-start:${request.mode}`);
            const result = await runSaveTransaction(request);
            events.push(`transaction-settled:${request.mode}`);
            return result;
        });
        // Working bytes may still be dirty after their annotation frontier
        // was acknowledged by an in-place page mutation.
        const workingBytesDirty = ref(true);
        const {getPrintableSourceData} = createPrintableSourceDataResolver({
            hasPendingUnsavedChanges: computed(() => application.store.hasChangesSinceSavedBaseline() || workingBytesDirty.value),
            pdfViewerRef: shallowRef<IPrintTestViewer | null>({runSaveTransaction: runTransaction}),
            workingCopyPath: shallowRef(WORKING_COPY_REF),
            originalPath: shallowRef(ORIGINAL_REF),
            documentRevisionToken: shallowRef(DOCUMENT_REVISION),
            save: {
                getSourcePdfData: async () => documentBytes.value,
                getNativeSaveTransactionOptions: () => ({
                    ...PRINT_DESCRIPTORS,
                    dirtyState: {
                        annotationDirty: application.store.hasChangesSinceSavedBaseline(),
                        hasAnnotationChanges: application.store.hasChangesSinceSavedBaseline(),
                        shapeStateDirty: false,
                    },
                    forceWriterSave: false,
                }),
            },
            runWithDocumentOperationLease: controller.operationLease.runExclusive,
        });

        const saveFrontierCaptured = Promise.withResolvers<undefined>();
        const durableWriteCompleted = Promise.withResolvers<undefined>();
        let openTransactionsAtAcknowledgement = 0;
        const save = controller.operationLease.runExclusive('save', async () => {
            const saveTransaction = await runTransaction({
                mode: 'persist',
                saveFlowMode: 'save',
                ...PRINT_DESCRIPTORS,
            });
            saveFrontierCaptured.resolve(undefined);
            await durableWriteCompleted.promise;
            documentBytes.value = savedSourceBytes;
            clonedBytesByRef.set(WORKING_COPY_REF, savedSourceBytes);
            await saveTransaction.assertAnnotationSaveCurrent?.();
            openTransactionsAtAcknowledgement = runTransaction.mock.calls.length;
            saveTransaction.commitAnnotationSave?.();
            events.push('save-acknowledged');
        });
        const print = getPrintableSourceData();

        // The save now holds an open frontier; flushing gives an unleased print
        // every chance to open a second one before the acknowledgement.
        await saveFrontierCaptured.promise;
        await flushPendingWork();
        expect(events).toEqual(['transaction-start:persist', 'transaction-settled:persist']);
        expect(materializedPersistedRevisions).toEqual([]);
        expect(application.store.get(note.identity.id)).toMatchObject({persistedRevision: -1});

        durableWriteCompleted.resolve(undefined);
        await save;
        await expect(print).resolves.toEqual(savedSourceBytes);

        // Exactly one frontier was open while the save acknowledged.
        expect(openTransactionsAtAcknowledgement).toBe(1);
        expect(events).toEqual([
            'transaction-start:persist',
            'transaction-settled:persist',
            'save-acknowledged',
            'transaction-start:print',
            'transaction-settled:print',
        ]);
        // The print materialized the acknowledged frontier and the post-ack
        // source bytes, not the pre-acknowledgement snapshot the save owned.
        expect(materializedPersistedRevisions).toEqual([]);
        expect(application.store.get(note.identity.id)).toMatchObject({persistedRevision: 0});
        expect(application.store.hasChangesSinceSavedBaseline()).toBe(false);

        expect(runTransaction).toHaveBeenCalledTimes(2);
        expect(runTransaction.mock.calls[1]?.[0]).toMatchObject({
            mode: 'print',
            forceWriterSave: false,
        });
        // The print owns a post-acknowledgement frontier of its own.
        const printTransaction = await runTransaction.mock.results[1]?.value;
        await expect(printTransaction?.assertAnnotationSaveCurrent?.()).resolves.toBeUndefined();
        expect(controller.operationLease.isBusy.value).toBe(false);
    });

    it('keeps a dirty detached snapshot Blob alive until disposed and cleans it up on cancellation without publishing to the source', async () => {
        const controller = createWorkspaceDocumentController({tabId: 'tab-dirty-blob'});
        const originalBytes = Uint8Array.of(1, 2, 3);
        const dirtyBytes = Uint8Array.of(9, 8, 7, 6);
        clonedBytesByRef.set(WORKING_COPY_REF, originalBytes);
        const commitAnnotationSave = vi.fn();
        const harness = createResolverHarness({
            dirty: true,
            viewer: {
                runSaveTransaction: async () => createTransactionResult(dirtyBytes, {commitAnnotationSave}),
            },
            runWithDocumentOperationLease: controller.operationLease.runExclusive,
        });

        const sourceBlob = await harness.createPrintableSourceBlob();
        expect(sourceBlob).not.toBeNull();
        expect(new Uint8Array(await sourceBlob!.blob.arrayBuffer())).toEqual(dirtyBytes);
        expect(clonedBytesByRef.get(WORKING_COPY_REF)).toEqual(originalBytes);
        expect(clonedBytesByRef.size).toBe(2);
        expect(commitAnnotationSave).not.toHaveBeenCalled();
        expect(harness.hasPendingUnsavedChanges.value).toBe(true);
        expect(controller.operationLease.isBusy.value).toBe(false);

        await sourceBlob!.dispose();
        expect(clonedBytesByRef.size).toBe(1);
        expect(clonedBytesByRef.get(WORKING_COPY_REF)).toEqual(originalBytes);

        // Cancellation during dirty Blob materialization disposes the detached clone immediately.
        const abortController = new AbortController();
        const canceledHarness = createResolverHarness({
            dirty: true,
            viewer: {
                runSaveTransaction: async () => {
                    abortController.abort();
                    return createTransactionResult(Uint8Array.of(5, 5));
                },
            },
        });
        await expect(canceledHarness.createPrintableSourceBlob({signal: abortController.signal})).resolves.toBeNull();
        expect(clonedBytesByRef.size).toBe(1);
        expect(clonedBytesByRef.get(WORKING_COPY_REF)).toEqual(originalBytes);
        expect(canceledHarness.hasPendingUnsavedChanges.value).toBe(true);
    });

    it('disposes the detached dirty snapshot Blob if opening its browser revision fails', async () => {
        const originalBytes = Uint8Array.of(1, 2);
        clonedBytesByRef.set(WORKING_COPY_REF, originalBytes);
        mocks.openBrowserPrintableRevision.mockRejectedValueOnce(new Error('Revision replaced'));
        const harness = createResolverHarness({
            dirty: true,
            viewer: {
                runSaveTransaction: async () => createTransactionResult(Uint8Array.of(7, 8)),
            },
        });

        await expect(harness.createPrintableSourceBlob()).rejects.toThrow('Revision replaced');
        expect(clonedBytesByRef.size).toBe(1);
        expect(clonedBytesByRef.get(WORKING_COPY_REF)).toEqual(originalBytes);
        expect(harness.hasPendingUnsavedChanges.value).toBe(true);
    });

    it('cancels a clean-source print handoff if a new unsaved annotation arrives before handoff', async () => {
        clonedBytesByRef.set(WORKING_COPY_REF, Uint8Array.of(1, 2, 3));
        const harness = createResolverHarness({dirty: false});
        const sourceBlob = await harness.createPrintableSourceBlob();
        expect(sourceBlob).not.toBeNull();
        await expect(sourceBlob!.assertCurrent?.()).resolves.toBeUndefined();

        harness.hasPendingUnsavedChanges.value = true;
        await expect(sourceBlob!.assertCurrent?.()).rejects.toMatchObject({name: 'AbortError'});
    });
});
