import type * as TViMockOriginalModule from '@app/composables/useTypedI18n';

import { beforeEach, describe, expect, it, vi } from 'vitest';
import { ref } from 'vue';
import type * as TVueModule from 'vue';
import {
    clearRegisteredPdfRasterDisplayProfilesForTests,
    getRegisteredPdfRasterDisplayProfileCountForTests,
} from '@app/types/pdfRasterDisplayProfile';
import type { IDjvuConvertOptions, IDjvuConvertResult, IDjvuOpenResult, IDjvuProgress } from '@contracts/electronApiDjvu';
import { requireDocumentRef } from '@contracts/documentRef';
import type { IFailureReceipt } from '@contracts/diagnostics/failureReceipt';
import type { TJobId, TRequestId } from '@contracts/shared';
import { requireJobId, requireRequestId } from '@contracts/shared';
import { createElectronPlatformApiFixture } from '@tests/helpers/createElectronPlatformApiFixture';
import { toastDescription } from '@tests/helpers/toastDescription';

vi.mock('vue', async (importOriginal) => {
    const actual = await importOriginal<typeof TVueModule>();
    return {
        ...actual,
        onUnmounted: vi.fn(),
    };
});

const mockDocumentFilesCapability = vi.hoisted(() => ({ savePdfDialog: vi.fn() }));
const mockDocumentWorkingCopyCapability = vi.hoisted(() => ({ cleanupFile: vi.fn() }));
const mockOpenJobResult = vi.hoisted(() => vi.fn<(path: string) => Promise<IDjvuOpenResult>>());
const mockConvertJobResult = vi.hoisted(() =>
    vi.fn<(path: string, outputPath: string, options: IDjvuConvertOptions) => Promise<IDjvuConvertResult>>(),
);
const openCompleteListeners = new Set<(result: IDjvuOpenResult) => void>();
const convertCompleteListeners = new Set<(result: IDjvuConvertResult) => void>();
const mockElectronAPI = createElectronPlatformApiFixture({
    djvu: {
        startOpenForViewing: vi.fn(),
        onProgress: vi.fn((_callback: (progress: IDjvuProgress) => void) => vi.fn()),
        onOpenComplete: vi.fn((listener: (result: IDjvuOpenResult) => void) => {
            openCompleteListeners.add(listener);
            return () => openCompleteListeners.delete(listener);
        }),
        releaseViewingPath: vi.fn(),
        startConvertToPdf: vi.fn(),
        onConvertComplete: vi.fn((listener: (result: IDjvuConvertResult) => void) => {
            convertCompleteListeners.add(listener);
            return () => convertCompleteListeners.delete(listener);
        }),
        getJobState: vi.fn(),
        getPageSizes: vi.fn(),
        cancel: vi.fn(),
        cleanupTemp: vi.fn(),
    },
    documentFiles: mockDocumentFilesCapability,
    documentWorkingCopy: mockDocumentWorkingCopyCapability,
});
const toastAddMock = vi.hoisted(() => vi.fn());
const browserLoggerMock = vi.hoisted(() => ({
    debug: vi.fn(),
    info: vi.fn(),
    warn: vi.fn(),
    error: vi.fn(),
}));
const conversionFailureReceipt = {
    eventId: '0123456789abcdef0123456789abcdef',
    code: 'UNCLASSIFIED_RENDERER_ERROR',
    occurredAt: 1,
    severity: 'error',
} as IFailureReceipt;

const mockDjvuModeState = {
    activationGeneration: 0,
    activeActivation: null as {
        generation: number;
        kind: 'djvu';
        documentRef: string;
    } | null,
    isDjvuMode: ref(false),
    djvuSourcePath: ref<string | null>(null),
    djvuTempPdfPath: ref<string | null>(null),
};

vi.mock('@app/utils/platform', () => ({ getPlatformAPI: () => mockElectronAPI }));
vi.mock('@app/composables/useTypedI18n', async (importOriginal_1) => ({
    ...(await importOriginal_1<typeof TViMockOriginalModule>()),
    useTypedI18n: () => ({ t: (key: string) => key }),
}));
vi.mock('@app/utils/browserLogger', () => ({ BrowserLogger: browserLoggerMock }));
vi.stubGlobal('useToast', () => ({ add: toastAddMock }));

