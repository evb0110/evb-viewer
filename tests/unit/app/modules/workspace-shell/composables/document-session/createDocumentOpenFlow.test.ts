import {afterEach, beforeEach, describe, expect, it, vi} from 'vitest';
import * as v from 'valibot';
import {ref} from 'vue';
import type {TOpenFileResult} from '@contracts/electronApiDocuments';
import {IPC_DIRECT_BINARY_PAYLOAD_MAX_BYTES} from '@contracts/electronApiDocuments';
import {OPEN_FILE_RESULT_SCHEMA} from '@contracts/pdfOpenFileSchemas';
import {requireDocumentRef} from '@contracts/documentRef';
import {requireEpochMs} from '@contracts/timestamps';
import {requirePageNumber} from '@contracts/pageNumbers';
import type {FailureReceipt} from '@contracts/diagnostics/failureReceipt';
import type {TTranslateFn} from '@i18n-app';
import {
    clearRegisteredPdfRasterDisplayProfilesForTests,
    getRegisteredPdfRasterDisplayProfileCountForTests,
    registerPdfRasterDisplayProfile,
} from '@app/types/pdfRasterDisplayProfile';
import {createDocumentSessionState} from '@app/modules/workspace-shell/composables/document-session/documentSessionState';
import {createDocumentOpenFlow} from '@app/modules/workspace-shell/composables/document-session/createDocumentOpenFlow';
import {createDocumentOpenSurfaceSession} from '@app/modules/document-viewer/runtime/documentOpenSurfaceSession';
import {
    beginOpenSurfaceWithPageShape,
    readPdfPageShape,
} from '@app/modules/workspace-shell/composables/document-session/resolvePdfOpeningGeometry';
import {BrowserFilePickerSetupDeniedError} from '@app/platform/browser-api/browserFilePickerAdapter';
import {clearPdfValidationRevisionCacheForTests} from '@app/modules/workspace-shell/composables/document-session/pdfValidationRevisionCache';
import {useDocumentPasswordPrompt} from '@app/modules/workspace-shell/composables/useDocumentPasswordPrompt';
import {BrowserLogger} from '@app/utils/browserLogger';
import type * as FailureToastModule from '@app/composables/useFailureToast';
import {formatTranslationLeaf} from '@i18n-core';
import {LOCALE_MESSAGES} from '@i18n-app';
import {createElectronPlatformApiFixture} from '@tests/helpers/createElectronPlatformApiFixture';
import {createWorkspaceDocumentController} from '@app/modules/workspace-shell/document-sessions/workspaceDocumentController';
import {createPdfSourceJob} from '@app/modules/pdf-viewer/runtime/sessions/pdfDocumentSessionSlot';

const mocks = vi.hoisted(() => ({
    toasts: [] as Array<Record<string, unknown>>,
    documentFiles: {
        readFile: vi.fn(),
        readFileRange: vi.fn(),
        statFile: vi.fn(),
        writeFile: vi.fn(),
        getDocumentRevision: vi.fn(),
        getPdfOpeningGeometry: vi.fn(),
    },
    documentOpen: {
        onOpenDocumentDirectBatchProgress: vi.fn(() => vi.fn()),
        openDocumentDirect: vi.fn(),
        openDocumentDirectBatch: vi.fn(),
        forgetKeptOriginal: vi.fn(async () => undefined),
    },
    documentPdf: {validatePdfPath: vi.fn()},
    documentPicker: {openDocumentDialog: vi.fn()},
    documentRecentFiles: {
        recentFiles: {
            get: vi.fn(),
            readingView: vi.fn(),
        },
    },
    performanceProfile: {
        tier: 'medium',
        lowCpu: false,
        lowMemory: false,
        maxCachedPdfPages: 48,
    },
}));

const platformApi = createElectronPlatformApiFixture({
    documentFiles: mocks.documentFiles,
    documentOpen: mocks.documentOpen,
    documentPdf: mocks.documentPdf,
    documentPicker: mocks.documentPicker,
    documentRecentFiles: mocks.documentRecentFiles,
});
// Notices go through the real presenter to a toaster that keeps what it was given to show.
vi.mock('@app/composables/useFailureToast', async (importOriginal) => {
    const {createNoticeToastPresenter} = await importOriginal<typeof FailureToastModule>();
    return {
        useFailureToast: () => ({
            presentNoticeToast: createNoticeToastPresenter({add: (options) => mocks.toasts.push({...options})}),
            presentFailureToast: vi.fn(),
        }),
    };
});
vi.mock('@app/utils/platform', () => ({getPlatformAPI: () => platformApi}));
vi.mock('@app/utils/performanceProfile', () => ({
    getPerformanceProfile: () => mocks.performanceProfile,
    resolvePerformanceProfile: () => mocks.performanceProfile,
}));

const PDF_BYTES = Uint8Array.from([37, 80, 68, 70]);

/** Every open the shell starts runs under its own controller claim; a newer claim makes the older open stale. */
function claimEachOpen(
    controller: ReturnType<typeof createWorkspaceDocumentController>,
    flow: ReturnType<typeof createDocumentOpenFlow>,
): ReturnType<typeof createDocumentOpenFlow> {
    const claim = () => controller.claimOpen({kind: 'open', target: null});
    return {
        ...flow,
        openFile: (...args: Parameters<typeof flow.openFile>) => (claim(), flow.openFile(...args)),
        openFileDirect: (...args: Parameters<typeof flow.openFileDirect>) => (claim(), flow.openFileDirect(...args)),
        openFileDirectBatch: (...args: Parameters<typeof flow.openFileDirectBatch>) => (claim(), flow.openFileDirectBatch(...args)),
    };
}

interface IResetHistoryTestOptions {
    reuseSnapshot?: boolean;
    isCurrent?: (() => boolean) | undefined;
}

