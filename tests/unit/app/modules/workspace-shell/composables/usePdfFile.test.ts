import { SavePublicationError } from '@document-store/documentDirectory';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import type { IDocumentsFileIoCapability, TOpenFileResult } from '@contracts/electronApiDocuments';
import { requirePageIndex } from '@contracts/pageNumbers';
import { requireDocumentRef } from '@contracts/documentRef';
import { requirePdfDateString } from '@contracts/pdfDateString';
import { createElectronPlatformApiFixture } from '@tests/helpers/createElectronPlatformApiFixture';
import { createWorkspaceDocumentController } from '@app/modules/workspace-shell/document-sessions/workspaceDocumentController';
import { createPdfSourceJob, type TPdfSourceJobIntent } from '@app/modules/pdf-viewer/runtime/sessions/pdfDocumentSessionSlot';

const mocks = vi.hoisted(() => ({
    hasElectronApi: vi.fn(() => true),
    picker: vi.fn(),
    direct: vi.fn(),
    batch: vi.fn(),
    read: vi.fn(),
    readRange: vi.fn(),
    stat: vi.fn(),
    write: vi.fn(),
    cleanup: vi.fn(),
    cloneWorkingCopy: vi.fn(),
    restoreRevision: vi.fn(),
    retainRevisions: vi.fn(),
    analyzeConformance: vi.fn(),
    getRevision: vi.fn(),
    repair: vi.fn(),
    optimize: vi.fn(),
    optimizeAsCopy: vi.fn(),
    saveAs: vi.fn(),
    releaseStaged: vi.fn(),
    nativeApply: vi.fn(),
    nativeCommit: vi.fn(),
}));

const saveStructured = vi.fn<IDocumentsFileIoCapability['saveFileStructured']>(async () => ({
    ok: true as const,
    externalWriteCommitted: true,
    workingCopyRefreshed: true,
    validation: null,
}));

const electronApi = createElectronPlatformApiFixture({
    documentFiles: {
        applyPdfNativeMutationsToWorkingCopy: mocks.nativeApply,
        commitStagedPdfNativeMutations: mocks.nativeCommit,
        analyzePdfConformance: mocks.analyzeConformance,
        getDocumentRevision: mocks.getRevision,
        optimizePdfAsCopy: mocks.optimizeAsCopy,
        optimizePdfForInteraction: mocks.optimize,
        readFile: mocks.read,
        readFileRange: mocks.readRange,
        repairPdf: mocks.repair,
        savePdfAs: mocks.saveAs,
        releaseManagedTempFileHandle: mocks.releaseStaged,
        saveFileStructured: saveStructured,
        statFile: mocks.stat,
        writeFile: mocks.write,
    },
    documentOpen: {
        openDocumentDirect: mocks.direct,
        openDocumentDirectBatch: mocks.batch,
    },
    documentPicker: { openDocumentDialog: mocks.picker },
    documentPdf: { analyzePdfConformance: mocks.analyzeConformance },
    documentWorkingCopy: {
        cleanupFile: mocks.cleanup,
        createWorkingCopyFromPath: mocks.cloneWorkingCopy,
        restoreDocumentRevision: mocks.restoreRevision,
        retainDocumentRevisions: mocks.retainRevisions,
    },
});

vi.mock('@app/composables/useFailureToast', () => ({
    useFailureToast: () => ({
        presentNoticeToast: vi.fn(),
        presentFailureToast: vi.fn(),
    }),
}));
vi.mock('@app/utils/platform', () => ({
    getPlatformAPI: () => electronApi,
    hasElectronAPI: () => mocks.hasElectronApi(),
    isDesktopPlatformActive: () => mocks.hasElectronApi(),
    isBrowserPlatformActive: () => !mocks.hasElectronApi(),
    isElectronRoutePath: (path: string | null | undefined) => path === '/electron' || path?.startsWith('/electron/') === true,
    resolveInitialDesktopRuntime: () => mocks.hasElectronApi(),
    shouldPreferDesktopPlatform: () => mocks.hasElectronApi(),
}));

vi.mock('@app/modules/pdf-viewer/runtime/composables/pdf/useOcrTextContent', () => ({
    useOcrTextContent: () => ({ clearCache: vi.fn() }),
}));

vi.stubGlobal('window', {
    ...globalThis,
    electronAPI: electronApi,
});