vi.mock('@app/modules/workspace-shell/public/useDocumentSourceSession', () => {
    const activateDocumentSource = vi.fn((_kind: 'pdf' | 'djvu', source: string, temp: string | null = null) => {
        mockDjvuModeState.activationGeneration += 1;
        mockDjvuModeState.activeActivation = {
            generation: mockDjvuModeState.activationGeneration,
            kind: 'djvu',
            documentRef: source,
        };
        mockDjvuModeState.isDjvuMode.value = true;
        mockDjvuModeState.djvuSourcePath.value = source;
        mockDjvuModeState.djvuTempPdfPath.value = temp;
        return mockDjvuModeState.activeActivation;
    });
    const clearDocumentSource = vi.fn((expected?: { generation: number }) => {
        if (expected && expected.generation !== mockDjvuModeState.activeActivation?.generation) {
            return false;
        }
        mockDjvuModeState.activationGeneration += 1;
        mockDjvuModeState.activeActivation = null;
        mockDjvuModeState.isDjvuMode.value = false;
        mockDjvuModeState.djvuSourcePath.value = null;
        mockDjvuModeState.djvuTempPdfPath.value = null;
        return true;
    });

    return {
        useDocumentSourceSession: () => ({
            isDjvuSource: mockDjvuModeState.isDjvuMode,
            sourceRef: mockDjvuModeState.djvuSourcePath,
            projectionRef: mockDjvuModeState.djvuTempPdfPath,
            activateDocumentSource,
            captureDocumentSourceActivation: () => mockDjvuModeState.activeActivation,
            clearDocumentSource,
        }),
    };
});

const { useDjvu } = await import('@app/composables/useDjvu');

function createUnusedConvertedPdfOpen() {
    return vi.fn(async () => ({ status: 'cancelled' as const }));
}

function createDeferred<T>() {
    let resolve!: (value: T) => void;
    let reject!: (error: unknown) => void;
    const promise = new Promise<T>((resolvePromise, rejectPromise) => {
        resolve = resolvePromise;
        reject = rejectPromise;
    });
    return {
        promise,
        reject,
        resolve,
    };
}

