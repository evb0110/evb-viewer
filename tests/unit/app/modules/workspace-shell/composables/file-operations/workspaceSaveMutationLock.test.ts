import { afterEach, describe, expect, it, vi } from 'vitest';
import { computed, effectScope, ref } from 'vue';
import { requireDocumentRef } from '@contracts/documentRef';
import type * as PlatformDocuments from '@app/utils/platformDocuments';
import { useWorkspaceExport } from '@app/modules/workspace-shell/composables/useWorkspaceExport';
import { createWorkspaceDocumentController } from '@app/modules/workspace-shell/document-sessions/workspaceDocumentController';
import {
    createDeferred,
    createDeps,
    useWorkspaceSaveServiceForTest,
} from '@tests/unit/app/modules/workspace-shell/composables/file-operations/workspaceSaveServiceFixture';

const imageExportMocks = vi.hoisted(() => ({
    exportPdfToImages: vi.fn(),
}));
vi.mock('@app/utils/platformDocuments', async (importOriginal) => ({
    ...(await importOriginal<typeof PlatformDocuments>()),
    getImageExportCapability: () => ({
        exportPdfToImages: imageExportMocks.exportPdfToImages,
        cancelExport: async () => ({ canceled: true }),
        onProgress: () => () => undefined,
    }),
    getDocumentWorkingCopyCapability: () => ({
        cleanupFile: async () => undefined,
        pinDocumentRevision: async () => PINNED,
        releasePinnedDocumentRevision: async () => undefined,
    }),
}));

const WORKING_COPY = requireDocumentRef('/tmp/work.pdf');
const PINNED = requireDocumentRef('/tmp/pinned-revisions/pin.pdf');

/** A document with an unsaved edit whose Save writes the working copy and leaves it clean. */
function createDirtyDocument(overrides: Parameters<typeof createDeps>[0] = {}) {
    const dirty = ref(true);
    const saveWorkingCopy = vi.fn(async () => {
        dirty.value = false;
        return {
            success: true,
            outPath: WORKING_COPY,
            saveMode: 'rewrite' as const,
            didSaveAs: false,
        };
    });
    const { deps } = createDeps({
        workingCopyPath: ref(WORKING_COPY),
        hasPendingUnsavedChanges: computed(() => dirty.value),
        saveWorkingCopy,
        ...overrides,
    });
    return { deps, dirty, saveWorkingCopy };
}

describe('the mutation lock at the Save entry', () => {
    afterEach(() => {
        imageExportMocks.exportPdfToImages.mockReset();
        vi.restoreAllMocks();
    });

    it('refuses a Save the user asks for while a job owns the document, and admits one its lease holder runs', async () => {
        const isMutationLocked = ref(true);
        const controller = createWorkspaceDocumentController({ tabId: 'locked-save' });
        const runExclusive = vi.spyOn(controller.operationLease, 'runExclusive');
        const { deps, saveWorkingCopy } = createDirtyDocument({
            isMutationLocked,
            runWithDocumentOperationLease: controller.operationLease.runExclusive,
        });
        const service = useWorkspaceSaveServiceForTest(deps);

        await expect(service.handleSave()).resolves.toBe(false);
        await expect(service.handleSaveAs()).resolves.toBe(false);
        await expect(service.handleRepairSave()).resolves.toBe(false);
        expect(runExclusive).not.toHaveBeenCalled();
        expect(saveWorkingCopy).not.toHaveBeenCalled();
        expect(service.canSave.value).toBe(true);

        // A job that holds the lease saves as part of its own turn.
        await expect(
            controller.operationLease.runExclusive('optimize-pdf', (holder) => service.handleSave(undefined, holder)),
        ).resolves.toBe(true);
        expect(saveWorkingCopy).toHaveBeenCalledOnce();
    });

    it('admits the Save once the job ends', async () => {
        const isMutationLocked = ref(true);
        const { deps, saveWorkingCopy } = createDirtyDocument({ isMutationLocked });
        const service = useWorkspaceSaveServiceForTest(deps);

        await expect(service.handleSave()).resolves.toBe(false);
        isMutationLocked.value = false;
        await expect(service.handleSave()).resolves.toBe(true);
        expect(saveWorkingCopy).toHaveBeenCalledOnce();
    });

    it('lets a dirty raster export save first, then leaves Save open while the export renders from its pin', async () => {
        const controller = createWorkspaceDocumentController({ tabId: 'raster-export' });
        const lease = controller.operationLease;
        // The document context locks commits for DOCX export's lease only; a raster export pins and lets go.
        const isMutationLocked = computed(() => lease.activeKind.value === 'docx-export');
        const { deps, dirty, saveWorkingCopy } = createDirtyDocument({
            isMutationLocked,
            runWithDocumentOperationLease: lease.runExclusive,
        });
        const scope = effectScope();
        const exported = createDeferred<{ success: true; outputPaths: string[] }>();
        imageExportMocks.exportPdfToImages.mockImplementation((source: string) => {
            expect(saveWorkingCopy).toHaveBeenCalledOnce();
            expect(source).toBe(PINNED);
            return exported.promise;
        });

        try {
            const { service, exportWorkflow } = scope.run(() => {
                const service = useWorkspaceSaveServiceForTest(deps);
                return {
                    service,
                    exportWorkflow: useWorkspaceExport({
                        workingCopyPath: deps.workingCopyPath,
                        exportTargets: {
                            imageTarget: ref({ sourceKind: 'pdf', sourcePath: WORKING_COPY, requiresFreshWorkingCopy: true }),
                            multiPageTiffTarget: ref(null),
                        },
                        documentRevisionToken: deps.documentRevisionToken,
                        totalPages: ref(3),
                        hasUnsavedChanges: dirty,
                        ensureWorkingCopyFreshForRead: service.saveForExternalRead,
                        runWithDocumentOperationLease: lease.runExclusive,
                    }),
                };
            })!;

            const exporting = exportWorkflow.handleExportImages([1]);
            exportWorkflow.handleExportScopeDialogSubmit({ pageNumbers: [1] });
            await vi.waitFor(() => {
                expect(imageExportMocks.exportPdfToImages).toHaveBeenCalledOnce();
            });
            expect(dirty.value).toBe(false);
            expect(lease.activeKind.value).toBeNull();
            expect(isMutationLocked.value).toBe(false);

            // An edit saved while the export renders commits at once instead of waiting for it.
            dirty.value = true;
            await expect(service.handleSave()).resolves.toBe(true);
            expect(saveWorkingCopy).toHaveBeenCalledTimes(2);
            expect(exportWorkflow.runningExport.value).toMatchObject({ phase: 'rendering' });

            exported.resolve({ success: true, outputPaths: [] });
            await exporting;
            expect(exportWorkflow.runningExport.value).toBeNull();
        } finally {
            scope.stop();
        }
    });
});