const { usePdfFile } = await import('@app/modules/workspace-shell/composables/usePdfFile');

type IPdfFileFacade = ReturnType<typeof usePdfFile>;

const PDF_BYTES = Uint8Array.from([37, 80, 68, 70]);

function createFacade() {
    const document = createWorkspaceDocumentController({ tabId: 'tab-1' });
    const admittedIntents: TPdfSourceJobIntent[] = [];
    return Object.assign(
        usePdfFile({
            document,
            admitPdfSource: (intent) => {
                admittedIntents.push(intent);
                return createPdfSourceJob(intent, {});
            },
            resetDocumentPresentation: vi.fn(),
        }),
        { document, admittedIntents },
    ) as IPdfFileFacade & {
        document: typeof document;
        admittedIntents: TPdfSourceJobIntent[];
        optimizeWorkingCopy?: unknown;
        optimizeWorkingCopyAsCopy?: unknown;
        repairWorkingCopy?: unknown;
    };
}

function pdfResult(name: string): TOpenFileResult {
    return {
        kind: 'pdf',
        originalPath: requireDocumentRef(`/${name}.pdf`),
        workingPath: requireDocumentRef(`/tmp/${name}.pdf`),
    };
}

function stagedMutation(size: number) {
    return {
        applied: true,
        validation: {
            isValid: true,
            tool: 'native',
            errors: [],
            warnings: [],
        },
        nativeMutationPostconditionsVerified: true,
        identityBindings: [],
        stagedOutput: {
            receiptVersion: 2,
            artifactKind: 'pdf',
            path: '/tmp/staged-output.pdf',
            size,
            leaseId: 'staged-save-lease',
            revision: null,
            fileIdentity: {
                platform: 'posix',
                deviceId: '1',
                inode: '2',
            },
            validations: {
                structureCheck: false,
                tailCheck: true,
                semanticCheck: false,
                fsynced: true,
            },
        },
    };
}

type TOpenEntryPoint = 'picker' | 'direct' | 'batch';

/** Each open runs under its own controller claim, as the shell's opens do. */
function invokeOpen(file: ReturnType<typeof createFacade>, entryPoint: TOpenEntryPoint, name: string) {
    file.document.claimOpen({ kind: 'open', target: null });
    if (entryPoint === 'picker') {
        return file.openFile();
    }
    if (entryPoint === 'direct') {
        return file.openFileDirect(requireDocumentRef(`/${name}.pdf`));
    }
    return file.openFileDirectBatch([requireDocumentRef(`/${name}.pdf`)]);
}

function installRacingResults(entryPoint: TOpenEntryPoint) {
    const stale = Promise.withResolvers<TOpenFileResult>();
    const fresh = pdfResult('fresh');
    const implementation = async (value?: string | string[]) => {
        const path = Array.isArray(value) ? value[0] : value;
        return path?.includes('fresh') ? fresh : stale.promise;
    };
    if (entryPoint === 'picker') {
        mocks.picker.mockImplementationOnce(() => stale.promise).mockResolvedValueOnce(fresh);
    } else if (entryPoint === 'direct') {
        mocks.direct.mockImplementation(implementation);
    } else {
        mocks.batch.mockImplementation(implementation);
    }
    return stale;
}

