import {afterEach, beforeEach, describe, expect, it, vi} from 'vitest';
import {effectScope, ref} from 'vue';
import {requireDocumentRef} from '@contracts/documentRef';
import type * as PlatformDocuments from '@app/utils/platformDocuments';
import {useWorkspaceExport} from '@app/modules/workspace-shell/composables/useWorkspaceExport';

// Every key reads back with its parameters, plural ones included.
vi.mock('@app/composables/useTypedI18n', () => ({
    useTypedI18n: () => ({
        t: (key: string, params?: unknown) => (params === undefined ? key : `${key}:${JSON.stringify(params)}`),
    }),
}));
const imageExportMocks = vi.hoisted(() => ({
    exportPdfToImages: vi.fn(),
}));
vi.mock('@app/utils/platformDocuments', async (importOriginal) => ({
    ...(await importOriginal<typeof PlatformDocuments>()),
    getImageExportCapability: () => ({
        exportPdfToImages: imageExportMocks.exportPdfToImages,
        cancelExport: async () => ({canceled: true}),
        onProgress: () => () => undefined,
    }),
    getDocumentWorkingCopyCapability: () => ({
        cleanupFile: async () => undefined,
        createWorkingCopyFromPath: async () => WORKING_COPY,
    }),
}));

const WORKING_COPY = requireDocumentRef('/tmp/export.pdf');

describe('an image export outcome', () => {
    const toastAdd = vi.fn();
    let scope!: ReturnType<typeof effectScope>;
    let exportWorkflow!: ReturnType<typeof useWorkspaceExport>;

    beforeEach(() => {
        vi.stubGlobal('useToast', () => ({add: toastAdd}));
        scope = effectScope();
        exportWorkflow = scope.run(() =>
            useWorkspaceExport({
                workingCopyPath: ref(WORKING_COPY),
                exportTargets: {
                    imageTarget: ref({sourceKind: 'pdf', sourcePath: WORKING_COPY, requiresFreshWorkingCopy: false}),
                    multiPageTiffTarget: ref(null),
                },
                totalPages: ref(3),
            }),
        )!;
    });

    afterEach(() => {
        scope.stop();
        toastAdd.mockReset();
        imageExportMocks.exportPdfToImages.mockReset();
        vi.unstubAllGlobals();
    });

    async function exportPages(result: unknown) {
        const finished = Promise.withResolvers<unknown>();
        imageExportMocks.exportPdfToImages.mockReturnValue(finished.promise);
        const exporting = exportWorkflow.handleExportImages([1, 2]);
        exportWorkflow.handleExportScopeDialogSubmit({pageNumbers: [1, 2]});
        await vi.waitFor(() => {
            expect(imageExportMocks.exportPdfToImages).toHaveBeenCalledOnce();
        });
        // While it runs, the document's activity shows it.
        expect(exportWorkflow.runningExport.value).toEqual({kind: 'images', pageCount: 2, phase: 'rendering'});
        finished.resolve(result);
        await exporting;
    }

    it('ends its activity and tells the export succeeded', async () => {
        await exportPages({success: true, outputPaths: ['/out/page-1.png', '/out/page-2.png']});
        expect(exportWorkflow.runningExport.value).toBeNull();
        expect(toastAdd).toHaveBeenCalledExactlyOnceWith({
            color: 'success',
            title: 'export.successImages',
            description: 'export.pageCount:{"count":2}',
        });
    });

    it('ends its activity and tells the export failed', async () => {
        await exportPages({success: false, error: 'Disk full'});
        expect(exportWorkflow.runningExport.value).toBeNull();
        expect(toastAdd).toHaveBeenCalledOnce();
        expect(toastAdd.mock.calls[0]![0]).toMatchObject({title: 'errors.export.images'});
    });
});
