import {afterEach, beforeEach, describe, expect, it, vi} from 'vitest';
import {requireDocumentRef} from '@contracts/documentRef';
import {requireRequestId} from '@contracts/shared';
import type {IPdfPrintLayoutReport} from '@contracts/electronApiDocuments';

const mocks = vi.hoisted(() => ({
    callOrder: [] as string[],
    resolveExistingReadablePdfPath: vi.fn(),
    ensureWorkingCopyMaterialized: vi.fn(),
    buildPrintablePdfPath: vi.fn(),
    assertPdfPathWithinSizeLimit: vi.fn(),
    openNativePrintDialogForPath: vi.fn(),
    cleanupPrintTempPath: vi.fn<(...args: unknown[]) => Promise<void>>(async () => undefined),
    schedulePrintTempCleanup: vi.fn(),
    extractPages: vi.fn(),
}));

vi.mock('fs/promises', async (importOriginal) => {
    const actual = await importOriginal<typeof import('fs/promises')>();
    return {
        ...actual,
        stat: vi.fn(async () => ({size: 128})),
    };
});
vi.mock('@electron/utils/appTempDir', () => ({
    getAppTempDir: () => '/tmp',
}));
vi.mock('@electron/features/documents/main/documentFilePathResolution', () => ({
    resolveExistingReadablePdfPath: (...args: unknown[]) => mocks.resolveExistingReadablePdfPath(...args),
}));
vi.mock('@electron/file-access/documentStore', () => ({
    ensureWorkingCopyMaterialized: (...args: unknown[]) => mocks.ensureWorkingCopyMaterialized(...args),
}));
vi.mock('@electron/features/documents/main/buildPrintablePdfPath', () => ({
    buildPrintablePdfPath: (...args: unknown[]) => mocks.buildPrintablePdfPath(...args),
}));
vi.mock('@electron/features/page-ops/public', () => ({
    extractPages: (...args: unknown[]) => mocks.extractPages(...args),
}));
vi.mock('@electron/utils/printHandoff', () => ({
    PRINT_DJVU_TEMP_PREFIX: 'print-djvu-',
    assertPdfPathWithinSizeLimit: (...args: unknown[]) => mocks.assertPdfPathWithinSizeLimit(...args),
    cleanupPrintTempPath: (...args: unknown[]) => mocks.cleanupPrintTempPath(...args),
    openNativePrintDialogForPath: (...args: unknown[]) => mocks.openNativePrintDialogForPath(...args),
    schedulePrintTempCleanup: (...args: unknown[]) => mocks.schedulePrintTempCleanup(...args),
    validatePdfBytesForHandoff: vi.fn(),
}));

const {handlePrintPdfPath} = await import('@electron/features/documents/main/print');

describe('handlePrintPdfPath pre-dialog omitted-annotation reporting', () => {
    beforeEach(() => {
        vi.clearAllMocks();
        mocks.callOrder.length = 0;
        mocks.resolveExistingReadablePdfPath.mockResolvedValue('/tmp/source.pdf');
        mocks.ensureWorkingCopyMaterialized.mockResolvedValue({physicalWorkingCopyPath: '/tmp/source.pdf'});
        mocks.assertPdfPathWithinSizeLimit.mockResolvedValue(undefined);
    });

    afterEach(() => {
        vi.clearAllMocks();
    });

    it('emits onPrintLayoutReport before opening the native print dialog when annotations are omitted', async () => {
        const report: IPdfPrintLayoutReport = {
            omittedAnnotationCount: 2,
            warnings: [
                {
                    code: 'annotation-appearance-omitted',
                    pageNumber: 1,
                    annotationIndex: 1,
                    reason: 'unsupported-widget',
                },
            ],
        };
        mocks.buildPrintablePdfPath.mockImplementationOnce(async () => {
            mocks.callOrder.push('buildPrintablePdfPath');
            return report;
        });
        mocks.openNativePrintDialogForPath.mockImplementationOnce(async () => {
            mocks.callOrder.push('openNativePrintDialogForPath');
            return {success: true};
        });
        const onPrintLayoutReport = vi.fn((_requestId: string, _layoutReport: IPdfPrintLayoutReport) => {
            mocks.callOrder.push('onPrintLayoutReport');
        });
        const requestId = requireRequestId('print-pre-dialog-1');

        const result = await handlePrintPdfPath(
            {
                window: null,
                senderId: 7,
                onPrintLayoutReport,
            },
            requireDocumentRef('/tmp/source.pdf'),
            'source.pdf',
            {
                viewMode: 'facing',
                orientation: 'auto',
                requestId,
            },
        );

        expect(mocks.callOrder).toEqual(['buildPrintablePdfPath', 'onPrintLayoutReport', 'openNativePrintDialogForPath']);
        expect(onPrintLayoutReport).toHaveBeenCalledTimes(1);
        expect(onPrintLayoutReport).toHaveBeenCalledWith(requestId, report);
        expect(result).toEqual({success: true, layoutReport: report});
    });

    it('does not emit onPrintLayoutReport when no annotations were omitted', async () => {
        mocks.buildPrintablePdfPath.mockResolvedValueOnce({omittedAnnotationCount: 0, warnings: []});
        mocks.openNativePrintDialogForPath.mockResolvedValueOnce({success: true});
        const onPrintLayoutReport = vi.fn();

        const result = await handlePrintPdfPath(
            {
                window: null,
                senderId: 7,
                onPrintLayoutReport,
            },
            requireDocumentRef('/tmp/source.pdf'),
            'source.pdf',
            {
                viewMode: 'facing',
                orientation: 'auto',
                requestId: requireRequestId('print-pre-dialog-0'),
            },
        );

        expect(onPrintLayoutReport).not.toHaveBeenCalled();
        expect(result).toEqual({success: true});
    });
});