describe('usePdfFile façade', () => {
    beforeEach(() => {
        vi.clearAllMocks();
        mocks.hasElectronApi.mockReturnValue(true);
        mocks.stat.mockResolvedValue({ size: PDF_BYTES.byteLength });
        mocks.read.mockResolvedValue(PDF_BYTES);
        mocks.readRange.mockResolvedValue(new Uint8Array());
        mocks.write.mockResolvedValue(true);
        mocks.cleanup.mockResolvedValue(undefined);
        mocks.retainRevisions.mockResolvedValue(undefined);
        mocks.getRevision.mockResolvedValue({
            version: 1,
            documentRef: '/tmp/work.pdf',
            authority: 'electron-working-copy',
            contentRevision: 1,
            mintedAt: 1,
            token: 'revision-token',
        });
        mocks.analyzeConformance.mockResolvedValue({
            isSigned: false,
            isEncrypted: false,
            isTagged: false,
            pdfaLevel: null,
            hasAcroForm: false,
            hasXfa: false,
            canIncrementalSave: true,
            saveRestrictions: [],
        });
    });

    it.each(['blob', 'path'])('commits the saved replacement while previous-copy cleanup is pending (source: %s)', async (sourceKind) => {
        // Only the browser backend replaces its working copy on Save As.
        mocks.hasElectronApi.mockReturnValue(false);
        mocks.getRevision.mockImplementation(async (path: string) => ({
            version: 1,
            documentRef: path,
            authority: 'electron-working-copy',
            contentRevision: 1,
            mintedAt: 1,
            token: path === '/tmp/saved-working.pdf' ? 'saved-revision' : 'opened-revision',
        }));
        const file = createFacade();
        await file.openFile(pdfResult('save-cleanup'));
        file.isDirty.value = true;
        if (sourceKind === 'path') {
            file.pdfSrc.value = {
                kind: 'path',
                path: requireDocumentRef('/tmp/save-cleanup.pdf'),
                size: PDF_BYTES.byteLength,
            };
        }
        const loadedSource = file.pdfSrc.value;
        const cleanup = Promise.withResolvers<undefined>();
        const dependencyPublication = Promise.withResolvers<{ size: number }>();
        mocks.saveAs.mockResolvedValueOnce('browser://documents/saved.pdf');
        mocks.cloneWorkingCopy.mockResolvedValueOnce('/tmp/saved-working.pdf');
        mocks.cleanup.mockImplementation((path) => (path === '/tmp/save-cleanup.pdf' ? cleanup.promise : Promise.resolve()));
        mocks.stat.mockImplementation((path) =>
            path === '/tmp/saved-working.pdf' && file.workingCopyPath.value === path
                ? dependencyPublication.promise
                : Promise.resolve({ size: PDF_BYTES.byteLength }),
        );
        try {
            const saved = file.saveWorkingCopyAs(undefined, { preserveLoadedSource: true });
            await vi.waitFor(() => {
                expect(file.originalPath.value).toBe('browser://documents/saved.pdf');
                expect(file.isDirty.value).toBe(false);
            });
            await expect(saved).resolves.toMatchObject({
                success: true,
                outPath: 'browser://documents/saved.pdf',
            });
            expect(file.workingCopyPath.value).toBe('/tmp/saved-working.pdf');
            expect(file.documentRevisionInfo.value?.documentRef).toBe('/tmp/saved-working.pdf');
            expect(file.documentRevisionToken.value).toBe('saved-revision');
            expect(file.pdfSrc.value).not.toBe(loadedSource);
            expect(file.pdfReloadSrc.value).toBe(file.pdfSrc.value);
            expect(file.pdfData.value).toEqual(PDF_BYTES);
        } finally {
            dependencyPublication.resolve({ size: PDF_BYTES.byteLength });
            cleanup.resolve(undefined);
        }
    });

    it('keeps the active working copy intact and preserves externalWriteCommitted=true when browser Save As fails creating the replacement working copy', async () => {
        mocks.hasElectronApi.mockReturnValue(false);
        const file = createFacade();
        await file.openFile(pdfResult('browser-save-as-keep-working'));
        const activeWorkingCopy = file.workingCopyPath.value;
        mocks.saveAs.mockResolvedValueOnce('browser://documents/saved-copy.pdf');
        mocks.cloneWorkingCopy.mockRejectedValueOnce(new Error('OPFS quota exceeded'));

        const result = await file.saveWorkingCopyAs();

        expect(result.success).toBe(false);
        expect(file.workingCopyPath.value).toBe(activeWorkingCopy);
        expect(mocks.cleanup).not.toHaveBeenCalledWith(activeWorkingCopy);
        expect(result.failure?.cause).toBeInstanceOf(SavePublicationError);
        expect((result.failure?.cause as SavePublicationError).externalWriteCommitted).toBe(true);
    });

    it('refuses to save over an original another program changed instead of saving a copy', async () => {
        const file = createFacade();
        await file.openFile(pdfResult('changed-on-disk'));
        file.isDirty.value = true;
        mocks.analyzeConformance.mockRejectedValue(
            new Error(
                "Error invoking remote method 'pdf:analyzeConformance': WorkingCopyMaterializationError: The original document changed after it was opened",
            ),
        );

        await expect(
            file.trySavePdfNativeMutations(
                {
                    bookmarks: {
                        totalPages: 1,
                        untitledLabel: 'Untitled',
                        items: [],
                    },
                },
                {
                    saveMode: 'rewrite',
                    modifiedAt: requirePdfDateString('D:20261008000000Z'),
                    expectedWorkingPath: file.workingCopyPath.value,
                },
            ),
        ).resolves.toMatchObject({
            success: false,
            didSaveAs: false,
            failure: { reason: 'original-changed' },
        });
        expect(mocks.nativeApply).not.toHaveBeenCalled();
        expect(mocks.nativeCommit).not.toHaveBeenCalled();
        expect(mocks.saveAs).not.toHaveBeenCalled();
        expect(file.isDirty.value).toBe(true);
    });

    it.each(['returned', 'thrown'] as const)('retains a %s native refusal without clearing the open document', async (kind) => {
        const file = createFacade();
        await file.openFile(pdfResult('native-refusal'));
        const message = 'ENOSPC: no space left on device';
        const cause = {
            code: 'io' as const,
            message,
        };
        mocks.nativeApply.mockImplementationOnce(async () => {
            if (kind === 'thrown') {
                throw new Error(message);
            }
            return {
                applied: false,
                validation: null,
                error: cause,
            };
        });
        const originalPath = file.originalPath.value;
        const workingPath = file.workingCopyPath.value;
        await expect(
            file.trySavePdfNativeMutations(
                {
                    bookmarks: {
                        totalPages: 1,
                        untitledLabel: 'Untitled',
                        items: [],
                    },
                },
                {
                    saveMode: 'incremental',
                    modifiedAt: requirePdfDateString('D:20261008000000Z'),
                    expectedWorkingPath: workingPath,
                },
            ),
        ).resolves.toMatchObject({
            success: false,
            failure: {
                channel: 'native',
                reason: 'write-failed',
                message,
                cause: kind === 'thrown' ? expect.any(Error) : cause,
            },
        });
        expect(file.originalPath.value).toBe(originalPath);
        expect(file.workingCopyPath.value).toBe(workingPath);
        expect(file.error.value).toBeNull();
    });

    it.each([undefined, '/documents/original.pdf.evb-transition-native.bak'])(
        'retains a native changed-original failure and kept path %s without clearing edits',
        async (keptFilePath) => {
            const file = createFacade();
            await file.openFile(pdfResult('changed-original'));
            mocks.nativeApply.mockResolvedValueOnce({
                applied: false,
                validation: null,
                reason: 'original-changed',
                ...(keptFilePath ? { keptFilePath } : {}),
            });
            const originalPath = file.originalPath.value;
            const workingPath = file.workingCopyPath.value;
            file.isDirty.value = true;

            await expect(
                file.trySavePdfNativeMutations(
                    {
                        bookmarks: {
                            totalPages: 1,
                            untitledLabel: 'Untitled',
                            items: [],
                        },
                    },
                    {
                        saveMode: 'incremental',
                        modifiedAt: requirePdfDateString('D:20261008000000Z'),
                        expectedWorkingPath: workingPath,
                    },
                ),
            ).resolves.toMatchObject({
                success: false,
                failure: {
                    reason: 'original-changed',
                    ...(keptFilePath ? { keptFilePath } : {}),
                },
            });
            expect(file.originalPath.value).toBe(originalPath);
            expect(file.workingCopyPath.value).toBe(workingPath);
            expect(file.isDirty.value).toBe(true);
            expect(file.error.value).toBeNull();
        },
    );

    it('keeps the active working copy when its replacement fails to load', async () => {
        const file = createFacade();
        await file.openFile(pdfResult('active'));
        mocks.stat.mockImplementation(async (path: string) => {
            if (path === '/tmp/failed.pdf') {
                throw new Error('read failed');
            }
            return { size: PDF_BYTES.byteLength };
        });

        await expect(file.openFile(pdfResult('failed'))).resolves.toMatchObject({ status: 'failed' });
        expect(file.workingCopyPath.value).toBe('/tmp/active.pdf');
        expect(mocks.cleanup).not.toHaveBeenCalledWith('/tmp/active.pdf');
    });

    it.each(['picker', 'direct', 'batch'] as const)('fences a stale %s result behind the newest open claim', async (entryPoint) => {
        const stale = installRacingResults(entryPoint);
        const file = createFacade();

        const staleOpen = invokeOpen(file, entryPoint, 'stale');
        await expect(invokeOpen(file, entryPoint, 'fresh')).resolves.toMatchObject({ status: 'opened' });
        stale.resolve(pdfResult('stale'));
        await expect(staleOpen).resolves.toMatchObject({ status: 'stale' });

        expect(file.workingCopyPath.value).toBe('/tmp/fresh.pdf');
        expect(file.originalPath.value).toBe('/fresh.pdf');
        expect(file.pdfSrc.value).toMatchObject({
            kind: 'path',
            path: '/tmp/fresh.pdf',
            size: PDF_BYTES.byteLength,
            revision: 'revision-token',
        });
        expect(file.pdfData.value).toBeNull();
        expect(mocks.cleanup).toHaveBeenCalledWith('/tmp/stale.pdf');
        expect(mocks.cleanup).not.toHaveBeenCalledWith('/tmp/fresh.pdf');
    });

    it.each([true, false])('cleans the owned working copy and resets projections on close (desktop=%s)', async (desktop) => {
        mocks.hasElectronApi.mockReturnValue(desktop);
        const file = createFacade();
        await file.openFile(pdfResult('owned'));
        file.isDirty.value = true;
        file.error.value = 'old error';

        await file.closeFile();

        expect(mocks.cleanup).toHaveBeenCalledWith('/tmp/owned.pdf');
        expect(file).toMatchObject({
            error: { value: null },
            fileName: { value: null },
            isDirty: { value: false },
            originalPath: { value: null },
            pdfConformanceProfile: { value: null },
            pdfData: { value: null },
            pdfSrc: { value: null },
            pendingDjvu: { value: null },
            workingCopyPath: { value: null },
        });
    });

    it.each([
        { desktop: true, size: PDF_BYTES.byteLength, growth: 0 },
        { desktop: true, size: 32 * 1024 * 1024, growth: 4096 },
        { desktop: true, size: 32 * 1024 * 1024, growth: 0 },
        { desktop: false, size: 32 * 1024 * 1024, growth: 4096 },
    ])('adopts a path-backed mutation (desktop=$desktop, size=$size, growth=$growth)', async ({ desktop, size, growth }) => {
        mocks.hasElectronApi.mockReturnValue(desktop);
        mocks.stat.mockResolvedValue({ size });
        const file = createFacade();
        await file.openFile(pdfResult('large-mutation'));
        const loaded = file.pdfSrc.value;
        const path = file.workingCopyPath.value;
        expect(loaded).toMatchObject({ kind: 'path', path, size });
        const original = { ...loaded };
        const staged = stagedMutation(size + growth);
        mocks.nativeApply.mockResolvedValueOnce(staged);
        mocks.nativeCommit.mockImplementationOnce(async () => {
            mocks.getRevision.mockResolvedValue({
                version: 1,
                documentRef: path,
                authority: desktop ? 'electron-working-copy' : 'browser-document-store',
                contentRevision: 2,
                mintedAt: 2,
                token: 'saved-revision',
            });
            // The store can publish the committed revision before the IPC reply.
            file.documentRevisionInfo.value = await mocks.getRevision(path);
            mocks.stat.mockResolvedValue({ size: size + growth });
            return { applied: true, validation: staged.validation };
        });

        const result = await file.trySavePdfNativeMutations(
            { bookmarks: { totalPages: 1, untitledLabel: 'Untitled', items: [] } },
            {
                preserveLoadedSource: true,
                saveMode: 'incremental',
                modifiedAt: requirePdfDateString('D:20261008000000Z'),
                expectedWorkingPath: path,
            },
        );
        expect(result).toMatchObject({ success: true, adoption: expect.any(Promise) });
        expect(file.admittedIntents.at(-1)).toBe('adopt-preserved');
        expect(file.pdfSrc.value).not.toBe(loaded);
        expect(file.pdfSrc.value).toEqual({ kind: 'path', path, size: size + growth, revision: 'saved-revision' });
        expect(file.pdfReloadSrc.value).toBe(file.pdfSrc.value);
        expect(file.documentRevisionToken.value).toBe('saved-revision');
        expect(loaded).toEqual(original);
        expect(mocks.read).not.toHaveBeenCalled();
    });

    it('keeps a refused native save dirty and reopens the committed working revision for Save As', async () => {
        const file = createFacade();
        await file.openFile(pdfResult('write-refused'));
        const path = file.workingCopyPath.value;
        file.isDirty.value = true;
        mocks.nativeApply.mockResolvedValueOnce(stagedMutation(PDF_BYTES.byteLength));
        mocks.nativeCommit.mockImplementationOnce(async () => {
            const revision = { ...file.documentRevisionInfo.value, token: 'unpublished', contentRevision: 2 };
            mocks.getRevision.mockResolvedValue(revision);
            file.documentRevisionInfo.value = await mocks.getRevision(path);
            return { applied: false, validation: null, externalWriteCommitted: false, error: { code: 'io', message: 'EACCES' } };
        });

        const result = await file.trySavePdfNativeMutations(
            { bookmarks: { totalPages: 1, untitledLabel: 'Untitled', items: [] } },
            {
                preserveLoadedSource: true,
                saveMode: 'incremental',
                modifiedAt: requirePdfDateString('D:20261008000000Z'),
                expectedWorkingPath: path,
            },
        );

        expect(result).toMatchObject({ success: false, failure: { reason: 'write-failed', message: 'EACCES' } });
        expect(file.isDirty.value).toBe(true);
        expect(file.pdfSrc.value).toMatchObject({ kind: 'path', path, revision: 'unpublished' });
        expect(file.pdfReloadSrc.value).toBe(file.pdfSrc.value);
        expect(file.admittedIntents.at(-1)).toBe('adopt-preserved');
    });

    it('publishes non-preserved adopt when a path-backed save does not preserve the loaded source', async () => {
        const size = 32 * 1024 * 1024;
        mocks.stat.mockResolvedValue({ size });
        const file = createFacade();
        await file.openFile(pdfResult('large-non-preserved'));
        const path = file.workingCopyPath.value;
        mocks.getRevision.mockResolvedValue({
            version: 1,
            documentRef: path,
            authority: 'electron-working-copy',
            contentRevision: 2,
            mintedAt: 2,
            token: 'rewritten-revision',
        });

        const result = await file.saveWorkingCopy({ preserveLoadedSource: false });

        expect(result).toMatchObject({ success: true, adoption: expect.any(Promise) });
        expect(file.admittedIntents.at(-1)).toBe('adopt');
        expect(file.pdfSrc.value).toEqual({ kind: 'path', path, size, revision: 'rewritten-revision' });
    });

    it('returns validated text box bindings when the copy picker cancels after committing the append', async () => {
        const file = createFacade();
        await file.openFile(pdfResult('cancel-text-box'));
        const path = file.workingCopyPath.value;
        const identityBindings = [{ annotationId: 'fresh', pdfRef: '50 0 R' }];
        mocks.nativeApply.mockResolvedValueOnce({ ...stagedMutation(PDF_BYTES.byteLength), identityBindings });
        mocks.nativeCommit.mockImplementationOnce(async () => {
            mocks.getRevision.mockResolvedValue({
                version: 1,
                documentRef: path,
                authority: 'browser-document-store',
                contentRevision: 2,
                mintedAt: 2,
                token: 'saved-revision',
            });
            file.documentRevisionInfo.value = await mocks.getRevision(path);
            throw new DOMException('Save a copy cancelled', 'AbortError');
        });
        const result = await file.trySavePdfNativeMutations(
            {
                textBoxes: [
                    {
                        stableKey: 'fresh',
                        pageIndex: requirePageIndex(0),
                        text: 'Saved once',
                        rect: [1, 2, 30, 40],
                        rotation: 0,
                        fontSize: 12,
                        color: [0, 0, 0],
                    },
                ],
            },
            {
                saveMode: 'incremental',
                modifiedAt: requirePdfDateString('D:20261008000000Z'),
                expectedWorkingPath: path,
            },
        );
        expect(result).toMatchObject({ success: false, abortReason: 'cancelled', materializedIdentityBindings: identityBindings });
        expect(result?.failure).toBeUndefined();
        expect(file.documentRevisionToken.value).toBe('saved-revision');
    });

    it('treats dismissal of a copy picker on ordinary Save as cancellation, not a write failure', async () => {
        const file = createFacade();
        await file.openFile(pdfResult('cancel-copy'));
        const initial = file.workingCopyPath.value;
        saveStructured.mockResolvedValueOnce({ ok: false, reason: 'user-canceled', validation: null, externalWriteCommitted: false });
        const result = await file.saveWorkingCopy();
        expect(result).toMatchObject({ success: false, abortReason: 'cancelled', didSaveAs: false });
        expect(result.failure).toBeUndefined();
        expect(file.workingCopyPath.value).toBe(initial);
    });

    it('keeps the loaded path reader when the saved revision is unchanged', async () => {
        mocks.stat.mockResolvedValue({ size: 32 * 1024 * 1024 });
        const file = createFacade();
        await file.openFile(pdfResult('large-unchanged'));
        const loaded = file.pdfSrc.value;
        expect(loaded).toMatchObject({ kind: 'path' });
        const result = await file.saveWorkingCopy({ preserveLoadedSource: true });
        expect(result.success).toBe(true);
        expect(result.adoption).toBeUndefined();
        expect(file.pdfSrc.value).toBe(loaded);
        expect(mocks.read).not.toHaveBeenCalled();
    });

    it('preserves immutable browser bytes across an in-place save that changes the working copy', async () => {
        mocks.hasElectronApi.mockReturnValue(false);
        const file = createFacade();
        await file.openFile(pdfResult('small-mutation'));
        const loaded = file.pdfSrc.value;
        expect(loaded).toBeInstanceOf(Blob);
        mocks.getRevision.mockResolvedValue({
            version: 1,
            documentRef: file.workingCopyPath.value,
            authority: 'electron-working-copy',
            contentRevision: 2,
            mintedAt: 2,
            token: 'saved-revision',
        });
        const result = await file.saveWorkingCopy({ preserveLoadedSource: true });
        expect(result.success).toBe(true);
        expect(result.adoption).toBeUndefined();
        expect(file.pdfSrc.value).toBe(loaded);
        expect(file.pdfReloadSrc.value).toMatchObject({ kind: 'path', revision: 'saved-revision' });
    });

    it('finishes a staged Save As while its staging lease cleanup is pending', async () => {
        const file = createFacade();
        await file.openFile(pdfResult('staged-save-cleanup'));
        file.isDirty.value = true;
        const cleanup = Promise.withResolvers<boolean>();
        mocks.nativeApply.mockResolvedValueOnce(stagedMutation(PDF_BYTES.byteLength));
        mocks.saveAs.mockResolvedValueOnce('/saved-staged.pdf');
        mocks.releaseStaged.mockReturnValueOnce(cleanup.promise);
        let completed = false;
        try {
            const saved = file
                .trySavePdfNativeMutations(
                    {
                        bookmarks: {
                            totalPages: 1,
                            untitledLabel: 'Untitled',
                            items: [],
                        },
                    },
                    {
                        saveMode: 'save_as_rewrite',
                        modifiedAt: requirePdfDateString('D:20261008000000Z'),
                    },
                )
                .then((result) => {
                    completed = true;
                    return result;
                });
            await vi.waitFor(() => expect(completed).toBe(true));
            await expect(saved).resolves.toMatchObject({
                success: true,
                outPath: '/saved-staged.pdf',
            });
            expect(file.workingCopyPath.value).toBe('/tmp/staged-save-cleanup.pdf');
            expect(file.isDirty.value).toBe(false);
            expect(file.pdfSrc.value).toMatchObject({ kind: 'path', path: '/tmp/staged-save-cleanup.pdf', size: PDF_BYTES.byteLength });
            expect(file.pdfData.value).toBeNull();
        } finally {
            cleanup.resolve(true);
        }
    });

    it('persists openingPage-only native mutations instead of treating the mutation set as empty', async () => {
        const file = createFacade();
        await file.openFile(pdfResult('opening-page-only'));
        const path = file.workingCopyPath.value;
        const staged = stagedMutation(PDF_BYTES.byteLength + 128);
        mocks.nativeApply.mockResolvedValueOnce(staged);
        mocks.nativeCommit.mockResolvedValueOnce({ applied: true, validation: staged.validation });

        const result = await file.trySavePdfNativeMutations(
            { openingPage: { totalPages: 3, pageIndex: requirePageIndex(1) } },
            {
                preserveLoadedSource: true,
                saveMode: 'rewrite',
                modifiedAt: requirePdfDateString('D:20261008000000Z'),
                expectedWorkingPath: path,
            },
        );

        expect(mocks.nativeApply).toHaveBeenCalledWith(
            path,
            { openingPage: { totalPages: 3, pageIndex: requirePageIndex(1) } },
            requirePdfDateString('D:20261008000000Z'),
            expect.any(Object),
        );
        expect(mocks.nativeCommit).toHaveBeenCalledOnce();
        expect(result).toMatchObject({ success: true });
    });
});
