import {afterEach, beforeEach, describe, expect, it, vi} from 'vitest';
import * as v from 'valibot';
import {ref} from 'vue';
import type {TOpenFileResult} from '@contracts/electronApiDocuments';
import {OPEN_FILE_RESULT_SCHEMA} from '@contracts/pdfOpenFileSchemas';
import {requireDocumentRef} from '@contracts/documentRef';
import {requireEpochMs} from '@contracts/timestamps';
import type {TTranslateFn} from '@i18n-app';
import {clearRegisteredPdfRasterDisplayProfilesForTests} from '@app/types/pdfRasterDisplayProfile';
import {createDocumentSessionState} from '@app/modules/workspace-shell/composables/document-session/documentSessionState';
import {createDocumentOpenFlow} from '@app/modules/workspace-shell/composables/document-session/createDocumentOpenFlow';
import {clearPdfValidationRevisionCacheForTests} from '@app/modules/workspace-shell/composables/document-session/pdfValidationRevisionCache';
import {useDocumentPasswordPrompt} from '@app/modules/workspace-shell/composables/useDocumentPasswordPrompt';
import type * as FailureToastModule from '@app/composables/useFailureToast';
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
