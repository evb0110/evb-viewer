import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import type { IDocumentsBatchProgress } from '@contracts/electronApiDocuments';
import { combinePdfFiles } from '@app/modules/combine/combinePdfFiles';
import type { IFailureReceipt } from '@contracts/diagnostics/failureReceipt';
import { SerializableError } from '@contracts/serializableError';
import { createBrowserPlatformApiFixture } from '@tests/helpers/createBrowserPlatformApiFixture';

const mocks = vi.hoisted(() => {
    return {
        documentPicker: {
            createCombinedPdfWorkingCopyFromFiles: vi.fn(),
        },
        documentWorkingCopy: {
            cleanupFile: vi.fn(async () => undefined),
        },
        failure: {
            eventId: '0123456789abcdef0123456789abcdef',
            code: 'UNCLASSIFIED_RENDERER_ERROR',
            occurredAt: 1,
            severity: 'error',
        } as IFailureReceipt,
        logError: vi.fn(),
    };
});

const platformApi = createBrowserPlatformApiFixture({
    documentPicker: mocks.documentPicker,
    documentWorkingCopy: mocks.documentWorkingCopy,
});
vi.mock('@app/utils/platform', () => ({
    getPlatformAPI: () => platformApi,
}));
vi.mock('@app/utils/browserLogger', () => ({ BrowserLogger: { error: mocks.logError } }));

function createFile(name: string, size = 1) {
    return {
        name,
        size,
    } as File;
}

describe('combinePdfFiles', () => {
    beforeEach(() => {
        vi.clearAllMocks();
        mocks.documentPicker.createCombinedPdfWorkingCopyFromFiles.mockResolvedValue('browser://documents/working/combined.pdf');
        mocks.logError.mockReturnValue(mocks.failure);
    });

    afterEach(() => {
        vi.unstubAllGlobals();
    });

    it('creates browser generated output through the split working-copy capability', async () => {
        const firstFile = createFile('first.pdf');
        const secondFile = createFile('second.png');
        mocks.documentPicker.createCombinedPdfWorkingCopyFromFiles.mockImplementation(
            async (_files: File[], _fileName: string, options: { onProgress?: (progress: IDocumentsBatchProgress) => void }) => {
                options.onProgress?.({
                    processed: 1,
                    total: 2,
                    percent: 50,
                    elapsedMs: 10,
                    estimatedRemainingMs: 10,
                });
                return 'browser://documents/working/combined.pdf';
            },
        );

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
        // The combine writes the working copy itself; nothing reads its bytes back.
        expect(mocks.documentPicker.createCombinedPdfWorkingCopyFromFiles).toHaveBeenCalledWith([firstFile, secondFile], 'combined.pdf', {
            onProgress: expect.any(Function),
        });
    });

    it('forwards matchImagePageWidths only when enabled', async () => {
        const firstFile = createFile('photo.jpg');
        const combine = (matchImagePageWidths?: boolean) =>
            combinePdfFiles({
                files: [{ file: firstFile }],
                outputName: 'photo.pdf',
                openErrorMessage: 'open failed',
                ...(matchImagePageWidths ? { matchImagePageWidths } : {}),
            });

        await combine();
        expect(mocks.documentPicker.createCombinedPdfWorkingCopyFromFiles).toHaveBeenLastCalledWith([firstFile], 'photo.pdf', {
            onProgress: expect.any(Function),
        });

        await combine(true);
        expect(mocks.documentPicker.createCombinedPdfWorkingCopyFromFiles).toHaveBeenLastCalledWith([firstFile], 'photo.pdf', {
            onProgress: expect.any(Function),
            matchImagePageWidths: true,
        });
    });

    it('keeps progress monotonic and reserves 100 percent for completion', async () => {
        const onProgress = vi.fn<(progress: IDocumentsBatchProgress) => void>();
        mocks.documentPicker.createCombinedPdfWorkingCopyFromFiles.mockImplementation(
            async (_files: File[], _fileName: string, options: { onProgress?: (progress: IDocumentsBatchProgress) => void }) => {
                for (const percent of [80, 20, 100]) {
                    options.onProgress?.({ processed: 1, total: 1, percent, elapsedMs: percent, estimatedRemainingMs: null });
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
        mocks.documentPicker.createCombinedPdfWorkingCopyFromFiles.mockRejectedValue(new Error('combine operation aborted unexpectedly'));

        const error = await combinePdfFiles({
            files: [{ file: createFile('first.pdf') }],
            outputName: 'combined.pdf',
            openErrorMessage: 'open failed',
        }).catch((cause: unknown) => cause);

        expect(error).toMatchObject({
            code: 'open-failed',
            failure: mocks.failure,
        });
        expect(mocks.logError).toHaveBeenCalledOnce();
    });

    it('classifies a typed native limit without inspecting its message', async () => {
        mocks.documentPicker.createCombinedPdfWorkingCopyFromFiles.mockRejectedValue(
            new SerializableError({
                code: 'too-large',
                message: 'The combine limit was reached',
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
});