describe('useDjvu', () => {
    beforeEach(() => {
        vi.clearAllMocks();
        mockConvertJobResult.mockReset();
        mockElectronAPI.djvu.startConvertToPdf.mockReset();
        clearRegisteredPdfRasterDisplayProfilesForTests();
        mockDjvuModeState.isDjvuMode.value = false;
        mockDjvuModeState.activationGeneration = 0;
        mockDjvuModeState.activeActivation = null;
        mockDjvuModeState.djvuSourcePath.value = null;
        mockDjvuModeState.djvuTempPdfPath.value = null;
        mockElectronAPI.djvu.onProgress.mockReturnValue(vi.fn());
        openCompleteListeners.clear();
        convertCompleteListeners.clear();
        browserLoggerMock.error.mockReturnValue(conversionFailureReceipt);
        mockElectronAPI.djvu.startOpenForViewing.mockImplementation(async (path: string, requestId: string) => {
            const jobId = requireJobId(`djvu-open-${requestId}`);
            void mockOpenJobResult(path).then((result) => {
                for (const listener of openCompleteListeners) {
                    listener({
                        ...result,
                        jobId: result.jobId ?? jobId,
                        requestId: requireRequestId(requestId),
                    });
                }
            });
            return {
                jobId,
                requestId: requireRequestId(requestId),
            };
        });
        mockElectronAPI.djvu.startConvertToPdf.mockImplementation(
            async (path: string, outputPath: string, options: IDjvuConvertOptions) => {
                const requestId = requireRequestId(options.requestId ?? 'request');
                const jobId = requireJobId(`djvu-convert-${requestId}`);
                void mockConvertJobResult(path, outputPath, {
                    ...options,
                    jobId,
                }).then((result) => {
                    for (const listener of convertCompleteListeners) {
                        listener({
                            ...result,
                            requestId,
                        });
                    }
                });
                return {
                    jobId,
                    requestId: requireRequestId(requestId),
                };
            },
        );
        mockElectronAPI.djvu.getPageSizes.mockResolvedValue([]);
        mockDocumentWorkingCopyCapability.cleanupFile.mockResolvedValue(undefined);
        toastAddMock.mockClear();
    });

    describe('openDjvuFile', () => {
        it('throws when the durable open job fails', async () => {
            vi.spyOn(console, 'error').mockImplementation(() => undefined);
            mockOpenJobResult.mockResolvedValue({
                success: false,
                error: 'File corrupted',
            });

            const djvu = useDjvu();

            await expect(djvu.openDjvuFile('/bad.djvu')).rejects.toThrow('File corrupted');
        });

        it('refuses a classified open with its typed reason and main receipt', async () => {
            const mainReceipt: IFailureReceipt = {
                ...conversionFailureReceipt,
                eventId: 'fedcba9876543210fedcba9876543210' as IFailureReceipt['eventId'],
                code: 'MAIN_DJVU_VIEWING_FAILED',
            };
            browserLoggerMock.error.mockImplementation((_section, _message, _error, receiptOrOptions) =>
                'eventId' in receiptOrOptions ? receiptOrOptions : conversionFailureReceipt,
            );
            const nativeMessage = 'djvused failed with exit code 10. Unrecognized DjVu Message';
            mockOpenJobResult.mockResolvedValue({
                success: false,
                error: nativeMessage,
                errorEnvelope: {
                    code: 'invalid-djvu',
                    message: nativeMessage,
                },
                failure: mainReceipt,
            });

            const djvu = useDjvu();

            await expect(djvu.openDjvuFile('/bad.djvu')).rejects.toMatchObject({
                message: nativeMessage,
                errorEnvelope: { code: 'invalid-djvu' },
                failure: mainReceipt,
            });
            expect(djvu.source.value.openingPath).toBeNull();
        });

        it('keeps an open canceled in main quiet', async () => {
            mockOpenJobResult.mockResolvedValue({
                success: false,
                error: 'The operation was aborted',
                expected: {
                    kind: 'expected',
                    code: 'canceled',
                },
            });

            const djvu = useDjvu();

            await expect(djvu.openDjvuFile('/canceled.djvu')).resolves.toBe(false);
            expect(browserLoggerMock.error).not.toHaveBeenCalled();
            expect(toastAddMock).not.toHaveBeenCalled();
            expect(djvu.source.value.openingPath).toBeNull();
        });

        it('opens multi-page files cleanly', async () => {
            mockOpenJobResult.mockResolvedValue({
                success: true,
                pageCount: 10,
                jobId: requireJobId('job-multi'),
            });

            const djvu = useDjvu();
            await expect(djvu.openDjvuFile('/multi.djvu')).resolves.toBe(true);
            expect(djvu.source.value.sourcePath).toBe('/multi.djvu');
            expect(djvu.source.value.openingPath).toBeNull();
        });

        it('accepts the DjVu candidate before closing the active document', async () => {
            const accepted = createDeferred<IDjvuOpenResult>();
            mockOpenJobResult.mockReturnValue(accepted.promise);

            const djvu = useDjvu();
            const closeActiveDocument = vi.fn(async () => undefined);

            const opening = djvu.openDjvuFile('/handoff.djvu', { closeActiveDocument });
            await Promise.resolve();
            await Promise.resolve();

            expect(mockElectronAPI.djvu.startOpenForViewing).toHaveBeenCalledTimes(1);
            expect(closeActiveDocument).not.toHaveBeenCalled();
            expect(djvu.source.value.isDjvuMode).toBe(false);

            accepted.resolve({
                success: true,
                pageCount: 100,
                jobId: requireJobId('job-source-handoff'),
            });
            await opening;

            expect(closeActiveDocument).toHaveBeenCalledTimes(1);
            expect(djvu.source.value.sourcePath).toBe('/handoff.djvu');
        });

        it('does not close the active PDF when the DjVu candidate is rejected', async () => {
            vi.spyOn(console, 'error').mockImplementation(() => undefined);
            mockOpenJobResult.mockResolvedValue({
                success: false,
                error: 'DjVu directory is corrupt',
            });
            const closeActiveDocument = vi.fn(async () => undefined);
            const djvu = useDjvu();

            await expect(djvu.openDjvuFile('/corrupt.djvu', { closeActiveDocument })).rejects.toThrow('DjVu directory is corrupt');

            expect(closeActiveDocument).not.toHaveBeenCalled();
            expect(djvu.source.value.isDjvuMode).toBe(false);
            expect(djvu.source.value.sourcePath).toBeNull();
        });

        it('releases the previous DjVu viewing path when switching files', async () => {
            mockOpenJobResult.mockResolvedValue({
                success: true,
                pageCount: 2,
                jobId: requireJobId('job-next'),
            });
            mockDjvuModeState.isDjvuMode.value = true;
            mockDjvuModeState.djvuSourcePath.value = '/existing.djvu';

            const djvu = useDjvu();

            await djvu.openDjvuFile('/next.djvu');

            expect(mockElectronAPI.djvu.releaseViewingPath).toHaveBeenCalledWith('/existing.djvu');
        });

        it('does not double-release a same-path viewing grant when the previous source exits mid-reopen', async () => {
            const reopen = createDeferred<IDjvuOpenResult>();
            const djvu = useDjvu();
            mockOpenJobResult
                .mockResolvedValueOnce({
                    success: true,
                    pageCount: 2,
                    jobId: requireJobId('job-initial'),
                })
                .mockReturnValueOnce(reopen.promise);

            await expect(djvu.openDjvuFile('/same.djvu')).resolves.toBe(true);
            mockElectronAPI.djvu.releaseViewingPath.mockClear();

            const reopening = djvu.openDjvuFile('/same.djvu');
            expect(djvu.releaseActiveSource()).toBe(true);
            expect(mockElectronAPI.djvu.releaseViewingPath).toHaveBeenCalledTimes(1);
            mockElectronAPI.djvu.releaseViewingPath.mockClear();

            reopen.resolve({
                success: true,
                pageCount: 2,
                jobId: requireJobId('job-reopen-after-release'),
            });
            await expect(reopening).resolves.toBe(true);

            expect(mockElectronAPI.djvu.releaseViewingPath).not.toHaveBeenCalled();
            expect(djvu.source.value.sourcePath).toBe('/same.djvu');
        });

        it('does not let a stale open overwrite or clear a newer open state', async () => {
            const first = createDeferred<{
                success: boolean;
                pageCount: number;
                jobId: TJobId;
            }>();
            mockOpenJobResult
                .mockImplementationOnce(() => first.promise)
                .mockResolvedValueOnce({
                    success: true,
                    pageCount: 2,
                    jobId: requireJobId('newer-job'),
                });

            const djvu = useDjvu();
            const staleOpen = djvu.openDjvuFile('/old.djvu');
            const currentOpen = djvu.openDjvuFile('/new.djvu');
            await currentOpen;

            first.resolve({
                success: false,
                pageCount: 0,
                jobId: requireJobId('older-job'),
            });
            await expect(staleOpen).resolves.toBe(false);

            expect(djvu.source.value.sourcePath).toBe('/new.djvu');
            expect(djvu.source.value.openingPath).toBeNull();
        });
    });

    describe('convertToPdf', () => {
        it.each([undefined, 'source-text-not-preserved'] as const)(
            'presents a successful export notice only when the result includes it (%s)',
            async (notice) => {
                mockOpenJobResult.mockResolvedValue({
                    success: true,
                    pageCount: 1,
                });
                mockDocumentFilesCapability.savePdfDialog.mockResolvedValue('/tmp/out.pdf');
                mockConvertJobResult.mockResolvedValue({
                    success: true,
                    pdfPath: requireDocumentRef('/tmp/out.pdf'),
                    ...(notice === undefined ? {} : { notice }),
                });
                const djvu = useDjvu();
                await djvu.openDjvuFile('/tmp/input.djvu');
                await djvu.convertToPdf(1, true, 'compact-djvu-aware', createUnusedConvertedPdfOpen());

                if (notice) {
                    expect(toastAddMock).toHaveBeenCalledExactlyOnceWith({ description: 'djvu.sourceTextOmitted' });
                } else {
                    expect(toastAddMock).not.toHaveBeenCalled();
                }
                expect(djvu.source.value.sourceError).toBeNull();
                expect(browserLoggerMock.error).not.toHaveBeenCalled();
            },
        );

        it('turns the DjVu fallback into a PDF suggestion only when the source has no basename', async () => {
            mockOpenJobResult.mockResolvedValue({
                success: true,
                pageCount: 1,
                jobId: requireJobId('view-1'),
            });
            mockDocumentFilesCapability.savePdfDialog.mockResolvedValue(null);

            const djvu = useDjvu();
            await djvu.openDjvuFile('browser://documents/source/');
            await djvu.convertToPdf(1, true, 'direct', createUnusedConvertedPdfOpen());

            expect(mockDocumentFilesCapability.savePdfDialog).toHaveBeenCalledWith('djvu.documentFallback.pdf');
        });

        it('shows a conversion toast without poisoning the DjVu viewing error', async () => {
            vi.spyOn(console, 'error').mockImplementation(() => undefined);
            mockOpenJobResult.mockResolvedValue({
                success: true,
                pageCount: 1,
                jobId: requireJobId('view-1'),
            });
            mockDocumentFilesCapability.savePdfDialog.mockResolvedValue('/tmp/out.pdf');
            mockConvertJobResult.mockResolvedValue({
                success: false,
                error: 'Windows converter failed',
            });

            const djvu = useDjvu();
            await djvu.openDjvuFile('/tmp/input.djvu');
            await djvu.convertToPdf(1, true, 'direct', createUnusedConvertedPdfOpen());

            expect(djvu.source.value.sourceError).toBeNull();
            expect(toastAddMock).toHaveBeenCalledWith(
                expect.objectContaining({
                    color: 'error',
                    description: toastDescription('Windows converter failed\nerrors.runtime.errorId: 01234567'),
                    actions: expect.arrayContaining([expect.objectContaining({ label: 'errors.runtime.copy' })]),
                }),
            );
            expect(browserLoggerMock.error).toHaveBeenCalledWith('djvu', 'Conversion failed', 'Windows converter failed', {
                code: 'RENDERER_DJVU_OPERATION_FAILED',
            });
            expect(djvu.conversionState.value.isConverting).toBe(false);
            expect(mockDocumentWorkingCopyCapability.cleanupFile).not.toHaveBeenCalled();
        });
        it('keeps expected conversion refusals warning-only and receipt-free', async () => {
            mockOpenJobResult.mockResolvedValue({
                success: true,
                pageCount: 1,
                jobId: requireJobId('view-1'),
            });
            mockDocumentFilesCapability.savePdfDialog.mockResolvedValue('/tmp/out.pdf');
            mockConvertJobResult.mockResolvedValue({
                success: false,
                error: 'Selected DjVu quality is blocked',
                expected: {
                    kind: 'expected',
                    code: 'validation-rejected',
                },
            });

            const djvu = useDjvu();
            await djvu.openDjvuFile('/tmp/input.djvu');
            await djvu.convertToPdf(1, true, 'direct', createUnusedConvertedPdfOpen());

            expect(browserLoggerMock.error).not.toHaveBeenCalled();
            expect(toastAddMock).toHaveBeenCalledWith(
                expect.objectContaining({
                    color: 'warning',
                    description: 'Selected DjVu quality is blocked',
                }),
            );
        });

        it('does not present or capture canceled conversion results', async () => {
            mockOpenJobResult.mockResolvedValue({
                success: true,
                pageCount: 1,
                jobId: requireJobId('view-1'),
            });
            mockDocumentFilesCapability.savePdfDialog.mockResolvedValue('/tmp/out.pdf');
            mockConvertJobResult.mockResolvedValue({
                success: false,
                error: 'DjVu conversion canceled',
                expected: {
                    kind: 'expected',
                    code: 'canceled',
                },
            });

            const djvu = useDjvu();
            await djvu.openDjvuFile('/tmp/input.djvu');
            await djvu.convertToPdf(1, true, 'direct', createUnusedConvertedPdfOpen());

            expect(browserLoggerMock.error).not.toHaveBeenCalled();
            expect(toastAddMock).not.toHaveBeenCalled();
        });

        it('does not misclassify an abort-related conversion fault as cancellation', async () => {
            mockOpenJobResult.mockResolvedValue({
                success: true,
                pageCount: 1,
                jobId: requireJobId('view-1'),
            });
            mockDocumentFilesCapability.savePdfDialog.mockResolvedValue('/tmp/out.pdf');
            mockElectronAPI.djvu.startConvertToPdf.mockRejectedValueOnce(new Error('Failed to abort PDF output cleanup'));

            const djvu = useDjvu();
            await djvu.openDjvuFile('/tmp/input.djvu');
            await djvu.convertToPdf(1, true, 'direct', createUnusedConvertedPdfOpen());

            expect(browserLoggerMock.error).toHaveBeenCalledWith(
                'djvu',
                'Conversion crashed',
                expect.objectContaining({
                    path: '/tmp/input.djvu',
                    error: expect.any(Error),
                }),
                { code: 'RENDERER_DJVU_OPERATION_FAILED' },
            );
            expect(toastAddMock).toHaveBeenCalledWith(
                expect.objectContaining({
                    color: 'error',
                    description: toastDescription('Failed to abort PDF output cleanup\nerrors.runtime.errorId: 01234567'),
                }),
            );
        });

        it('cancels a conversion whose native handle arrives after cancellation', async () => {
            mockOpenJobResult.mockResolvedValue({
                success: true,
                pageCount: 1,
                jobId: requireJobId('view-1'),
            });
            mockDocumentFilesCapability.savePdfDialog.mockResolvedValue('/tmp/out.pdf');
            const admission = createDeferred<{
                jobId: TJobId;
                requestId: TRequestId;
            }>();
            const started = createDeferred<undefined>();
            mockElectronAPI.djvu.startConvertToPdf.mockImplementationOnce(() => {
                started.resolve(undefined);
                return admission.promise;
            });

            const djvu = useDjvu();
            await djvu.openDjvuFile('/tmp/input.djvu');
            const conversion = djvu.convertToPdf(1, true, 'direct', createUnusedConvertedPdfOpen());
            await started.promise;

            const cancel = djvu.cancelActiveJobs();
            admission.resolve({
                jobId: requireJobId('late-admitted-job'),
                requestId: requireRequestId('late-request'),
            });
            await expect(cancel).resolves.toBe(true);
            await conversion;

            expect(mockElectronAPI.djvu.cancel).toHaveBeenCalledWith('late-admitted-job');
            expect(djvu.conversionState.value.isConverting).toBe(false);
        });

        it('does not let a stale conversion completion clear a newer conversion', async () => {
            vi.spyOn(console, 'error').mockImplementation(() => undefined);
            mockOpenJobResult.mockResolvedValue({
                success: true,
                pageCount: 1,
                jobId: requireJobId('view-1'),
            });
            mockDocumentFilesCapability.savePdfDialog.mockResolvedValueOnce('/tmp/old.pdf').mockResolvedValueOnce('/tmp/new.pdf');
            const oldResult = createDeferred<IDjvuConvertResult>();
            const newResult = createDeferred<IDjvuConvertResult>();
            const oldStarted = createDeferred<undefined>();
            const newStarted = createDeferred<undefined>();
            mockConvertJobResult
                .mockImplementationOnce(() => {
                    oldStarted.resolve(undefined);
                    return oldResult.promise;
                })
                .mockImplementationOnce(() => {
                    newStarted.resolve(undefined);
                    return newResult.promise;
                });

            const djvu = useDjvu();
            await djvu.openDjvuFile('/tmp/input.djvu');
            const oldConversion = djvu.convertToPdf(1, true, 'direct', createUnusedConvertedPdfOpen());
            await oldStarted.promise;
            await djvu.cancelActiveJobs();

            const newConversion = djvu.convertToPdf(1, true, 'direct', createUnusedConvertedPdfOpen());
            await newStarted.promise;
            oldResult.resolve({
                success: true,
                pdfPath: requireDocumentRef('/tmp/old.pdf'),
                jobId: mockConvertJobResult.mock.calls[0]![2]!.jobId!,
                notice: 'source-text-not-preserved',
            });
            await oldConversion;

            expect(djvu.conversionState.value.isConverting).toBe(true);
            expect(toastAddMock).not.toHaveBeenCalled();
            newResult.resolve({
                success: false,
                pdfPath: requireDocumentRef('/tmp/new.pdf'),
                jobId: mockConvertJobResult.mock.calls[1]![2]!.jobId!,
            });
            await newConversion;
            expect(djvu.conversionState.value.isConverting).toBe(false);
        });

        it('cleans up browser conversion output refs abandoned when the source changes during save picker', async () => {
            mockOpenJobResult.mockResolvedValue({
                success: true,
                pageCount: 1,
                jobId: requireJobId('view-1'),
            });
            const picker = createDeferred<string | null>();
            mockDocumentFilesCapability.savePdfDialog.mockReturnValueOnce(picker.promise);

            const djvu = useDjvu();
            await djvu.openDjvuFile('/tmp/input.djvu');
            const converting = djvu.convertToPdf(1, true, 'direct', createUnusedConvertedPdfOpen());
            djvu.releaseActiveSource();
            picker.resolve('browser://documents/output/abandoned-picker.pdf');

            await expect(converting).resolves.toBeNull();
            expect(mockDocumentWorkingCopyCapability.cleanupFile).toHaveBeenCalledWith('browser://documents/output/abandoned-picker.pdf');
        });

        it('keeps projection handoff successful when opening the converted PDF releases the DjVu source', async () => {
            mockOpenJobResult.mockResolvedValue({
                success: true,
                pageCount: 1,
                jobId: requireJobId('view-1'),
            });
            mockDocumentFilesCapability.savePdfDialog.mockResolvedValue('/tmp/out.pdf');
            mockConvertJobResult.mockResolvedValue({
                success: true,
                pdfPath: requireDocumentRef('/tmp/out.pdf'),
                jobId: requireJobId('convert-1'),
            });
            const djvu = useDjvu();
            await djvu.openDjvuFile('/tmp/input.djvu');
            const openConvertedPdf = vi.fn(async () => {
                djvu.releaseActiveSource();
                return {
                    status: 'opened' as const,
                    result: {
                        kind: 'pdf' as const,
                        originalPath: requireDocumentRef('/tmp/out.pdf'),
                        workingPath: requireDocumentRef('/tmp/out-working.pdf'),
                    },
                    presentation: null,
                };
            });

            await expect(djvu.ensurePdfProjectionForAction('edit', openConvertedPdf, new AbortController().signal)).resolves.toBe(true);
            expect(djvu.source.value.isDjvuMode).toBe(false);
        });

        it('opens trusted raster DjVu PDFs with source page pixel caps', async () => {
            mockOpenJobResult.mockResolvedValue({
                success: true,
                pageCount: 1,
                jobId: requireJobId('view-1'),
            });
            mockDocumentFilesCapability.savePdfDialog.mockResolvedValue('/tmp/out.pdf');
            mockConvertJobResult.mockResolvedValue({
                success: true,
                pdfPath: requireDocumentRef('/tmp/out.pdf'),
                jobId: requireJobId('convert-1'),
                pageSizes: [
                    {
                        width: 1293,
                        height: 1966,
                        dpi: 300,
                    },
                ],
            });
            const openConvertedPdf = vi.fn(async () => ({
                status: 'opened' as const,
                result: {
                    kind: 'pdf' as const,
                    originalPath: requireDocumentRef('/tmp/out.pdf'),
                    workingPath: requireDocumentRef('/tmp/out-working.pdf'),
                },
                presentation: null,
            }));

            const djvu = useDjvu();
            await djvu.openDjvuFile('/tmp/input.djvu');
            await djvu.convertToPdf(1, true, 'direct', openConvertedPdf);

            expect(openConvertedPdf).toHaveBeenCalledWith('/tmp/out.pdf', {
                rasterDisplayProfile: {
                    kind: 'trusted-raster-djvu',
                    sourcePagePixels: [
                        {
                            width: 1293,
                            height: 1966,
                        },
                    ],
                },
            });
            expect(getRegisteredPdfRasterDisplayProfileCountForTests()).toBe(0);
        });
        it('reuses the persistent PDF projection for repeated PDF-only actions', async () => {
            mockOpenJobResult.mockResolvedValue({
                success: true,
                pageCount: 1,
                jobId: requireJobId('view-1'),
            });
            mockDocumentFilesCapability.savePdfDialog.mockResolvedValue('/tmp/out.pdf');
            mockConvertJobResult.mockResolvedValue({
                success: true,
                pdfPath: requireDocumentRef('/tmp/out.pdf'),
                jobId: requireJobId('convert-1'),
            });
            const openConvertedPdf = vi.fn(async () => ({
                status: 'opened' as const,
                result: {
                    kind: 'pdf' as const,
                    originalPath: requireDocumentRef('/tmp/out.pdf'),
                    workingPath: requireDocumentRef('/tmp/out-working.pdf'),
                },
                presentation: null,
            }));
            const djvu = useDjvu();
            await djvu.openDjvuFile('/tmp/input.djvu');

            await expect(djvu.ensurePdfProjectionForAction('edit', openConvertedPdf, new AbortController().signal)).resolves.toBe(true);
            await expect(djvu.ensurePdfProjectionForAction('ocr', openConvertedPdf, new AbortController().signal)).resolves.toBe(true);

            expect(mockConvertJobResult).toHaveBeenCalledTimes(1);
            expect(mockConvertJobResult).toHaveBeenCalledWith(
                '/tmp/input.djvu',
                '/tmp/out.pdf',
                expect.objectContaining({
                    pdfStrategy: 'direct',
                    preserveBookmarks: true,
                    subsample: 1,
                }),
            );
        });

        it('ignores conversion progress from another request before claiming the job id', async () => {
            let progressCallback: ((progress: IDjvuProgress) => void) | null = null;
            mockElectronAPI.djvu.onProgress.mockImplementation((callback) => {
                progressCallback = callback;
                return vi.fn();
            });
            mockOpenJobResult.mockResolvedValue({
                success: true,
                pageCount: 1,
                jobId: requireJobId('view-1'),
            });
            mockDocumentFilesCapability.savePdfDialog.mockResolvedValue('/tmp/out.pdf');
            const conversionResult = createDeferred<IDjvuConvertResult>();
            const started = createDeferred<undefined>();
            mockConvertJobResult.mockImplementation((_source, _output, options) => {
                started.resolve(undefined);
                progressCallback?.({
                    jobId: requireJobId('foreign-job'),
                    requestId: requireRequestId('foreign-request'),
                    documentRef: requireDocumentRef('/tmp/input.djvu'),
                    phase: 'converting',
                    percent: 80,
                });
                progressCallback?.({
                    jobId: options.jobId!,
                    requestId: options.requestId!,
                    documentRef: requireDocumentRef('/tmp/input.djvu'),
                    phase: 'converting',
                    percent: 25,
                });
                return conversionResult.promise;
            });

            const djvu = useDjvu();
            await djvu.openDjvuFile('/tmp/input.djvu');
            const convertPromise = djvu.convertToPdf(
                1,
                true,
                'direct',
                vi.fn(async () => ({
                    status: 'opened' as const,
                    result: {
                        kind: 'pdf' as const,
                        originalPath: requireDocumentRef('/tmp/out.pdf'),
                        workingPath: requireDocumentRef('/tmp/out-working.pdf'),
                    },
                    presentation: null,
                })),
            );

            await started.promise;
            await Promise.resolve();
            await Promise.resolve();
            const admittedOptions = mockConvertJobResult.mock.calls[0]![2]!;
            (progressCallback as ((progress: IDjvuProgress) => void) | null)?.({
                jobId: admittedOptions.jobId!,
                requestId: admittedOptions.requestId!,
                documentRef: requireDocumentRef('/tmp/input.djvu'),
                phase: 'converting',
                percent: 25,
            });
            expect(djvu.conversionState.value.percent).toBe(25);
            expect(conversionResult.promise).not.toBeNull();
            const requestId = mockConvertJobResult.mock.calls[0]?.[2]?.requestId;
            conversionResult.resolve({
                success: true,
                pdfPath: requireDocumentRef('/tmp/out.pdf'),
                jobId: mockConvertJobResult.mock.calls[0]![2]!.jobId!,
                requestId: requestId!,
            });
            await convertPromise;
        });

        it('switches conversion phase to opening while handing off to openConvertedPdf and clears on completion', async () => {
            mockOpenJobResult.mockResolvedValue({
                success: true,
                pageCount: 1,
                jobId: requireJobId('view-1'),
            });
            mockDocumentFilesCapability.savePdfDialog.mockResolvedValue('/tmp/out.pdf');
            mockConvertJobResult.mockResolvedValue({
                success: true,
                pdfPath: requireDocumentRef('/tmp/out.pdf'),
                jobId: requireJobId('convert-opening'),
            });

            const djvu = useDjvu();
            await djvu.openDjvuFile('/tmp/input.djvu');

            const openDeferred = createDeferred<TDocumentOpenOutcome>();
            const openStarted = createDeferred<undefined>();
            let stateDuringOpen: typeof djvu.conversionState.value | null = null;
            const openConvertedPdf = vi.fn(() => {
                stateDuringOpen = { ...djvu.conversionState.value };
                openStarted.resolve(undefined);
                return openDeferred.promise;
            });

            const convertPromise = djvu.convertToPdf(1, true, 'direct', openConvertedPdf);
            await openStarted.promise;

            expect(stateDuringOpen).toEqual({
                isConverting: true,
                phase: 'opening',
                percent: 100,
            });
            expect(djvu.conversionState.value).toEqual({
                isConverting: true,
                phase: 'opening',
                percent: 100,
            });

            openDeferred.resolve({
                status: 'opened',
                result: {
                    kind: 'pdf',
                    originalPath: requireDocumentRef('/tmp/out.pdf'),
                    workingPath: requireDocumentRef('/tmp/out-working.pdf'),
                },
                presentation: null,
            });
            await expect(convertPromise).resolves.toBe('/tmp/out.pdf');
            expect(djvu.conversionState.value).toEqual({
                isConverting: false,
                phase: null,
                percent: 0,
            });
        });
    });
});
