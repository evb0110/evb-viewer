import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import type { IDocumentsBatchProgress } from '@contracts/electronApiDocuments';
import { combinePdfFiles } from '@app/modules/combine/combinePdfFiles';
import type { IFailureReceipt } from '@contracts/diagnostics/failureReceipt';
import { requireEpochMs } from '@contracts/timestamps';
import { SerializableError } from '@contracts/serializableError';
import { createPlatformApiFixture } from '@tests/helpers/createPlatformApiFixture';
import { setBrowserPlatformApi } from '@app/utils/platform';

const mocks = vi.hoisted(() => {
    return {
        documentPicker: {
            createCombinedPdfWorkingCopyFromFiles: vi.fn(),
        },
        documentWorkingCopy: {
            cleanupFile: vi.fn(async () => undefined),
        },
        logError: vi.fn(),
    };
});

const failure: IFailureReceipt = {
    eventId: '0123456789abcdef0123456789abcdef',
    code: 'UNCLASSIFIED_RENDERER_ERROR',
    occurredAt: requireEpochMs(1),
    severity: 'error',
};
const platformApi = createPlatformApiFixture({
    overrides: {
        documentPicker: mocks.documentPicker,
        documentWorkingCopy: mocks.documentWorkingCopy,
    },
});
vi.mock('@app/utils/browserLogger', () => ({ BrowserLogger: { error: mocks.logError } }));

function createFile(name: string) {
    return new File(['x'], name);
}

