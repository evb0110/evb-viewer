import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { effectScope, nextTick, ref, type Ref } from 'vue';
import { requireDocumentRef, type TDocumentRef } from '@contracts/documentRef';
import { requireDocumentRevisionToken, type TDocumentRevisionToken } from '@contracts/documentRevision';
import type { IImageExportLocal, IImageExportProgress } from '@contracts/imageExportPlatformFeature';
import type * as PlatformDocuments from '@app/utils/platformDocuments';
import { useWorkspaceExport } from '@app/modules/workspace-shell/composables/useWorkspaceExport';
import { createWorkspaceDocumentController } from '@app/modules/workspace-shell/document-sessions/workspaceDocumentController';
import type { IWorkspaceDocumentDriverExportTarget } from '@app/modules/workspace-shell/viewers/workspaceDocumentDriver';

vi.mock('@app/composables/useTypedI18n', () => ({
    useTypedI18n: () => ({
        t: (key: string, params?: unknown) => (params === undefined ? key : `${key}:${JSON.stringify(params)}`),
    }),
}));

type TExportCall = [TDocumentRef, number[] | undefined, string, string, IImageExportLocal | undefined];

// The platform as each test sets it up: desktop (cancel by request id, revision pins) or the browser (neither).
const platform = vi.hoisted(() => ({
    exportPdfToImages: vi.fn(),
    exportPdfToMultiPageTiff: vi.fn(),
    cancelExport: undefined as undefined | ReturnType<typeof vi.fn>,
    pinDocumentRevision: undefined as undefined | ReturnType<typeof vi.fn>,
    releasePinnedDocumentRevision: undefined as undefined | ReturnType<typeof vi.fn>,
    createWorkingCopyFromPath: vi.fn(),
    cleanupFile: vi.fn(async () => undefined),
    progressListener: null as null | ((progress: IImageExportProgress) => void),
}));
vi.mock('@app/utils/platformDocuments', async (importOriginal) => ({
    ...(await importOriginal<typeof PlatformDocuments>()),
    getImageExportCapability: () => ({
        exportPdfToImages: platform.exportPdfToImages,
        exportPdfToMultiPageTiff: platform.exportPdfToMultiPageTiff,
        ...(platform.cancelExport ? { cancelExport: platform.cancelExport } : {}),
        onProgress: (listener: (progress: IImageExportProgress) => void) => {
            platform.progressListener = listener;
            return () => {
                if (platform.progressListener === listener) {
                    platform.progressListener = null;
                }
            };
        },
    }),
    getDocumentWorkingCopyCapability: () => ({
        cleanupFile: platform.cleanupFile,
        createWorkingCopyFromPath: platform.createWorkingCopyFromPath,
        ...(platform.pinDocumentRevision
            ? { pinDocumentRevision: platform.pinDocumentRevision, releasePinnedDocumentRevision: platform.releasePinnedDocumentRevision }
            : {}),
    }),
}));

const WORKING_COPY = requireDocumentRef('/managed/doc/document.pdf');
const PINNED = requireDocumentRef('/app-temp/pinned-revisions/pin.pdf');
const BROWSER_COPY = requireDocumentRef('/managed/copy/document.pdf');
const REVISION_1 = requireDocumentRevisionToken('revision-1');
const REVISION_2 = requireDocumentRevisionToken('revision-2');

function useDesktop() {
    platform.cancelExport = vi.fn(async () => ({ canceled: true }));
    platform.pinDocumentRevision = vi.fn(async () => PINNED);
    platform.releasePinnedDocumentRevision = vi.fn(async () => undefined);
}