function createOpenFlowHarness() {
    const controller = createWorkspaceDocumentController({tabId: 'tab-1'});
    const state = createDocumentSessionState({
        isDesktopRuntime: ref(true),
        document: controller,
        admitPdfSource: (intent) => createPdfSourceJob(intent, {}),
    });
    const deps = {
        cleanupAbandonedWorkingCopy: vi.fn(async () => undefined),
        clearPdfConformanceProfile: vi.fn(),
        cleanupPreviousWorkingCopy: vi.fn(async () => undefined),
        deferPdfConformanceProfile: vi.fn(),
        resetCommandSink: vi.fn(),
        readOpenTransactionId: () => controller.snapshot.value.activeTransaction?.id ?? null,
        resetDocumentPresentation: vi.fn(),
        resetHistory: vi.fn(async (options?: IResetHistoryTestOptions) => options?.isCurrent?.() !== false),
        setOpeningLabel: vi.fn((label: string | null) => controller.setOpeningLabel(label)),
        syncDirtyFromHistory: vi.fn(),
        t: ((key: string) => key) as TTranslateFn,
    };

    return {
        controller,
        deps,
        openFlow: claimEachOpen(controller, createDocumentOpenFlow(state, deps)),
        state,
    };
}

describe('createDocumentOpenFlow', () => {
    it('clears the encryption witness when a document session closes', () => {
        const state = createDocumentSessionState({
            isDesktopRuntime: ref(true),
            document: createWorkspaceDocumentController({tabId: 'tab-1'}),
            admitPdfSource: (intent) => createPdfSourceJob(intent, {}),
        });
        state.wasEncrypted.value = true;

        state.resetForClose();

        expect(state.wasEncrypted.value).toBe(false);
    });

    afterEach(() => {
        useDocumentPasswordPrompt().cancelPasswordPrompt();
    });

    beforeEach(() => {
        vi.clearAllMocks();
        clearPdfValidationRevisionCacheForTests();
        clearRegisteredPdfRasterDisplayProfilesForTests();
        mocks.documentFiles.statFile.mockResolvedValue({size: PDF_BYTES.byteLength});
        mocks.documentFiles.readFile.mockResolvedValue(PDF_BYTES);
        mocks.documentFiles.readFileRange.mockResolvedValue(new Uint8Array());
        mocks.documentFiles.writeFile.mockResolvedValue(true);
        mocks.documentPdf.validatePdfPath.mockResolvedValue({
            isValid: true,
            tool: 'qpdf',
            errors: [],
            warnings: [],
        });
        mocks.documentRecentFiles.recentFiles.get.mockResolvedValue([]);
        mocks.documentRecentFiles.recentFiles.readingView.mockResolvedValue(null);
        mocks.documentFiles.getDocumentRevision.mockImplementation(async (path: string) => ({
            version: 1,
            token: `revision:${path}`,
            documentRef: path,
            authority: 'electron-working-copy',
            contentRevision: 0,
            mintedAt: 1,
        }));
        mocks.performanceProfile.lowCpu = false;
        mocks.performanceProfile.lowMemory = false;
    });

    afterEach(() => {
        vi.restoreAllMocks();
    });

    it('reuses successful validation only for the same immutable source revision', async () => {
        const {openFlow} = createOpenFlowHarness();
        const result = {
            kind: 'pdf' as const,
            originalPath: requireDocumentRef('/documents/reopened.pdf'),
            workingPath: requireDocumentRef('/tmp/reopened-working.pdf'),
        };
        let sourceModifiedAt = 100;
        mocks.documentFiles.statFile.mockImplementation(async (path: string) =>
            path === result.originalPath
                ? {
                      size: PDF_BYTES.byteLength,
                      modifiedAt: requireEpochMs(sourceModifiedAt),
                  }
                : {size: PDF_BYTES.byteLength},
        );

        await expect(openFlow.openFile(result)).resolves.toMatchObject({status: 'opened'});
        await expect(openFlow.openFile(result)).resolves.toMatchObject({status: 'opened'});
        sourceModifiedAt = 101;
        await expect(openFlow.openFile(result)).resolves.toMatchObject({status: 'opened'});

        expect(mocks.documentPdf.validatePdfPath).toHaveBeenCalledTimes(2);
    });

    it('misses cache on same-path replacement with a new document instance and preserves the prior displayed document on invalid PDF', async () => {
        const {openFlow, state, deps} = createOpenFlowHarness();
        const originalPath = requireDocumentRef('/documents/replaced.pdf');
        const firstWorkingPath = requireDocumentRef('/tmp/replaced-working-1.pdf');
        const secondWorkingPath = requireDocumentRef('/tmp/replaced-working-2.pdf');
        const identicalStat = {
            size: PDF_BYTES.byteLength,
            modifiedAt: requireEpochMs(500),
        };
        mocks.documentFiles.statFile.mockResolvedValue(identicalStat);

        await expect(
            openFlow.openFile({
                kind: 'pdf',
                originalPath,
                workingPath: firstWorkingPath,
            }),
        ).resolves.toMatchObject({status: 'opened'});
        const displayedPdfSrc = state.pdfSrc.value;
        expect(displayedPdfSrc).not.toBeNull();
        expect(state.workingCopyPath.value).toBe(firstWorkingPath);
        deps.resetDocumentPresentation.mockClear();

        // Same path, identical size and mtime, but a new admitted working copy instance whose bytes are invalid.
        mocks.documentPdf.validatePdfPath.mockResolvedValueOnce({
            isValid: false,
            tool: 'qpdf',
            errors: ['corrupt replacement'],
            warnings: [],
        });

        await expect(
            openFlow.openFile({
                kind: 'pdf',
                originalPath,
                workingPath: secondWorkingPath,
            }),
        ).resolves.toMatchObject({status: 'failed'});

        // Must have re-validated instead of reusing the prior instance's cache hit,
        // and must preserve the previously displayed document without blanking it.
        expect(mocks.documentPdf.validatePdfPath).toHaveBeenCalledTimes(2);
        expect(state.pdfSrc.value).toBe(displayedPdfSrc);
        expect(state.workingCopyPath.value).toBe(firstWorkingPath);
        expect(deps.resetDocumentPresentation).not.toHaveBeenCalled();
    });

    it('bypasses validation cache when admitted revision metadata is unavailable or copy differs from original', async () => {
        const {openFlow} = createOpenFlowHarness();
        const originalPath = requireDocumentRef('/documents/recovered.pdf');
        const workingPath = requireDocumentRef('/tmp/recovered-working.pdf');
        mocks.documentFiles.statFile.mockImplementation(async (path: string) =>
            path === originalPath
                ? {
                      size: PDF_BYTES.byteLength,
                      modifiedAt: requireEpochMs(700),
                  }
                : {size: PDF_BYTES.byteLength},
        );

        await expect(
            openFlow.openFile({
                kind: 'pdf',
                originalPath,
                workingPath,
            }),
        ).resolves.toMatchObject({status: 'opened'});

        // Recovery dirty baseline has modified working bytes, so it must NOT reuse originalPath's cached validation.
        await expect(
            openFlow.openFile({
                kind: 'pdf',
                originalPath,
                workingPath,
                recoveryDirtyBaseline: true,
            }),
        ).resolves.toMatchObject({status: 'opened'});

        // Missing getDocumentRevision must bypass the cache cleanly.
        mocks.documentFiles.getDocumentRevision.mockRejectedValueOnce(new Error('unavailable'));
        await expect(
            openFlow.openFile({
                kind: 'pdf',
                originalPath,
                workingPath,
            }),
        ).resolves.toMatchObject({status: 'opened'});

        // A working copy mutated between pre-read revision check and post-read revision check must bypass cache.
        let revisionCall = 0;
        mocks.documentFiles.getDocumentRevision.mockImplementation(async (path: string) => {
            revisionCall += 1;
            return {
                version: 1,
                token: `revision:${path}:r${revisionCall === 1 ? 1 : 2}`,
                documentRef: path,
                authority: 'electron-working-copy',
                contentRevision: revisionCall === 1 ? 0 : 1,
                mintedAt: 1,
            };
        });
        await expect(
            openFlow.openFile({
                kind: 'pdf',
                originalPath,
                workingPath,
            }),
        ).resolves.toMatchObject({status: 'opened'});

        expect(mocks.documentPdf.validatePdfPath).toHaveBeenCalledTimes(4);
    });

    it('reads PDF state with the split document files stat capability', async () => {
        const {openFlow} = createOpenFlowHarness();

        const nextState = await openFlow.readPdfStateFromPath(requireDocumentRef('/tmp/work.pdf'));

        expect(nextState.pdfData).toEqual(PDF_BYTES);
        expect(mocks.documentFiles.statFile).toHaveBeenCalledWith('/tmp/work.pdf');
        expect(mocks.documentFiles.readFile).toHaveBeenCalledWith('/tmp/work.pdf');
    });

    it('localizes browser picker setup denial without exposing its transport code', async () => {
        const receipt = {
            code: 'UNCLASSIFIED_RENDERER_ERROR',
            eventId: 'open-failure-123456789',
            occurredAt: 1,
            severity: 'error',
        } as FailureReceipt;
        const capture = vi.spyOn(BrowserLogger, 'error').mockReturnValue(receipt);
        mocks.documentPicker.openDocumentDialog.mockRejectedValueOnce(new BrowserFilePickerSetupDeniedError());
        const {openFlow, state} = createOpenFlowHarness();

        await expect(openFlow.openFile()).resolves.toEqual({
            status: 'failed',
            error: 'errors.browser.filePickerSetupDenied',
        });
        expect(state.error.value).toBe('errors.browser.filePickerSetupDenied');
        expect(capture).toHaveBeenCalledOnce();
        expect(state.failurePresentation.value?.failure).toBe(receipt);
    });

    it('retries typed password failures until the writer-backed open succeeds', async () => {
        const {openFlow, state} = createOpenFlowHarness();
        const prompt = useDocumentPasswordPrompt();
        const protectedPath = requireDocumentRef('/documents/protected.pdf');
        const needsPassword: TOpenFileResult = {
            kind: 'pdf-needs-password',
            originalPath: protectedPath,
        };
        const openedPdf: TOpenFileResult = {
            kind: 'pdf',
            originalPath: protectedPath,
            workingPath: requireDocumentRef('/tmp/protected-working.pdf'),
            wasEncrypted: true,
        };
        mocks.documentOpen.openDocumentDirect
            .mockResolvedValueOnce(needsPassword)
            .mockResolvedValueOnce(needsPassword)
            .mockResolvedValueOnce(openedPdf);

        const opening = openFlow.openFileDirect(protectedPath);
        await vi.waitFor(() => {
            expect(prompt.open.value).toBe(true);
        });
        expect(prompt.fileName.value).toBe('protected.pdf');
        prompt.submitPassword('wrong-password');

        await vi.waitFor(() => {
            expect(prompt.open.value).toBe(true);
            expect(prompt.errorMessage.value).toBe('errors.file.passwordPromptIncorrect');
        });
        prompt.submitPassword('correct-password');

        await expect(opening).resolves.toMatchObject({
            status: 'opened',
            result: openedPdf,
        });
        expect(prompt.open.value).toBe(false);
        expect(mocks.documentOpen.openDocumentDirect).toHaveBeenNthCalledWith(1, protectedPath);
        expect(mocks.documentOpen.openDocumentDirect).toHaveBeenNthCalledWith(2, protectedPath, {password: 'wrong-password'});
        expect(mocks.documentOpen.openDocumentDirect).toHaveBeenNthCalledWith(3, protectedPath, {password: 'correct-password'});
        expect(state.originalPath.value).toBe(protectedPath);
        expect(state.wasEncrypted.value).toBe(true);
    });

    it('asks the platform to keep Recent Files unchanged for a restore, through its password retry', async () => {
        const {openFlow} = createOpenFlowHarness();
        const prompt = useDocumentPasswordPrompt();
        const protectedPath = requireDocumentRef('/documents/restored-protected.pdf');
        mocks.documentOpen.openDocumentDirect
            .mockResolvedValueOnce({
                kind: 'pdf-needs-password',
                originalPath: protectedPath,
            })
            .mockResolvedValueOnce({
                kind: 'pdf',
                originalPath: protectedPath,
                workingPath: requireDocumentRef('/tmp/restored-protected-working.pdf'),
                wasEncrypted: true,
            });

        const opening = openFlow.openFileDirect(protectedPath, {recordRecent: false});
        await vi.waitFor(() => {
            expect(prompt.open.value).toBe(true);
        });
        prompt.submitPassword('correct-password');

        await expect(opening).resolves.toMatchObject({status: 'opened'});
        expect(mocks.documentOpen.openDocumentDirect.mock.calls).toEqual([
            [protectedPath, {recordRecent: false}],
            [protectedPath, {password: 'correct-password', recordRecent: false}],
        ]);
    });

    it('cancels a password open without retaining or persisting the password', async () => {
        const {openFlow, state} = createOpenFlowHarness();
        const prompt = useDocumentPasswordPrompt();
        const protectedPath = requireDocumentRef('/documents/protected.pdf');
        mocks.documentOpen.openDocumentDirect.mockResolvedValueOnce({
            kind: 'pdf-needs-password',
            originalPath: protectedPath,
        });

        const opening = openFlow.openFileDirect(protectedPath);
        await vi.waitFor(() => {
            expect(prompt.open.value).toBe(true);
        });
        prompt.cancelPasswordPrompt();

        await expect(opening).resolves.toEqual({status: 'cancelled'});
        expect(mocks.documentOpen.openDocumentDirect).toHaveBeenCalledOnce();
        expect(state.workingCopyPath.value).toBeNull();
        expect(prompt.open.value).toBe(false);
        expect(prompt.fileName.value).toBe('');
        expect(prompt.errorMessage.value).toBeNull();
    });

    it('returns a stale outcome when a second open supersedes a password prompt', async () => {
        const {openFlow} = createOpenFlowHarness();
        const prompt = useDocumentPasswordPrompt();
        const firstPath = requireDocumentRef('/documents/first-protected.pdf');
        const secondPath = requireDocumentRef('/documents/second.pdf');
        const secondResult: TOpenFileResult = {
            kind: 'pdf',
            originalPath: secondPath,
            workingPath: requireDocumentRef('/tmp/second-working.pdf'),
        };
        mocks.documentOpen.openDocumentDirect.mockImplementation(async (path: string) =>
            path === firstPath
                ? {
                      kind: 'pdf-needs-password',
                      originalPath: firstPath,
                  }
                : secondResult,
        );

        const firstOpening = openFlow.openFileDirect(firstPath);
        await vi.waitFor(() => {
            expect(prompt.open.value).toBe(true);
        });
        const secondOpening = openFlow.openFileDirect(secondPath);

        await expect(secondOpening).resolves.toMatchObject({
            status: 'opened',
            result: secondResult,
        });
        await expect(firstOpening).resolves.toMatchObject({status: 'stale'});
    });

    it('reports unsupported encryption without opening a password prompt', async () => {
        const {openFlow, state} = createOpenFlowHarness();
        const prompt = useDocumentPasswordPrompt();
        const protectedPath = requireDocumentRef('/documents/unsupported.pdf');
        mocks.documentOpen.openDocumentDirect.mockResolvedValueOnce({
            kind: 'pdf-unsupported-encryption',
            originalPath: protectedPath,
        });

        await expect(openFlow.openFileDirect(protectedPath)).resolves.toEqual({
            status: 'failed',
            error: 'errors.file.unsupportedEncryption',
        });
        expect(prompt.open.value).toBe(false);
        expect(state.error.value).toBe('errors.file.unsupportedEncryption');
    });

    it('retains the active PDF when a staged replacement fails parser validation', async () => {
        const {deps, openFlow, state} = createOpenFlowHarness();
        const activeData = Uint8Array.of(1, 2, 3);
        const activeSource = new Blob([activeData], {type: 'application/pdf'});
        state.originalPath.value = requireDocumentRef('/documents/active.pdf');
        state.workingCopyPath.value = requireDocumentRef('/tmp/active-working.pdf');
        state.pdfData.value = activeData;
        state.pdfSrc.value = activeSource;
        state.pdfReloadSrc.value = activeSource;
        state.isDirty.value = true;
        const corruptCandidate: TOpenFileResult = {
            kind: 'pdf',
            originalPath: requireDocumentRef('/documents/corrupt.pdf'),
            workingPath: requireDocumentRef('/tmp/corrupt-working.pdf'),
        };
        mocks.documentPdf.validatePdfPath.mockResolvedValueOnce({
            isValid: false,
            tool: 'qpdf',
            errors: ['damaged xref table'],
            warnings: [],
        });

        await expect(openFlow.openFile(corruptCandidate)).resolves.toMatchObject({
            status: 'failed',
            error: 'errors.file.invalid',
        });

        expect(mocks.documentPdf.validatePdfPath).toHaveBeenCalledWith('/tmp/corrupt-working.pdf', {purpose: 'opening'});
        expect(state.originalPath.value).toBe('/documents/active.pdf');
        expect(state.workingCopyPath.value).toBe('/tmp/active-working.pdf');
        expect(state.pdfData.value).toBe(activeData);
        expect(state.pdfSrc.value).toBe(activeSource);
        expect(state.pdfReloadSrc.value).toBe(activeSource);
        expect(state.isDirty.value).toBe(true);
        expect(deps.resetHistory).not.toHaveBeenCalled();
        expect(deps.cleanupPreviousWorkingCopy).not.toHaveBeenCalled();
        expect(deps.cleanupAbandonedWorkingCopy).toHaveBeenCalledWith('/tmp/corrupt-working.pdf');
    });

    it("keeps the opened document's source through a history step that moves to a new copy", async () => {
        const {openFlow, state} = createOpenFlowHarness();
        // The document as an open left it.
        state.openedWorkingCopyPath.value = requireDocumentRef('/tmp/edited-working.pdf');

        await openFlow.applyLoadedPdfState(
            requireDocumentRef('/tmp/edited-history-copy.pdf'),
            {
                pdfData: null,
                pdfSrc: new Blob([], {type: 'application/pdf'}),
            },
            {preserveHistory: true},
        );

        expect(state.workingCopyPath.value).toBe('/tmp/edited-history-copy.pdf');
        expect(state.openedWorkingCopyPath.value).toBe('/tmp/edited-working.pdf');
    });

    it('keeps a recovered ordinary PDF dirty without requiring Save As', async () => {
        const {deps, openFlow, state} = createOpenFlowHarness();
        const recoveryBaselineDuringHistoryReset: boolean[] = [];
        deps.resetHistory.mockImplementation(async (options?: IResetHistoryTestOptions) => {
            recoveryBaselineDuringHistoryReset.push(state.recoveryDirtyBaseline.value);
            return options?.isCurrent?.() !== false;
        });
        const recoveredResult: TOpenFileResult = {
            kind: 'pdf',
            originalPath: requireDocumentRef('/documents/recovered.pdf'),
            workingPath: requireDocumentRef('/tmp/recovered-working.pdf'),
            isGenerated: false,
            recoveryDirtyBaseline: true,
        };

        await expect(openFlow.openFile(recoveredResult)).resolves.toMatchObject({status: 'opened'});

        expect(state.isDirty.value).toBe(true);
        expect(recoveryBaselineDuringHistoryReset).toEqual([true]);
        expect(state.requiresSaveAsOnFirstSave.value).toBe(false);
    });

    it('says where a save kept the version from before it and what to do, until the person dismisses it', async () => {
        const {deps, openFlow} = createOpenFlowHarness();
        const english = LOCALE_MESSAGES.en.errors.file;
        deps.t = ((key: string, params?: Record<string, string>) =>
            formatTranslationLeaf(english[key.replace('errors.file.', '') as keyof typeof english], params ?? {}, 'en')) as TTranslateFn;
        mocks.toasts.length = 0;
        const opened: TOpenFileResult = {
            kind: 'pdf',
            originalPath: requireDocumentRef('/documents/book.pdf'),
            workingPath: requireDocumentRef('/tmp/book-working.pdf'),
            keptOriginalPath: requireDocumentRef('/documents/book (original).pdf'),
        };

        await expect(openFlow.openFile(opened)).resolves.toMatchObject({status: 'opened'});

        expect(mocks.toasts).toHaveLength(1);
        const notice = mocks.toasts[0]!;
        expect(notice.title).toBe('A version was kept beside this PDF');
        expect(notice.description).toBe(
            'Another program changed this PDF after EVB Viewer began saving it, during the save or later, so the version from just ' +
                'before that save was kept next to it as /documents/book (original).pdf. Compare the two files and keep the one you ' +
                'want: if this PDF is right, delete /documents/book (original).pdf. This notice comes back each time you open this ' +
                'PDF until you dismiss it.',
        );
        expect(notice.duration).toBe(Number.POSITIVE_INFINITY);
        // Reopening the PDF before dismissing it shows the same notice again rather than a second one.
        expect(notice.id).toBe('kept-original:/documents/book.pdf');
        expect(mocks.documentOpen.forgetKeptOriginal).not.toHaveBeenCalled();
        (notice['onUpdate:open'] as (open: boolean) => void)(false);
        expect(mocks.documentOpen.forgetKeptOriginal).toHaveBeenCalledWith('/documents/book.pdf');
    });

    it('#1609 logs a failed kept-original dismissal with the PDF and error', async () => {
        const {openFlow} = createOpenFlowHarness();
        const warn = vi.spyOn(BrowserLogger, 'warn').mockImplementation(() => undefined);
        const error = vi.spyOn(BrowserLogger, 'error');
        mocks.documentOpen.forgetKeptOriginal.mockRejectedValueOnce(new Error('EACCES injected dismissal IPC'));
        mocks.toasts.length = 0;
        await openFlow.openFile({
            kind: 'pdf',
            originalPath: requireDocumentRef('/documents/dismissal.pdf'),
            workingPath: requireDocumentRef('/tmp/dismissal-working.pdf'),
            keptOriginalPath: requireDocumentRef('/documents/dismissal (original).pdf'),
        });
        (mocks.toasts[0]!['onUpdate:open'] as (open: boolean) => void)(false);
        await new Promise<void>((resolve) => queueMicrotask(resolve));
        const diagnostics = [...warn.mock.calls, ...error.mock.calls]
            .map((args) => JSON.stringify(args, (_key, value: unknown) => (value instanceof Error ? value.message : value)))
            .join('\n');
        expect.soft(diagnostics).toContain('/documents/dismissal.pdf');
        expect(diagnostics).toContain('EACCES injected dismissal IPC');
    });

    it('does not request cleanup when a recovered PDF fails before adoption', async () => {
        const {deps, openFlow} = createOpenFlowHarness();
        deps.resetHistory.mockRejectedValue(new Error('injected recovered read failure'));
        const recoveredResult: TOpenFileResult = {
            kind: 'pdf',
            originalPath: requireDocumentRef('/documents/recovered-failure.pdf'),
            workingPath: requireDocumentRef('/tmp/recovered-failure-working.pdf'),
            recoveryDirtyBaseline: true,
        };

        await expect(openFlow.openFile(recoveredResult)).resolves.toMatchObject({status: 'failed'});
        expect(deps.cleanupAbandonedWorkingCopy).not.toHaveBeenCalled();
    });

    it('keeps a normal source reopen clean after a recovered dirty PDF', async () => {
        const {openFlow, state} = createOpenFlowHarness();
        await openFlow.openFile({
            kind: 'pdf',
            originalPath: requireDocumentRef('/documents/recovered.pdf'),
            workingPath: requireDocumentRef('/tmp/recovered-working.pdf'),
            recoveryDirtyBaseline: true,
        });

        const cleanResult: TOpenFileResult = {
            kind: 'pdf',
            originalPath: requireDocumentRef('/documents/source.pdf'),
            workingPath: requireDocumentRef('/tmp/source-working.pdf'),
            recoveryDirtyBaseline: false,
        };
        await expect(openFlow.openFile(cleanResult)).resolves.toMatchObject({status: 'opened'});

        expect(state.isDirty.value).toBe(false);
        expect(state.requiresSaveAsOnFirstSave.value).toBe(false);
    });

    it('keeps generated PDFs dirty and requires their first Save As', async () => {
        const {openFlow, state} = createOpenFlowHarness();
        const generatedResult: TOpenFileResult = {
            kind: 'pdf',
            originalPath: requireDocumentRef('/documents/generated.pdf'),
            workingPath: requireDocumentRef('/tmp/generated-working.pdf'),
            isGenerated: true,
            recoveryDirtyBaseline: false,
        };

        await expect(openFlow.openFile(generatedResult)).resolves.toMatchObject({status: 'opened'});

        expect(state.isDirty.value).toBe(true);
        expect(state.requiresSaveAsOnFirstSave.value).toBe(true);
    });

    it('sets requiresSaveAsOnFirstSave from openResult without marking a repaired signed PDF dirty or generated', async () => {
        const {openFlow, state} = createOpenFlowHarness();
        const originalPath = requireDocumentRef('/documents/signed-repaired.pdf');
        const workingPath = requireDocumentRef('/tmp/signed-repaired-working.pdf');
        const repairedSignedResult = v.parse(OPEN_FILE_RESULT_SCHEMA, {
            kind: 'pdf',
            originalPath,
            workingPath,
            requiresSaveAsOnFirstSave: true,
        });
        expect(() =>
            v.parse(OPEN_FILE_RESULT_SCHEMA, {
                kind: 'pdf',
                originalPath,
                workingPath,
                requiresSaveAsOnFirstSave: false,
            }),
        ).toThrow('invalid PDF open-file result');

        mocks.documentFiles.statFile.mockImplementation(async (path: string) =>
            path === originalPath
                ? {size: PDF_BYTES.byteLength, modifiedAt: requireEpochMs(900)}
                : {size: PDF_BYTES.byteLength, modifiedAt: requireEpochMs(901)},
        );

        await expect(openFlow.openFile(repairedSignedResult!)).resolves.toMatchObject({status: 'opened'});

        expect(state.originalPath.value).toBe(originalPath);
        expect(state.isDirty.value).toBe(false);
        expect(state.requiresSaveAsOnFirstSave.value).toBe(true);

        // Restoring a checkpoint of that tab keeps its original path, dirty baseline, and Save As guard.
        await expect(
            openFlow.openFile({
                kind: 'pdf',
                originalPath,
                workingPath,
                recoveryDirtyBaseline: true,
                requiresSaveAsOnFirstSave: true,
            }),
        ).resolves.toMatchObject({status: 'opened'});
        expect(state.originalPath.value).toBe(originalPath);
        expect(state.isDirty.value).toBe(true);
        expect(state.recoveryDirtyBaseline.value).toBe(true);
        expect(state.requiresSaveAsOnFirstSave.value).toBe(true);
    });

    it('keeps PDFs above the direct IPC ceiling path-backed', async () => {
        const {openFlow} = createOpenFlowHarness();
        const size = IPC_DIRECT_BINARY_PAYLOAD_MAX_BYTES + 1;
        mocks.documentFiles.statFile.mockResolvedValue({size});

        const nextState = await openFlow.readPdfStateFromPath(requireDocumentRef('/tmp/large-work.pdf'));

        expect(nextState).toEqual({
            pdfData: null,
            pdfSrc: {
                kind: 'path',
                path: '/tmp/large-work.pdf',
                size,
            },
        });
        expect(mocks.documentFiles.readFile).not.toHaveBeenCalled();
        expect(mocks.documentFiles.readFileRange).not.toHaveBeenCalled();
    });

    it('keeps the inclusive 4 MiB low-memory boundary in memory', async () => {
        mocks.performanceProfile.lowMemory = true;
        const size = 4 * 1024 * 1024;
        const data = new Uint8Array(size);
        mocks.documentFiles.statFile.mockResolvedValue({size});
        mocks.documentFiles.readFile.mockResolvedValue(data);
        const {openFlow} = createOpenFlowHarness();

        const nextState = await openFlow.readPdfStateFromPath(requireDocumentRef('/tmp/boundary.pdf'));

        expect(nextState.pdfData).toBe(data);
        expect(nextState.pdfSrc).toBeInstanceOf(Blob);
        expect(mocks.documentFiles.readFile).toHaveBeenCalledWith('/tmp/boundary.pdf');
    });

    it('keeps a low-memory PDF one byte above 4 MiB path-backed', async () => {
        mocks.performanceProfile.lowMemory = true;
        const size = 4 * 1024 * 1024 + 1;
        mocks.documentFiles.statFile.mockResolvedValue({size});
        const {openFlow} = createOpenFlowHarness();

        await expect(openFlow.readPdfStateFromPath(requireDocumentRef('/tmp/above-boundary.pdf'))).resolves.toEqual({
            pdfData: null,
            pdfSrc: {
                kind: 'path',
                path: '/tmp/above-boundary.pdf',
                size,
            },
        });
        expect(mocks.documentFiles.readFile).not.toHaveBeenCalled();
        expect(mocks.documentFiles.readFileRange).not.toHaveBeenCalled();
    });

    it('opens an 8 MiB plus one low-memory PDF without reading it, with clean file history', async () => {
        mocks.performanceProfile.lowMemory = true;
        const size = 8 * 1024 * 1024 + 1;
        mocks.documentFiles.statFile.mockResolvedValue({size});
        const {deps, openFlow} = createOpenFlowHarness();

        await expect(
            openFlow.openFile({
                kind: 'pdf',
                originalPath: requireDocumentRef('/tmp/medium.pdf'),
                workingPath: requireDocumentRef('/tmp/medium-working.pdf'),
            }),
        ).resolves.toMatchObject({status: 'opened'});

        expect(deps.resetHistory).toHaveBeenCalledWith({isCurrent: expect.any(Function)});
        expect(mocks.documentFiles.readFile).not.toHaveBeenCalled();
        expect(mocks.documentFiles.readFileRange).not.toHaveBeenCalled();
    });

    it('cleans up a stale direct PDF working copy that was superseded before adoption', async () => {
        const {deps, openFlow, state} = createOpenFlowHarness();
        const staleResult: TOpenFileResult = {
            kind: 'pdf',
            originalPath: requireDocumentRef('/stale.pdf'),
            workingPath: requireDocumentRef('/tmp/stale-working.pdf'),
            isGenerated: false,
            wasEncrypted: true,
        };
        const freshResult: TOpenFileResult = {
            kind: 'pdf',
            originalPath: requireDocumentRef('/fresh.pdf'),
            workingPath: requireDocumentRef('/tmp/fresh-working.pdf'),
            isGenerated: false,
        };
        const staleGate = Promise.withResolvers<TOpenFileResult>();
        mocks.documentOpen.openDocumentDirect.mockImplementation(async (path: string) => {
            if (path === '/stale.pdf') {
                return staleGate.promise;
            }
            return freshResult;
        });
        mocks.documentFiles.statFile.mockResolvedValue({size: PDF_BYTES.byteLength});
        mocks.documentFiles.readFile.mockResolvedValue(PDF_BYTES);

        const staleOpen = openFlow.openFileDirect(requireDocumentRef('/stale.pdf'));
        await expect(openFlow.openFileDirect(requireDocumentRef('/fresh.pdf'))).resolves.toMatchObject({
            status: 'opened',
            result: freshResult,
        });

        staleGate.resolve(staleResult);
        await expect(staleOpen).resolves.toMatchObject({
            status: 'stale',
            result: staleResult,
        });

        expect(state.workingCopyPath.value).toBe('/tmp/fresh-working.pdf');
        expect(state.wasEncrypted.value).toBe(false);
        expect(deps.cleanupAbandonedWorkingCopy).toHaveBeenCalledWith('/tmp/stale-working.pdf');
        expect(deps.cleanupAbandonedWorkingCopy).not.toHaveBeenCalledWith('/tmp/fresh-working.pdf');
    });

    it('adopts direct-open raster display profiles for the opened PDF only', async () => {
        const {openFlow, state} = createOpenFlowHarness();
        const profile = {
            kind: 'trusted-raster-djvu' as const,
            sourcePagePixels: [
                {
                    width: 1293,
                    height: 1966,
                },
            ],
        };
        mocks.documentOpen.openDocumentDirect.mockImplementation(async (path: string) => ({
            kind: 'pdf',
            originalPath: path,
            workingPath: `/tmp/${path.replaceAll('/', '')}`,
        }));

        await expect(openFlow.openFileDirect(requireDocumentRef('/scan.pdf'), {rasterDisplayProfile: profile})).resolves.toMatchObject({
            status: 'opened',
        });

        expect(state.pdfRasterDisplayProfile.value).toStrictEqual(profile);

        await expect(openFlow.openFileDirect(requireDocumentRef('/ordinary.pdf'))).resolves.toMatchObject({status: 'opened'});

        expect(state.pdfRasterDisplayProfile.value).toBeNull();
    });

    it('adopts registered raster display profiles when reopening a generated PDF path', async () => {
        const {openFlow, state} = createOpenFlowHarness();
        const profile = {
            kind: 'trusted-raster-djvu' as const,
            sourcePagePixels: [
                {
                    width: 1293,
                    height: 1966,
                },
            ],
        };
        registerPdfRasterDisplayProfile(requireDocumentRef('/tmp/generated.pdf'), profile);
        mocks.documentOpen.openDocumentDirect.mockResolvedValue({
            kind: 'pdf',
            originalPath: requireDocumentRef('/tmp/generated.pdf'),
            workingPath: requireDocumentRef('/tmp/generated-working.pdf'),
        });

        await expect(openFlow.openFileDirect(requireDocumentRef('/tmp/generated.pdf'))).resolves.toMatchObject({status: 'opened'});

        expect(state.pdfRasterDisplayProfile.value).toStrictEqual(profile);
        expect(getRegisteredPdfRasterDisplayProfileCountForTests()).toBe(0);
        expect(mocks.documentFiles.statFile).toHaveBeenCalledWith('/tmp/generated.pdf');
        expect(mocks.documentFiles.statFile).toHaveBeenCalledWith('/tmp/generated-working.pdf');

        await expect(openFlow.openFileDirect(requireDocumentRef('/tmp/generated.pdf'))).resolves.toMatchObject({status: 'opened'});

        expect(state.pdfRasterDisplayProfile.value).toBeNull();
    });

    it('bounds pending raster display profile handoffs', () => {
        const profile = {
            kind: 'trusted-raster-djvu' as const,
            sourcePagePixels: [
                {
                    width: 100,
                    height: 200,
                },
            ],
        };

        for (let index = 0; index < 100; index += 1) {
            registerPdfRasterDisplayProfile(requireDocumentRef(`/tmp/generated-${index}.pdf`), profile);
        }

        expect(getRegisteredPdfRasterDisplayProfileCountForTests()).toBe(64);
    });

    it('consumes a raster display profile handoff even when the target open fails', async () => {
        vi.spyOn(console, 'error').mockImplementation(() => undefined);
        const {openFlow, state} = createOpenFlowHarness();
        const result: TOpenFileResult = {
            kind: 'pdf',
            originalPath: requireDocumentRef('/tmp/reused.pdf'),
            workingPath: requireDocumentRef('/tmp/reused-working.pdf'),
        };
        mocks.documentOpen.openDocumentDirect.mockResolvedValue(result);
        registerPdfRasterDisplayProfile(requireDocumentRef('/tmp/reused.pdf'), {
            kind: 'trusted-raster-djvu',
            sourcePagePixels: [
                {
                    width: 100,
                    height: 200,
                },
            ],
        });
        mocks.documentFiles.readFile.mockRejectedValueOnce(new Error('load failed')).mockResolvedValue(PDF_BYTES);

        await expect(openFlow.openFileDirect(requireDocumentRef('/tmp/reused.pdf'))).resolves.toMatchObject({status: 'failed'});
        expect(getRegisteredPdfRasterDisplayProfileCountForTests()).toBe(0);

        await expect(openFlow.openFileDirect(requireDocumentRef('/tmp/reused.pdf'))).resolves.toMatchObject({status: 'opened'});
        expect(state.pdfRasterDisplayProfile.value).toBeNull();
    });

    it('does not let a stale PDF open clobber dirty state or conformance after history reset', async () => {
        const {deps, openFlow, state} = createOpenFlowHarness();
        const firstResult: TOpenFileResult = {
            kind: 'pdf',
            originalPath: requireDocumentRef('/first.pdf'),
            workingPath: requireDocumentRef('/tmp/first-working.pdf'),
            recoveryDirtyBaseline: true,
        };
        const secondResult: TOpenFileResult = {
            kind: 'pdf',
            originalPath: requireDocumentRef('/second.pdf'),
            workingPath: requireDocumentRef('/tmp/second-working.pdf'),
            isGenerated: false,
        };
        const firstHistoryResetGate = Promise.withResolvers<undefined>();
        let resetHistoryCalls = 0;
        deps.resetHistory.mockImplementation(async (options?: IResetHistoryTestOptions) => {
            resetHistoryCalls += 1;
            if (resetHistoryCalls === 1) {
                await firstHistoryResetGate.promise;
            }
            return options?.isCurrent?.() !== false;
        });
        mocks.documentFiles.statFile.mockResolvedValue({size: PDF_BYTES.byteLength});
        mocks.documentFiles.readFile.mockResolvedValue(PDF_BYTES);

        const firstOpen = openFlow.openFile(firstResult);
        await vi.waitFor(() => {
            expect(deps.resetHistory).toHaveBeenCalledTimes(1);
        });

        await expect(openFlow.openFile(secondResult)).resolves.toMatchObject({
            status: 'opened',
            result: secondResult,
        });

        firstHistoryResetGate.resolve(undefined);
        await expect(firstOpen).resolves.toMatchObject({
            status: 'stale',
            result: firstResult,
        });

        expect(state.workingCopyPath.value).toBe('/tmp/second-working.pdf');
        expect(state.originalPath.value).toBe('/second.pdf');
        expect(state.isDirty.value).toBe(false);
        expect(deps.deferPdfConformanceProfile).toHaveBeenCalledTimes(1);
        expect(deps.deferPdfConformanceProfile).toHaveBeenCalledWith('/tmp/second-working.pdf', {fileSize: PDF_BYTES.byteLength});
        expect(deps.cleanupPreviousWorkingCopy).toHaveBeenCalledWith('/tmp/first-working.pdf', '/tmp/second-working.pdf');
    });
});

