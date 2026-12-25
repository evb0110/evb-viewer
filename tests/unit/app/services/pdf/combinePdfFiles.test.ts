import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import type { IDocumentsBatchProgress } from '@contracts/electronApiDocuments';
import { combinePdfFiles } from '@app/modules/combine/combinePdfFiles';
import type { IFailureReceipt } from '@contracts/diagnostics/failureReceipt';
import { SerializableError } from '@contracts/serializableError';
import { createElectronPlatformApiFixture } from '@tests/helpers/createElectronPlatformApiFixture';
import type { IPlatformApiFixtureEventMethod } from '@tests/helpers/createDefaultPlatformApiFixtureMethod';

interface IMenuProgress {
    operation: 'document-open';
    requestId: string;
    processed: number;
    total: number;
    percent: number;
    elapsedMs: number;
    estimatedRemainingMs: number | null;
}

const mocks = vi.hoisted(() => {
    return {
        hasElectronAPI: vi.fn(() => true),
        documentPicker: {
            getPathsForFiles: vi.fn(),
            createCombinedPdfWorkingCopyFromFiles: vi.fn(),
        },
        documentOpen: {
            openDocumentDirectBatch: vi.fn(),
            cancelOpenDocumentDirectBatch: vi.fn(async () => true),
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

const platformApi = createElectronPlatformApiFixture({
    documentOpen: mocks.documentOpen,
    documentPicker: mocks.documentPicker,
    documentWorkingCopy: mocks.documentWorkingCopy,
});
const progressEvent = platformApi.documentOpen
    .onOpenDocumentDirectBatchProgress as typeof platformApi.documentOpen.onOpenDocumentDirectBatchProgress &
    IPlatformApiFixtureEventMethod<IMenuProgress>;
vi.mock('@app/utils/platform', () => ({
    getPlatformAPI: () => platformApi,
    hasElectronAPI: () => mocks.hasElectronAPI(),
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
        vi.stubGlobal('crypto', { randomUUID: () => 'combine-request-1' });
        progressEvent.dispose();
        mocks.hasElectronAPI.mockReturnValue(true);
        mocks.documentPicker.getPathsForFiles.mockReturnValue([]);
        mocks.documentOpen.openDocumentDirectBatch.mockResolvedValue({
            kind: 'pdf',
            originalPath: '/tmp/combined.pdf',
            workingPath: '/tmp/combined-working.pdf',
            isGenerated: true,
        });
        mocks.documentPicker.createCombinedPdfWorkingCopyFromFiles.mockResolvedValue('browser://documents/working/combined.pdf');
        mocks.logError.mockReturnValue(mocks.failure);
    });

    afterEach(() => {
        vi.unstubAllGlobals();
    });

    it('creates browser generated output through the split working-copy capability', async () => {
        mocks.hasElectronAPI.mockReturnValue(false);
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

    it('forwards matchImagePageWidths to both desktop and browser combine capabilities only when enabled', async () => {
        const firstFile = createFile('photo.jpg');
        mocks.documentPicker.getPathsForFiles.mockReturnValue(['/tmp/photo.jpg']);

        await combinePdfFiles({
            files: [{ file: firstFile }],
            outputName: 'photo.pdf',
            openErrorMessage: 'open failed',
            matchImagePageWidths: true,
        });
        expect(mocks.documentOpen.openDocumentDirectBatch).toHaveBeenLastCalledWith(['/tmp/photo.jpg'], 'pdf-combine-combine-request-1', {
            forceCombine: true,
            matchImagePageWidths: true,
        });

        await combinePdfFiles({
            files: [{ file: firstFile }],
            outputName: 'photo.pdf',
            openErrorMessage: 'open failed',
        });
        expect(mocks.documentOpen.openDocumentDirectBatch).toHaveBeenLastCalledWith(['/tmp/photo.jpg'], 'pdf-combine-combine-request-1', {
            forceCombine: true,
        });

        mocks.hasElectronAPI.mockReturnValue(false);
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

    it('keeps fallback progress monotonic and reserves 100 percent for completion', async () => {
        const onProgress = vi.fn<(progress: IDocumentsBatchProgress) => void>();
        mocks.documentPicker.getPathsForFiles.mockReturnValue(['/tmp/first.pdf']);
        mocks.documentOpen.openDocumentDirectBatch.mockImplementation(async (_paths: string[], requestId: string) => {
            for (const percent of [80, 20, 100]) {
                progressEvent.emit({
                    operation: 'document-open',
                    requestId,
                    processed: 1,
                    total: 1,
                    percent,
                    elapsedMs: percent,
                    estimatedRemainingMs: null,
                });
            }
            return {
                kind: 'pdf',
                originalPath: '/tmp/combined.pdf',
                workingPath: '/tmp/combined-working.pdf',
                isGenerated: true,
            };
        });

        await combinePdfFiles({
            files: [{ file: createFile('first.pdf') }],
            outputName: 'combined.pdf',
            openErrorMessage: 'open failed',
            onProgress,
        });

        expect(onProgress.mock.calls.map(([progress]) => progress.percent)).toEqual([80, 80, 95, 100]);
    });

    it.each([true, false])('keeps TIFF work-unit denominator through completion (electron=%s)', async (electron) => {
        mocks.hasElectronAPI.mockReturnValue(electron);
        mocks.documentPicker.getPathsForFiles.mockReturnValue(['/tmp/book.tif']);
        const onProgress = vi.fn<(progress: IDocumentsBatchProgress) => void>();
        const update = { processed: 2280, total: 2280, percent: 100, elapsedMs: 10, estimatedRemainingMs: null };
        const opened = { kind: 'pdf', originalPath: '/tmp/combined.pdf', workingPath: '/tmp/combined-working.pdf', isGenerated: true };
        mocks.documentOpen.openDocumentDirectBatch.mockImplementation(async (_paths: string[], requestId: string) => {
            progressEvent.emit({ operation: 'document-open', requestId, ...update });
            return opened;
        });
        mocks.documentPicker.createCombinedPdfWorkingCopyFromFiles.mockImplementation(
            async (_files: File[], _filename: string, options: { onProgress?: (value: IDocumentsBatchProgress) => void }) => {
                options.onProgress?.(update);
                return 'browser://documents/working/combined.pdf';
            },
        );
        await combinePdfFiles({
            files: [{ file: createFile('book.tif') }],
            outputName: 'combined.pdf',
            openErrorMessage: 'open failed',
            onProgress,
        });
        expect(onProgress.mock.calls.map(([p]) => [p.processed, p.total, p.percent])).toEqual([
            [2280, 2280, 95],
            [2280, 2280, 100],
        ]);
    });

    it('routes renderer cancellation to the active Electron combine request', async () => {
        vi.spyOn(console, 'error').mockImplementation(() => undefined);
        const controller = new AbortController();
        mocks.documentPicker.getPathsForFiles.mockReturnValue(['/tmp/first.pdf']);
        let rejectOpen: ((error: Error) => void) | null = null;
        mocks.documentOpen.openDocumentDirectBatch.mockImplementation(
            () =>
                new Promise((_resolve, reject) => {
                    rejectOpen = reject;
                }),
        );
        mocks.documentOpen.cancelOpenDocumentDirectBatch.mockImplementation(async () => {
            rejectOpen?.(new DOMException('Canceled', 'AbortError'));
            return true;
        });
        const pending = combinePdfFiles({
            files: [{ file: createFile('first.pdf') }],
            outputName: 'combined.pdf',
            openErrorMessage: 'open failed',
            signal: controller.signal,
        });
        await Promise.resolve();

        controller.abort(new DOMException('Canceled', 'AbortError'));

        await expect(pending).rejects.toMatchObject({ code: 'canceled' });
        expect(mocks.documentOpen.cancelOpenDocumentDirectBatch).toHaveBeenCalledWith('pdf-combine-combine-request-1');
    });

    it('discards a desktop combine that finished after the user canceled', async () => {
        const controller = new AbortController();
        mocks.documentPicker.getPathsForFiles.mockReturnValue(['/tmp/first.pdf']);
        const reply: { resolve?: (result: unknown) => void } = {};
        mocks.documentOpen.openDocumentDirectBatch.mockImplementation(
            () =>
                new Promise((resolve) => {
                    reply.resolve = resolve;
                }),
        );
        // Main has already finished, so there is no request left to cancel.
        mocks.documentOpen.cancelOpenDocumentDirectBatch.mockResolvedValue(false);
        const pending = combinePdfFiles({
            files: [{ file: createFile('first.pdf') }],
            outputName: 'combined.pdf',
            openErrorMessage: 'open failed',
            signal: controller.signal,
        });
        await vi.waitFor(() => {
            expect(mocks.documentOpen.openDocumentDirectBatch).toHaveBeenCalledOnce();
        });

        controller.abort(new DOMException('Canceled', 'AbortError'));
        reply.resolve?.({
            kind: 'pdf',
            workingPath: '/tmp/managed/combined.pdf',
            originalPath: '/tmp/managed/combined.pdf',
            isGenerated: true,
        });

        await expect(pending).rejects.toMatchObject({ code: 'canceled' });
        expect(mocks.documentWorkingCopy.cleanupFile).toHaveBeenCalledWith('/tmp/managed/combined.pdf');
    });

    it('does not classify an unrelated aborted error as cancellation', async () => {
        mocks.documentPicker.getPathsForFiles.mockReturnValue(['/tmp/first.pdf']);
        mocks.documentOpen.openDocumentDirectBatch.mockRejectedValue(new Error('native operation aborted unexpectedly'));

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
        mocks.documentPicker.getPathsForFiles.mockReturnValue(['/tmp/first.pdf']);
        mocks.documentOpen.openDocumentDirectBatch.mockRejectedValue(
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
        mocks.hasElectronAPI.mockReturnValue(false);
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
