import {afterEach, describe, expect, it, vi} from 'vitest';
import {effectScope, ref} from 'vue';
import {requireDocumentRef} from '@contracts/documentRef';
import type {IPdfPrintLayoutReportEvent} from '@contracts/electronApiDocuments';

const mocks = vi.hoisted(() => ({
    toastAdd: vi.fn((_opts?: Record<string, unknown>) => ({id: 'toast-1'})),
    toastRemove: vi.fn(),
    presentFailureToast: vi.fn(),
    printPdfPath: vi.fn(),
    cancelPdfPrint: vi.fn(async () => ({canceled: true})),
    onNativePrintDialogOpened: vi.fn(() => () => undefined),
    layoutReportListener: null as ((event: IPdfPrintLayoutReportEvent) => void) | null,
}));

vi.mock('@app/composables/useTypedI18n', () => ({
    useTypedI18n: () => ({
        t: (key: string, params?: Record<string, unknown>) => (params ? `${key}:${JSON.stringify(params)}` : key),
    }),
}));

vi.mock('@app/composables/useFailureToast', () => ({
    useFailureToast: () => ({
        presentFailureToast: mocks.presentFailureToast,
    }),
}));

vi.mock('@app/utils/platformDocuments', () => ({
    getDocumentPdfCapability: () => ({
        printPdfPath: mocks.printPdfPath,
        cancelPdfPrint: mocks.cancelPdfPrint,
        onNativePrintDialogOpened: mocks.onNativePrintDialogOpened,
        onPrintLayoutReport: (callback: (event: IPdfPrintLayoutReportEvent) => void) => {
            mocks.layoutReportListener = callback;
            return () => {
                if (mocks.layoutReportListener === callback) {
                    mocks.layoutReportListener = null;
                }
            };
        },
    }),
    isNativePrintCapabilityUnavailable: () => false,
}));

vi.mock('@app/modules/pdf-viewer/public', () => ({
    isPathPdfSource: (source: unknown) => typeof source === 'object' && source !== null && 'kind' in source && source.kind === 'path',
}));

vi.stubGlobal('useToast', () => ({
    add: mocks.toastAdd,
    remove: mocks.toastRemove,
}));

import {useWorkspacePrint} from '@app/modules/workspace-shell/composables/useWorkspacePrint';

describe('useWorkspacePrint pre-dialog omitted-annotation warnings', () => {
    afterEach(() => {
        vi.clearAllMocks();
        mocks.layoutReportListener = null;
    });

    it('shows the omitted-annotations toast before printPdfPath resolves and does not double-toast on completion', async () => {
        const pendingPrint = Promise.withResolvers<{
            success: boolean;
            layoutReport: IPdfPrintLayoutReportEvent['layoutReport'];
        }>();
        let capturedRequestId: IPdfPrintLayoutReportEvent['requestId'] | undefined;
        mocks.printPdfPath.mockImplementationOnce(
            async (_path, _fileName, options?: {requestId?: IPdfPrintLayoutReportEvent['requestId']}) => {
                capturedRequestId = options?.requestId;
                return pendingPrint.promise;
            },
        );

        const scope = effectScope();
        let printApi!: ReturnType<typeof useWorkspacePrint>;
        scope.run(() => {
            const path = requireDocumentRef('/tmp/annotated.pdf');
            printApi = useWorkspacePrint({
                totalPages: ref(2),
                sourcePdf: ref({kind: 'path', path, size: 1024}),
                workingCopyPath: ref(path),
                fileName: ref('annotated.pdf'),
                hasPendingUnsavedChanges: ref(false),
                getPrintableSourceData: vi.fn(async () => null),
            });
        });

        const submitPromise = printApi.handlePrintDialogSubmit({
            viewMode: 'facing',
            orientation: 'auto',
        });

        await vi.waitFor(() => {
            expect(mocks.printPdfPath).toHaveBeenCalledTimes(1);
            expect(mocks.layoutReportListener).not.toBeNull();
            expect(capturedRequestId).toBeDefined();
        });

        const layoutReport: IPdfPrintLayoutReportEvent['layoutReport'] = {
            omittedAnnotationCount: 3,
            warnings: [
                {
                    code: 'annotation-appearance-omitted',
                    pageNumber: 1,
                    annotationIndex: 2,
                    reason: 'unsupported-annotation',
                },
            ],
        };

        // Main emits the layout report before opening the OS print dialog (while printPdfPath is still pending).
        mocks.layoutReportListener!({requestId: capturedRequestId!, layoutReport});

        const warningCallsBeforeFinish = mocks.toastAdd.mock.calls.filter(([arg]) => arg?.title === 'print.omittedAnnotationsTitle');
        expect(warningCallsBeforeFinish).toHaveLength(1);
        expect(warningCallsBeforeFinish[0]?.[0]).toMatchObject({
            color: 'warning',
            title: 'print.omittedAnnotationsTitle',
            description: 'print.omittedAnnotationsDescription:{"count":3}',
        });

        // Resolving printPdfPath with the same layoutReport must NOT emit a duplicate warning toast.
        pendingPrint.resolve({success: true, layoutReport});
        await submitPromise;

        const warningCallsAfterFinish = mocks.toastAdd.mock.calls.filter(([arg]) => arg?.title === 'print.omittedAnnotationsTitle');
        expect(warningCallsAfterFinish).toHaveLength(1);
        scope.stop();
    });
});