const shapedPath = requireDocumentRef('/books/grammar.pdf');
const pageShape = {
    pageNumber: requirePageNumber(1),
    pageCount: 116,
    width: 420,
    height: 640,
    rotation: 0 as const,
    widestPageWidth: 420,
    tallestPageHeight: 640,
    size: 12_000_000,
    modifiedAt: requireEpochMs(1),
};

function claim(transactionId: string) {
    return {
        documentId: shapedPath,
        documentRevision: `open-intent:${transactionId}`,
        provisional: true,
    };
}

describe('the opening surface takes the page shape at its claim', () => {
    it('claims with the page shape main already answered, so the first frame has it', async () => {
        mocks.documentFiles.getPdfOpeningGeometry.mockResolvedValue(pageShape);
        const read = readPdfPageShape(shapedPath);
        await read?.answer;
        const openSurface = createDocumentOpenSurfaceSession();

        beginOpenSurfaceWithPageShape(openSurface, claim('1'), 1, (await read?.answer) ?? null);

        expect(openSurface.snapshot.value.openingPageGeometry).toMatchObject({
            documentId: shapedPath,
            width: 420,
            height: 640,
        });
    });

    it('keeps an unavailable shape on the pending background', () => {
        const openSurface = createDocumentOpenSurfaceSession();

        beginOpenSurfaceWithPageShape(openSurface, claim('1'), 1, null);

        expect(openSurface.snapshot.value.phase).toBe('pending');
        expect(openSurface.snapshot.value.openingPageGeometry).toBeNull();
    });

    it('gives an open at another page no first-page shape', async () => {
        mocks.documentFiles.getPdfOpeningGeometry.mockResolvedValue(pageShape);
        const read = readPdfPageShape(shapedPath);
        await read?.answer;
        const openSurface = createDocumentOpenSurfaceSession();

        beginOpenSurfaceWithPageShape(openSurface, claim('1'), 5, (await read?.answer) ?? null);

        expect(openSurface.snapshot.value.openingPageGeometry).toBeNull();
    });
});
