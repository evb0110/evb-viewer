import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { effectScope, ref } from 'vue';
import { requireDocumentRef } from '@contracts/documentRef';
import type { TRequestId } from '@contracts/shared';

const mocks = vi.hoisted(() => ({
    toastAdd: vi.fn((_options?: Record<string, unknown>) => ({ id: 'toast' })),
    presentFailureToast: vi.fn(),
    printPdfPath: vi.fn(),
    cancelPdfPrint: vi.fn(async () => ({ canceled: true })),
    dialogOpenedListener: null as ((event: { requestId: TRequestId }) => void) | null,
}));

vi.mock('@app/composables/useTypedI18n', () => ({
    useTypedI18n: () => ({ t: (key: string) => key }),
}));
vi.mock('@app/composables/useFailureToast', () => ({
    useFailureToast: () => ({ presentFailureToast: mocks.presentFailureToast }),
}));
vi.mock('@app/utils/platformDocuments', () => ({
    getDocumentPdfCapability: () => ({
        printPdfPath: mocks.printPdfPath,
        cancelPdfPrint: mocks.cancelPdfPrint,
        onNativePrintDialogOpened: (callback: (event: { requestId: TRequestId }) => void) => {
            mocks.dialogOpenedListener = callback;
            return () => {
                mocks.dialogOpenedListener = null;
            };
        },
    }),
    isNativePrintCapabilityUnavailable: () => false,
}));
vi.mock('@app/modules/pdf-viewer/public/documentSession', () => ({
    isPathPdfSource: (source: unknown) => typeof source === 'object' && source !== null && 'kind' in source && source.kind === 'path',
}));

import { useWorkspacePrint } from '@app/modules/workspace-shell/composables/useWorkspacePrint';

describe('print preparation activity', () => {
    let scope!: ReturnType<typeof effectScope>;
    let print!: ReturnType<typeof useWorkspacePrint>;

    beforeEach(() => {
        vi.stubGlobal('useToast', () => ({ add: mocks.toastAdd, remove: vi.fn() }));
        scope = effectScope();
        const path = requireDocumentRef('/managed/print.pdf');
        print = scope.run(() =>
            useWorkspacePrint({
                totalPages: ref(2),
                sourcePdf: ref({ kind: 'path', path, size: 1024 }),
                workingCopyPath: ref(path),
                fileName: ref('print.pdf'),
                hasPendingUnsavedChanges: ref(false),
                getPrintableSourceData: vi.fn(async () => null),
            }),
        )!;
    });

    afterEach(() => {
        scope.stop();
        vi.clearAllMocks();
        mocks.dialogOpenedListener = null;
        vi.unstubAllGlobals();
    });

    /** Submits the print dialog and waits for the native print request. */
    async function startNativePrint() {
        const pending = Promise.withResolvers<{ success: boolean; canceled?: boolean }>();
        let requestId: TRequestId | undefined;
        mocks.printPdfPath.mockImplementationOnce(async (_path, _fileName, options?: { requestId?: TRequestId }) => {
            requestId = options?.requestId;
            return pending.promise;
        });
        print.handlePrintDialogOpenChange(true);
        const submitting = print.handlePrintDialogSubmit({ viewMode: 'single', orientation: 'auto' });
        await vi.waitFor(() => {
            expect(requestId).toBeDefined();
        });
        return { pending, submitting, requestId: requestId! };
    }

    it('shows preparation once the print dialog closes for the system one, and ends it when the system dialog opens', async () => {
        const { pending, submitting, requestId } = await startNativePrint();
        expect(print.printDialogOpen.value).toBe(false);
        expect(print.isPrintPreparationShown.value).toBe(true);

        // The system dialog took over: nothing is left to cancel here, though the print call is still pending.
        mocks.dialogOpenedListener!({ requestId });
        expect(print.isPrintPreparationShown.value).toBe(false);
        expect(print.isPreparingPrint.value).toBe(true);

        pending.resolve({ success: true });
        await submitting;
        expect(print.isPreparingPrint.value).toBe(false);
        // Preparation is shown by the document's activity, never by a toast.
        expect(mocks.toastAdd).not.toHaveBeenCalledWith(expect.objectContaining({ title: 'print.preparing' }));
    });

    it("cancels preparation through the run's abort controller and the native request", async () => {
        const { pending, submitting, requestId } = await startNativePrint();
        print.cancelPrintPreparation();
        expect(mocks.cancelPdfPrint).toHaveBeenCalledExactlyOnceWith(requestId);
        expect(print.isPreparingPrint.value).toBe(false);
        expect(print.isPrintPreparationShown.value).toBe(false);

        pending.resolve({ success: false, canceled: true });
        await submitting;
        expect(mocks.presentFailureToast).not.toHaveBeenCalled();
    });

    it('ignores a system dialog opened for another request', async () => {
        const { pending, submitting } = await startNativePrint();
        mocks.dialogOpenedListener!({ requestId: 'print-other' as TRequestId });
        expect(print.isPrintPreparationShown.value).toBe(true);
        pending.resolve({ success: true });
        await submitting;
    });

    it('clears print preparation on native dialog open during DjVu Print Current Page before the IPC returns', async () => {
        const djvuScope = effectScope();
        const pendingDriver = Promise.withResolvers<{ status: 'completed' }>();
        let triggerHandoff: (() => void) | undefined;
        const djvuPrint = djvuScope.run(() =>
            useWorkspacePrint({
                totalPages: ref(3),
                sourcePdf: ref(null),
                workingCopyPath: ref(null),
                fileName: ref('scan.djvu'),
                hasPendingUnsavedChanges: ref(false),
                getPrintableSourceData: vi.fn(async () => null),
                preparePrintSource: vi.fn(async (_payload, options) => {
                    triggerHandoff = options?.onNativePrintHandoffStart;
                    return pendingDriver.promise;
                }),
            }),
        )!;

        try {
            const printing = djvuPrint.handlePrintCurrentPage(2);
            await vi.waitFor(() => {
                expect(triggerHandoff).toBeDefined();
            });
            expect(djvuPrint.isPrintPreparationShown.value).toBe(true);

            // Clearing happens at OS dialog handoff while the DjVu print IPC is still open.
            triggerHandoff!();
            expect(djvuPrint.isPrintPreparationShown.value).toBe(false);
            expect(djvuPrint.isPreparingPrint.value).toBe(true);

            pendingDriver.resolve({ status: 'completed' });
            await printing;
            expect(djvuPrint.isPreparingPrint.value).toBe(false);
        } finally {
            djvuScope.stop();
        }
    });
});