describe('a raster export', () => {
    const toastAdd = vi.fn();
    let scope!: ReturnType<typeof effectScope>;
    let controller!: ReturnType<typeof createWorkspaceDocumentController>;
    let workingCopyPath!: Ref<TDocumentRef | null>;
    let revision!: Ref<TDocumentRevisionToken | null>;
    let hasUnsavedChanges!: Ref<boolean>;
    let ensureFresh!: ReturnType<typeof vi.fn<() => Promise<boolean>>>;
    let exportWorkflow!: ReturnType<typeof useWorkspaceExport>;

    function createExportWorkflow(
        target: IWorkspaceDocumentDriverExportTarget = {
            sourceKind: 'pdf',
            sourcePath: WORKING_COPY,
            requiresFreshWorkingCopy: true,
        },
    ) {
        const targetRef = ref<IWorkspaceDocumentDriverExportTarget | null>(target);
        exportWorkflow = scope.run(() =>
            useWorkspaceExport({
                workingCopyPath,
                exportTargets: { imageTarget: targetRef, multiPageTiffTarget: targetRef },
                documentRevisionToken: revision,
                totalPages: ref(3),
                hasUnsavedChanges,
                ensureWorkingCopyFreshForRead: ensureFresh,
                runWithDocumentOperationLease: controller.operationLease.runExclusive,
            }),
        )!;
    }

    /** Starts an export of `pages` and waits for the platform to receive it. */
    async function startExport(kind: 'images' | 'multipage-tiff', pages = [1, 2]) {
        const platformExport = kind === 'images' ? platform.exportPdfToImages : platform.exportPdfToMultiPageTiff;
        const finished = Promise.withResolvers<unknown>();
        platformExport.mockReturnValue(finished.promise);
        const exporting = kind === 'images' ? exportWorkflow.handleExportImages(pages) : exportWorkflow.handleExportMultiPageTiff(pages);
        exportWorkflow.handleExportScopeDialogSubmit({ pageNumbers: pages });
        await vi.waitFor(() => {
            expect(platformExport).toHaveBeenCalledOnce();
        });
        return { exporting, finished, call: platformExport.mock.calls[0] as TExportCall };
    }

    beforeEach(() => {
        vi.stubGlobal('useToast', () => ({ add: toastAdd }));
        scope = effectScope();
        controller = createWorkspaceDocumentController({ tabId: 'raster-export' });
        workingCopyPath = ref(WORKING_COPY);
        revision = ref(REVISION_1);
        hasUnsavedChanges = ref(false);
        ensureFresh = vi.fn(async () => true);
        platform.createWorkingCopyFromPath.mockResolvedValue(BROWSER_COPY);
    });

    afterEach(() => {
        scope.stop();
        toastAdd.mockReset();
        platform.exportPdfToImages.mockReset();
        platform.exportPdfToMultiPageTiff.mockReset();
        platform.createWorkingCopyFromPath.mockReset();
        platform.cleanupFile.mockClear();
        platform.cancelExport = undefined;
        platform.pinDocumentRevision = undefined;
        platform.releasePinnedDocumentRevision = undefined;
        vi.unstubAllGlobals();
    });

    describe('on desktop', () => {
        beforeEach(() => {
            useDesktop();
            createExportWorkflow();
        });

        it('pins the revision under a short lease, renders from the pin with the lease released, then releases the pin', async () => {
            const { exporting, finished, call } = await startExport('images');
            expect(platform.pinDocumentRevision).toHaveBeenCalledExactlyOnceWith(WORKING_COPY, REVISION_1);
            expect(call.slice(0, 2)).toEqual([PINNED, [1, 2]]);
            // The render holds no lease: Save, Undo and page operations do not wait for it.
            expect(controller.operationLease.activeKind.value).toBeNull();
            expect(exportWorkflow.runningExport.value).toEqual({ kind: 'images', pageCount: 2, phase: 'rendering' });
            expect(platform.releasePinnedDocumentRevision).not.toHaveBeenCalled();

            finished.resolve({ success: true, outputPaths: ['/out/page-1.jpg', '/out/page-2.jpg'] });
            await exporting;
            expect(platform.releasePinnedDocumentRevision).toHaveBeenCalledExactlyOnceWith(PINNED);
            expect(exportWorkflow.runningExport.value).toBeNull();
            expect(exportWorkflow.isExportInProgress.value).toBe(false);
            expect(toastAdd).toHaveBeenCalledExactlyOnceWith(expect.objectContaining({ color: 'success', title: 'export.successImages' }));
        });

        it('lets a turn queued during the render run at once', async () => {
            const { exporting, finished } = await startExport('images');
            await expect(controller.operationLease.runExclusive('save', async () => 'saved')).resolves.toBe('saved');
            finished.resolve({ success: true, outputPaths: [] });
            await exporting;
        });

        it('keeps the export when the document is edited and saved while it renders', async () => {
            const { exporting, finished } = await startExport('images');
            revision.value = REVISION_2;
            await nextTick();
            expect(platform.cancelExport).not.toHaveBeenCalled();
            finished.resolve({ success: true, outputPaths: ['/out/page-1.jpg', '/out/page-2.jpg'] });
            await exporting;
            expect(toastAdd).toHaveBeenCalledExactlyOnceWith(expect.objectContaining({ color: 'success' }));
        });

        it.each(['images', 'multipage-tiff'] as const)('cancels a %s export by its request id and releases the pin', async (kind) => {
            const { exporting, finished, call } = await startExport(kind);
            exportWorkflow.cancelExport();
            expect(platform.cancelExport).toHaveBeenCalledExactlyOnceWith(call[2]);
            expect(exportWorkflow.runningExport.value).toMatchObject({ canceling: true });
            // Told once: a second Cancel does nothing more.
            exportWorkflow.cancelExport();
            expect(platform.cancelExport).toHaveBeenCalledOnce();

            finished.resolve({ success: false, canceled: true });
            await exporting;
            expect(platform.releasePinnedDocumentRevision).toHaveBeenCalledExactlyOnceWith(PINNED);
            expect(exportWorkflow.runningExport.value).toBeNull();
            expect(toastAdd).not.toHaveBeenCalled();
        });

        it('releases the pin after a failed export and tells the failure', async () => {
            const { exporting, finished } = await startExport('multipage-tiff');
            finished.reject(new Error('Disk full'));
            await exporting;
            expect(platform.releasePinnedDocumentRevision).toHaveBeenCalledExactlyOnceWith(PINNED);
            expect(exportWorkflow.runningExport.value).toBeNull();
            expect(toastAdd).toHaveBeenCalledOnce();
            expect(toastAdd.mock.calls[0]![0]).toMatchObject({ title: 'errors.export.multiPageTiff' });
        });

        it('cancels the export when its document retires', async () => {
            const { exporting, finished, call } = await startExport('multipage-tiff');
            workingCopyPath.value = requireDocumentRef('/managed/other/document.pdf');
            await nextTick();
            expect(platform.cancelExport).toHaveBeenCalledExactlyOnceWith(call[2]);
            finished.resolve({ success: false, canceled: true });
            await exporting;
            expect(platform.releasePinnedDocumentRevision).toHaveBeenCalledExactlyOnceWith(PINNED);
            expect(toastAdd).not.toHaveBeenCalled();
        });

        it('cancels the export when its document context is disposed', async () => {
            const { exporting, finished, call } = await startExport('images');
            scope.stop();
            expect(platform.cancelExport).toHaveBeenCalledExactlyOnceWith(call[2]);
            finished.resolve({ success: false, canceled: true });
            await exporting;
            expect(platform.releasePinnedDocumentRevision).toHaveBeenCalledExactlyOnceWith(PINNED);
        });

        it('saves a dirty document first, without Cancel, then renders with Cancel', async () => {
            hasUnsavedChanges.value = true;
            const saved = Promise.withResolvers<boolean>();
            ensureFresh.mockReturnValueOnce(saved.promise);
            platform.exportPdfToImages.mockResolvedValue({ success: true, outputPaths: [] });
            const exporting = exportWorkflow.handleExportImages([1]);
            exportWorkflow.handleExportScopeDialogSubmit({ pageNumbers: [1] });
            await vi.waitFor(() => {
                expect(ensureFresh).toHaveBeenCalledOnce();
            });
            expect(exportWorkflow.runningExport.value).toEqual({ kind: 'images', pageCount: 1, phase: 'saving' });
            // The Save commits to the person's file: Cancel is not offered and does nothing.
            exportWorkflow.cancelExport();
            expect(exportWorkflow.runningExport.value).toEqual({ kind: 'images', pageCount: 1, phase: 'saving' });
            expect(platform.pinDocumentRevision).not.toHaveBeenCalled();

            hasUnsavedChanges.value = false;
            saved.resolve(true);
            await vi.waitFor(() => {
                expect(platform.exportPdfToImages).toHaveBeenCalledOnce();
            });
            await exporting;
            expect(platform.pinDocumentRevision).toHaveBeenCalledOnce();
            expect(toastAdd).toHaveBeenCalledExactlyOnceWith(expect.objectContaining({ color: 'success' }));
        });
    });

    describe('in the browser', () => {
        beforeEach(() => {
            createExportWorkflow();
        });

        it('pins the document only once the destination is chosen, under a short lease, and removes the copy after', async () => {
            const { exporting, finished, call } = await startExport('images');
            const [source, pages, , , local] = call;
            expect(source).toBe(WORKING_COPY);
            expect(pages).toEqual([1, 2]);
            // The destination picker runs first, inside the click's activation; nothing is copied yet.
            expect(platform.createWorkingCopyFromPath).not.toHaveBeenCalled();

            let leaseDuringPin: string | null = null;
            platform.createWorkingCopyFromPath.mockImplementationOnce(async () => {
                leaseDuringPin = controller.operationLease.activeKind.value;
                return BROWSER_COPY;
            });
            await expect(local!.pinSource!()).resolves.toBe(BROWSER_COPY);
            expect(leaseDuringPin).toBe('raster-export');
            expect(controller.operationLease.activeKind.value).toBeNull();
            expect(platform.cleanupFile).not.toHaveBeenCalledWith(BROWSER_COPY);

            finished.resolve({ success: true, outputPaths: [] });
            await exporting;
            expect(platform.cleanupFile).toHaveBeenCalledWith(BROWSER_COPY);
        });

        it.each(['images', 'multipage-tiff'] as const)('ends a %s export through its signal and removes the copy', async (kind) => {
            const { exporting, finished, call } = await startExport(kind);
            const local = call[4]!;
            await local.pinSource!();
            exportWorkflow.cancelExport();
            expect(local.signal!.aborted).toBe(true);
            finished.reject(new DOMException('Raster export was canceled.', 'AbortError'));
            await exporting;
            expect(platform.cleanupFile).toHaveBeenCalledWith(BROWSER_COPY);
            expect(exportWorkflow.runningExport.value).toBeNull();
            expect(toastAdd).not.toHaveBeenCalled();
        });

        it('leaves nothing to release when the destination picker is canceled', async () => {
            const { exporting, finished } = await startExport('images');
            finished.resolve({ success: false, canceled: true });
            await exporting;
            expect(platform.createWorkingCopyFromPath).not.toHaveBeenCalled();
            expect(platform.cleanupFile).not.toHaveBeenCalled();
            expect(toastAdd).not.toHaveBeenCalled();
        });

        it('passes known totalPages for All Pages without materializing pageNumbers and withholds Cancel once commit starts', async () => {
            const finished = Promise.withResolvers<{ success: boolean; canceled?: boolean; outputPaths?: string[] }>();
            platform.exportPdfToImages.mockReturnValueOnce(finished.promise);
            const exporting = exportWorkflow.handleExportImages();
            exportWorkflow.handleExportScopeDialogSubmit({});
            await vi.waitFor(() => {
                expect(platform.exportPdfToImages).toHaveBeenCalledOnce();
            });
            const [, pages, , , local] = platform.exportPdfToImages.mock.calls[0]!;
            expect(pages).toBeUndefined();
            expect(local?.totalPages).toBe(3);
            expect(exportWorkflow.runningExport.value?.phase).toBe('rendering');

            local?.onCommitStarted?.();
            expect(exportWorkflow.runningExport.value?.phase).toBe('committing');
            exportWorkflow.cancelExport();
            expect(local?.signal?.aborted).toBe(false);

            finished.resolve({ success: true, outputPaths: [] });
            await exporting;
            expect(toastAdd).toHaveBeenCalledExactlyOnceWith(expect.objectContaining({ color: 'success' }));
        });
    });

    it('withholds Cancel when desktop progress reports committing phase', async () => {
        useDesktop();
        createExportWorkflow();
        const { exporting, finished, call } = await startExport('images');
        const requestId = call[2]!;
        platform.progressListener!({
            requestId: requestId as IImageExportProgress['requestId'],
            format: 'images',
            phase: 'committing',
            processed: 2,
            total: 2,
            percent: 100,
            status: 'running',
        });
        expect(exportWorkflow.runningExport.value).toMatchObject({ phase: 'committing', canceling: false });
        exportWorkflow.cancelExport();
        expect(platform.cancelExport).not.toHaveBeenCalled();

        finished.resolve({ success: true, outputPaths: ['/out/page-1.jpg'] });
        await exporting;
        expect(toastAdd).toHaveBeenCalledExactlyOnceWith(expect.objectContaining({ color: 'success' }));
    });

    it('reads a DjVu source as it is, since nothing writes it', async () => {
        useDesktop();
        createExportWorkflow({ sourceKind: 'djvu', sourcePath: requireDocumentRef('/books/scan.djvu'), requiresFreshWorkingCopy: false });
        const { exporting, finished, call } = await startExport('images');
        expect(call[0]).toBe('/books/scan.djvu');
        expect(platform.pinDocumentRevision).not.toHaveBeenCalled();
        expect(ensureFresh).not.toHaveBeenCalled();
        finished.resolve({ success: true, outputPaths: [] });
        await exporting;
        expect(platform.releasePinnedDocumentRevision).not.toHaveBeenCalled();
    });
});
