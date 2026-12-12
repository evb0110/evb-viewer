import { beforeEach, describe, expect, it, vi } from 'vitest';
import { computed, ref } from 'vue';
import { requireDocumentRef } from '@contracts/documentRef';
import type { IFailureReceipt } from '@contracts/diagnostics/failureReceipt';
import { SerializableError } from '@contracts/serializableError';
import { requireEpochMs } from '@contracts/timestamps';
import { createWorkspaceDocumentController } from '@app/modules/workspace-shell/document-sessions/workspaceDocumentController';
import { createPdfSourceJob } from '@app/modules/pdf-viewer/runtime/sessions/pdfDocumentSessionSlot';
import type { IWorkspaceViewerLifecycleHooks } from '@app/modules/workspace-shell/viewers/workspaceViewerAdapterTypes';

const mocks = vi.hoisted(() => ({
    convertToPdf: vi.fn(),
    openDjvuFile: vi.fn(),
    openFileDirect: vi.fn(),
    ensurePdfProjectionForAction: vi.fn(),
    cancelActiveJobs: vi.fn(),
    supersedePendingOpen: vi.fn(),
    releaseActiveSource: vi.fn(),
    closeFile: vi.fn(),
}));

const state = vi.hoisted(() => ({
    originalPath: { value: null as string | null },
    pdfError: { value: null as string | null },
    pdfFailurePresentation: { value: null as unknown },
    pendingDjvu: { value: null as string | null },
    workingCopyPath: { value: null as string | null },
}));

const djvuState = {
    sourcePath: ref<string | null>(null),
    isDjvuMode: ref(false),
};

vi.mock('@app/modules/workspace-shell/composables/usePdfFile', () => ({
    usePdfFile: () => ({
        pdfSrc: ref(null),
        pdfReloadSrc: ref(null),
        pdfData: ref(null),
        pdfRasterDisplayProfile: ref(null),
        workingCopyPath: state.workingCopyPath,
        openedWorkingCopyPath: ref(null),
        originalPath: state.originalPath,
        documentRevisionInfo: ref(null),
        documentRevisionToken: ref(null),
        fileName: ref(null),
        isDirty: ref(false),
        requiresSaveAsOnFirstSave: ref(false),
        recoveryDirtyBaseline: ref(false),
        wasEncrypted: ref(false),
        pdfConformanceProfile: ref(null),
        lastSaveMode: ref(null),
        error: state.pdfError,
        failurePresentation: state.pdfFailurePresentation,
        isElectron: ref(true),
        pendingDjvu: state.pendingDjvu,
        publishPdfSource: vi.fn(),
        notifyPdfInitialVisualReady: vi.fn(),
        pickFileToOpen: vi.fn(),
        openFile: vi.fn(),
        openFileDirect: mocks.openFileDirect,
        openFileDirectBatch: vi.fn(),
        ensureHistoryBaselineForMutation: vi.fn(),
        reloadWorkingCopyRevision: vi.fn(),
        reloadWorkingCopyIntoHistory: vi.fn(),
        mapHistoryPage: vi.fn(),
        closeFile: mocks.closeFile,
        repairWorkingCopy: vi.fn(),
        optimizeWorkingCopy: vi.fn(),
        optimizeWorkingCopyAsCopy: vi.fn(),
        saveWorkingCopy: vi.fn(),
        trySavePdfNativeMutations: vi.fn(),
        saveWorkingCopyAs: vi.fn(),
        markDirty: vi.fn(),
        setWorkspaceCommandSink: vi.fn(),
        resetForClose: vi.fn(),
    }),
}));