describe('combinePdfFiles', () => {
    beforeEach(() => {
        vi.clearAllMocks();
        setBrowserPlatformApi(platformApi);
        mocks.documentPicker.createCombinedPdfWorkingCopyFromFiles.mockResolvedValue('browser://documents/working/combined.pdf');
        mocks.logError.mockReturnValue(failure);
    });

    afterEach(() => {
        setBrowserPlatformApi(null);
    });

    it('creates browser generated output through the split working-copy capability', async () => {
        const firstFile = createFile('first.pdf');
        const secondFile = createFile('second.png');

        const result = await combinePdfFiles({
            files: [{ file: firstFile }, { file: secondFile }],
            outputName: 'combined.pdf',
            openErrorMessage: 'Could not open combined PDF',
        });

        expect(result).toEqual({
            kind: 'pdf',
            workingPath: 'browser://documents/working/combined.pdf',
            originalPath: 'browser://documents/working/combined.pdf',
            isGenerated: true,
        });
        expect(mocks.documentPicker.createCombinedPdfWorkingCopyFromFiles).toHaveBeenCalledWith([firstFile, secondFile], 'combined.pdf', {
            onProgress: expect.any(Function),
        });
    });

    it('forwards the requested page width matching to the browser combiner', async () => {
        const firstFile = createFile('photo.jpg');
        await combinePdfFiles({
            files: [{ file: firstFile }],
            outputName: 'photo.pdf',
            openErrorMessage: 'open failed',
            matchImagePageWidths: true,
        });
        expect(mocks.documentPicker.createCombinedPdfWorkingCopyFromFiles).toHaveBeenLastCalledWith([firstFile], 'photo.pdf', {
            onProgress: expect.any(Function),
            matchImagePageWidths: true,
        });
    });

    it('keeps browser progress monotonic and reserves 100 percent for completion', async () => {
        const onProgress = vi.fn<(progress: IDocumentsBatchProgress) => void>();
        mocks.documentPicker.createCombinedPdfWorkingCopyFromFiles.mockImplementation(
            async (_files: File[], _fileName: string, options: { onProgress: (progress: IDocumentsBatchProgress) => void }) => {
                for (const percent of [80, 20, 100]) {
                    options.onProgress({
                        processed: 1,
                        total: 1,
                        percent,
                        elapsedMs: percent,
                        estimatedRemainingMs: null,
                    });
                }
                return 'browser://documents/working/combined.pdf';
            },
        );

        await combinePdfFiles({
            files: [{ file: createFile('first.pdf') }],
            outputName: 'combined.pdf',
            openErrorMessage: 'open failed',
            onProgress,
        });

        expect(onProgress.mock.calls.map(([progress]) => progress.percent)).toEqual([80, 80, 95, 100]);
    });

    it('does not classify an unrelated aborted error as cancellation', async () => {
        mocks.documentPicker.createCombinedPdfWorkingCopyFromFiles.mockRejectedValue(new Error('native operation aborted unexpectedly'));

        const error = await combinePdfFiles({
            files: [{ file: createFile('first.pdf') }],
            outputName: 'combined.pdf',
            openErrorMessage: 'open failed',
        }).catch((cause: unknown) => cause);

        expect(error).toMatchObject({
            code: 'open-failed',
            failure,
        });
        expect(mocks.logError).toHaveBeenCalledOnce();
    });

    it('classifies a typed native limit without inspecting its message', async () => {
        mocks.documentPicker.createCombinedPdfWorkingCopyFromFiles.mockRejectedValue(
            new SerializableError({
                code: 'too-large',
                message: 'The native combine limit was reached',
            }),
        );

        await expect(
            combinePdfFiles({
                files: [{ file: createFile('first.pdf') }],
                outputName: 'combined.pdf',
                openErrorMessage: 'open failed',
            }),
        ).rejects.toMatchObject({ code: 'limit' });
        expect(mocks.logError).not.toHaveBeenCalled();
    });

    it('cleans up a browser working copy when cancellation lands during materialization', async () => {
        const controller = new AbortController();
        const workingCopyDeferred: { resolve?: (path: string) => void } = {};
        mocks.documentPicker.createCombinedPdfWorkingCopyFromFiles.mockImplementationOnce(
            () =>
                new Promise((resolve) => {
                    workingCopyDeferred.resolve = resolve;
                }),
        );

        const pending = combinePdfFiles({
            files: [{ file: createFile('first.pdf') }],
            outputName: 'combined.pdf',
            openErrorMessage: 'open failed',
            signal: controller.signal,
        });
        await vi.waitFor(() => {
            expect(mocks.documentPicker.createCombinedPdfWorkingCopyFromFiles).toHaveBeenCalledOnce();
        });

        controller.abort(new DOMException('Canceled', 'AbortError'));
        workingCopyDeferred.resolve?.('browser://documents/working/combined.pdf');

        await expect(pending).rejects.toMatchObject({ code: 'canceled' });
        expect(mocks.documentWorkingCopy.cleanupFile).toHaveBeenCalledWith('browser://documents/working/combined.pdf');
    });

    it('forwards combine losses on completion and suppresses them when aborted', async () => {
        const onLosses = vi.fn();
        mocks.documentPicker.createCombinedPdfWorkingCopyFromFiles.mockImplementationOnce(
            async (_files: File[], _fileName: string, options: { onLosses?: (losses: readonly string[]) => void }) => {
                options.onLosses?.(['pageOps.rewrittenSignatures', 'pageOps.attachmentsDamaged']);
                return 'browser://documents/working/combined.pdf';
            },
        );
        await combinePdfFiles({
            files: [{ file: createFile('signed.pdf') }],
            outputName: 'combined.pdf',
            openErrorMessage: 'open failed',
            onLosses,
        });
        expect(onLosses).toHaveBeenCalledExactlyOnceWith(['pageOps.rewrittenSignatures', 'pageOps.attachmentsDamaged']);

        onLosses.mockReset();
        const controller = new AbortController();
        mocks.documentPicker.createCombinedPdfWorkingCopyFromFiles.mockImplementationOnce(
            async (_files: File[], _fileName: string, options: { onLosses?: (losses: readonly string[]) => void }) => {
                options.onLosses?.(['pageOps.rewrittenSignatures']);
                controller.abort(new DOMException('Canceled', 'AbortError'));
                return 'browser://documents/working/combined.pdf';
            },
        );
        await expect(
            combinePdfFiles({
                files: [{ file: createFile('signed.pdf') }],
                outputName: 'combined.pdf',
                openErrorMessage: 'open failed',
                signal: controller.signal,
                onLosses,
            }),
        ).rejects.toMatchObject({ code: 'canceled' });
        expect(onLosses).not.toHaveBeenCalled();
    });
});