vi.mock('@app/composables/useDjvu', () => ({
    useDjvu: () => ({
        source: computed(() => ({
            isDjvuMode: djvuState.isDjvuMode.value,
            sourcePath: djvuState.sourcePath.value,
            openingPath: null,
            sourceError: null,
            sourceSizeBytes: null,
        })),
        conversionState: computed(() => ({
            isConverting: false,
            phase: null,
            percent: 0,
        })),
        openDjvuFile: mocks.openDjvuFile,
        convertToPdf: mocks.convertToPdf,
        ensurePdfProjectionForAction: mocks.ensurePdfProjectionForAction,
        cancelActiveJobs: mocks.cancelActiveJobs,
        supersedePendingOpen: mocks.supersedePendingOpen,
        releaseActiveSource: mocks.releaseActiveSource,
    }),
}));

vi.mock('@app/composables/useRecentFiles', () => ({
    useRecentFiles: () => ({
        recentFiles: ref([]),
        loadRecentFiles: vi.fn(),
        removeRecentFile: vi.fn(),
        clearRecentFiles: vi.fn(),
    }),
}));

const { useWorkspaceFileLifecycleController } =
    await import('@app/modules/workspace-shell/composables/useWorkspaceFileLifecycleController');

function createController(hooks?: () => IWorkspaceViewerLifecycleHooks[]) {
    const document = createWorkspaceDocumentController({ tabId: 'tab-1' });
    return Object.assign(
        useWorkspaceFileLifecycleController({
            ...(hooks ? { createViewerLifecycleHooks: hooks } : {}),
            runDocumentOpen: async (_request, run) => (await run()).status === 'opened',
            document,
            admitPdfSource: (intent) => createPdfSourceJob(intent, {}),
            resetDocumentPresentation: vi.fn(),
        }),
        { document },
    );
}

function createDeferred() {
    let resolve!: () => void;
    const promise = new Promise<void>((promiseResolve) => {
        resolve = promiseResolve;
    });
    return {
        promise,
        resolve,
    };
}

describe('useWorkspaceFileLifecycleController', () => {
    beforeEach(() => {
        vi.clearAllMocks();
        djvuState.sourcePath.value = null;
        djvuState.isDjvuMode.value = false;
        state.originalPath.value = null;
        state.pdfError.value = null;
        state.pdfFailurePresentation.value = null;
        state.pendingDjvu.value = null;
        state.workingCopyPath.value = null;
        mocks.ensurePdfProjectionForAction.mockResolvedValue(true);
        mocks.cancelActiveJobs.mockResolvedValue(false);
        mocks.releaseActiveSource.mockImplementation(() => {
            if (!djvuState.isDjvuMode.value) {
                return false;
            }
            djvuState.sourcePath.value = null;
            djvuState.isDjvuMode.value = false;
            return true;
        });
    });

    it('keeps the lifecycle transaction pending until its DjVu source is activated exactly once', async () => {
        const path = requireDocumentRef('/docs/scan.djvu');
        const activation = createDeferred();
        state.workingCopyPath.value = '/tmp/previous.pdf';
        mocks.openFileDirect.mockImplementation(async () => {
            state.pendingDjvu.value = path;
            return {
                status: 'prepared',
                result: {
                    kind: 'djvu',
                    originalPath: path,
                },
            };
        });
        mocks.openDjvuFile.mockImplementation(async () => {
            await activation.promise;
            djvuState.isDjvuMode.value = true;
            djvuState.sourcePath.value = path;
            return true;
        });

        const controller = createController();
        let settled = false;
        const openPromise = controller.openFileDirectWithViewerLifecycle(path).finally(() => {
            settled = true;
        });
        await Promise.resolve();
        await Promise.resolve();

        expect(settled).toBe(false);
        expect(state.pendingDjvu.value).toBeNull();
        expect(mocks.openDjvuFile).toHaveBeenCalledTimes(1);

        activation.resolve();
        await expect(openPromise).resolves.toMatchObject({ status: 'opened' });
        expect(settled).toBe(true);
        expect(mocks.openDjvuFile).toHaveBeenCalledTimes(1);
        expect(mocks.releaseActiveSource).not.toHaveBeenCalled();
    });

    it("explains a damaged DjVu in the user's words and keeps the native cause for Copy details", async () => {
        const path = requireDocumentRef('/docs/corrupt.djvu');
        const nativeCause = 'djvused failed with exit code 10. *** (DjVuDocEditor.cpp:178) file://localhost/docs/corrupt.djvu';
        const receipt: IFailureReceipt = {
            code: 'MAIN_DJVU_VIEWING_FAILED',
            eventId: 'e'.repeat(32),
            occurredAt: requireEpochMs(1),
            severity: 'error',
        };
        mocks.openFileDirect.mockImplementation(async () => {
            state.pendingDjvu.value = path;
            return {
                status: 'prepared',
                result: {
                    kind: 'djvu',
                    originalPath: path,
                },
            };
        });
        mocks.openDjvuFile.mockRejectedValue(
            Object.assign(
                new SerializableError({
                    code: 'invalid-djvu',
                    message: nativeCause,
                }),
                { failure: receipt },
            ),
        );

        const outcome = await createController().openFileDirectWithViewerLifecycle(path);

        expect(outcome).toEqual({
            status: 'failed',
            error: 'errors.file.invalidDjvu',
        });
        expect(state.pdfError.value).toBe('errors.file.invalidDjvu');
        expect(state.pdfFailurePresentation.value).toMatchObject({
            failure: receipt,
            description: 'errors.file.invalidDjvu',
            technicalDetails: nativeCause,
        });
    });

    it('reports a superseded DjVu activation as stale even when the path matches newer state', async () => {
        const path = requireDocumentRef('/docs/same.djvu');
        mocks.openFileDirect.mockImplementation(async () => {
            state.pendingDjvu.value = path;
            return {
                status: 'prepared',
                result: {
                    kind: 'djvu',
                    originalPath: path,
                },
            };
        });
        mocks.openDjvuFile.mockImplementation(async () => {
            djvuState.isDjvuMode.value = true;
            djvuState.sourcePath.value = path;
            return false;
        });

        const controller = createController();

        await expect(controller.openFileDirectWithViewerLifecycle(path)).resolves.toMatchObject({ status: 'stale' });
    });

    it('does not let a delayed close clear a newer activation of the same DjVu path', async () => {
        const path = requireDocumentRef('/docs/same.djvu');
        const cancelGate = createDeferred();
        djvuState.sourcePath.value = path;
        djvuState.isDjvuMode.value = true;
        mocks.cancelActiveJobs.mockImplementationOnce(async () => {
            await cancelGate.promise;
            return true;
        });

        const controller = createController();
        const closing = controller.closeFileWithViewerLifecycle();
        await vi.waitFor(() => expect(mocks.cancelActiveJobs).toHaveBeenCalledOnce());

        mocks.openFileDirect.mockImplementation(async () => {
            state.pendingDjvu.value = path;
            return {
                status: 'prepared',
                result: {
                    kind: 'djvu',
                    originalPath: path,
                },
            };
        });
        // The activation commits the reopened document under its open, which starts a new instance.
        mocks.openDjvuFile.mockImplementation(
            async (_path: unknown, activation: { setOriginalPath: (documentPath: typeof path) => void }) => {
                activation.setOriginalPath(path);
                djvuState.isDjvuMode.value = true;
                djvuState.sourcePath.value = path;
                return true;
            },
        );
        // The reopen claims the document's open transaction, as every shell open does.
        controller.document.claimOpen({ kind: 'open', target: null });
        const reopening = controller.openFileDirectWithViewerLifecycle(path);
        await reopening;
        cancelGate.resolve();
        await closing;

        expect(mocks.releaseActiveSource).not.toHaveBeenCalled();
        expect(mocks.closeFile).not.toHaveBeenCalled();
        expect(djvuState.sourcePath.value).toBe(path);
        expect(djvuState.isDjvuMode.value).toBe(true);
    });

    it('invalidates a still-probing DjVu open that started while Close awaited cancellation', async () => {
        const cancelGate = createDeferred();
        djvuState.sourcePath.value = '/docs/a.djvu';
        djvuState.isDjvuMode.value = true;
        mocks.cancelActiveJobs.mockImplementationOnce(async () => {
            await cancelGate.promise;
            return true;
        });

        const controller = createController();
        const closing = controller.closeFileWithViewerLifecycle();
        await vi.waitFor(() => expect(mocks.cancelActiveJobs).toHaveBeenCalledOnce());
        expect(mocks.supersedePendingOpen).toHaveBeenCalledTimes(1);

        cancelGate.resolve();
        await closing;

        expect(mocks.supersedePendingOpen).toHaveBeenCalledTimes(2);
        expect(mocks.releaseActiveSource).toHaveBeenCalledOnce();
        expect(mocks.closeFile).toHaveBeenCalledOnce();
    });

    it('keeps B when a close of A resumes after B presents', async () => {
        const cancelStarted = createDeferred();
        const resumeCancel = createDeferred();
        const aPath = requireDocumentRef('/docs/a.djvu');
        const bPath = requireDocumentRef('/docs/b.pdf');
        const bWorkingPath = requireDocumentRef('/tmp/b-working.pdf');
        djvuState.sourcePath.value = aPath;
        djvuState.isDjvuMode.value = true;
        mocks.cancelActiveJobs
            .mockImplementationOnce(async () => {
                cancelStarted.resolve();
                await resumeCancel.promise;
                return true;
            })
            .mockResolvedValue(false);
        mocks.closeFile.mockImplementation(async () => {
            state.workingCopyPath.value = null;
        });

        const controller = createController();
        mocks.openFileDirect.mockImplementation(async () => {
            state.workingCopyPath.value = bWorkingPath;
            controller.document.commitFile({ originalPath: bPath, workingCopyPath: bWorkingPath, isDjvu: false });
            return { status: 'opened', result: { kind: 'pdf', originalPath: bPath, workingPath: bWorkingPath } };
        });

        const closing = controller.closeFileWithViewerLifecycle();
        try {
            await cancelStarted.promise;
            const newer = controller.document.runOpen({ kind: 'open', target: null }, async () => {
                const result = await controller.openFileDirectWithViewerLifecycle(bPath);
                return result.status === 'opened' ? { presentation: Promise.resolve({ status: 'presented' }) } : null;
            });
            await expect(newer.finished).resolves.toEqual({ status: 'presented' });
            expect(state.workingCopyPath.value).toBe(bWorkingPath);
            resumeCancel.resolve();
            await closing;
            expect(state.workingCopyPath.value).toBe(bWorkingPath);
            expect(mocks.closeFile).not.toHaveBeenCalled();
        } finally {
            resumeCancel.resolve();
            await closing;
        }
    });

    it('does not let a delayed close wipe a newer open claim that has not committed yet', async () => {
        const beforeCloseStarted = createDeferred();
        const resumeBeforeClose = createDeferred();
        const reopenedWorkingPath = requireDocumentRef('/tmp/reopened.pdf');
        mocks.closeFile.mockImplementation(async () => {
            state.workingCopyPath.value = null;
        });

        const controller = createController(() => [
            {
                beforeClose: async () => {
                    beforeCloseStarted.resolve();
                    await resumeBeforeClose.promise;
                },
            },
        ]);

        const closing = controller.closeFileWithViewerLifecycle();
        try {
            await beforeCloseStarted.promise;
            // After onCloseCommit reveals Start, a reopen can claim the tab and start
            // loading its working copy before committing a new documentInstanceId.
            controller.document.claimOpen({ kind: 'open', target: null });
            state.workingCopyPath.value = reopenedWorkingPath;

            resumeBeforeClose.resolve();
            await closing;

            expect(mocks.closeFile).not.toHaveBeenCalled();
            expect(mocks.releaseActiveSource).not.toHaveBeenCalled();
            expect(state.workingCopyPath.value).toBe(reopenedWorkingPath);
        } finally {
            resumeBeforeClose.resolve();
            await closing;
        }
    });
});
