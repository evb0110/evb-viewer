import type { TRegisteredHandler } from '@tests/unit/electron/helpers/ipcRegistryHarness';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import { OCR_PLATFORM_FEATURE } from '@contracts/ocrPlatformFeature';
import { AVAILABLE_OCR_LANGUAGE_CODES } from '@contracts/ocrLanguages';
import {
    cancelMainOperationsForClosingWorkingCopy,
    resetMainOperationLifecycleForTests,
    snapshotCancellableWorkingCopyDependents,
    snapshotMainOperations,
} from '@electron/operation-lifecycle/mainOperationLifecycle';
import { registerPlatformFeatureHandlers } from '@electron/platform-ipc/validatedIpcRegistrar';

const mocks = vi.hoisted(() => ({
    handlers: new Map<string, TRegisteredHandler>(),
    handleOcrCreateSearchablePdfAsync: vi.fn(),
    handleOcrCancel: vi.fn(),
    handleOcrAcknowledgeResultFile: vi.fn(),
    getPdfPageCount: vi.fn<(path: string, options?: { signal?: AbortSignal }) => Promise<number>>(),
    getWorkingCopyBackingEntry: vi.fn(),
    readDocumentTextSnapshot: vi.fn(),
    readDocumentTextWindow: vi.fn(),
    resolveAllowedReadPath: vi.fn<(path: string) => Promise<string | null>>(),
    runWithWorkingCopyReadBacking: vi.fn(),
    ensureWorkingCopyMaterialized: vi.fn(),
    requireManagedWorkingCopyPath: vi.fn<(path: string) => Promise<string>>(),
    resolveAllowedWritePath: vi.fn<(path: string) => Promise<string | null>>(),
}));

vi.mock('electron', () => ({
    app: { isPackaged: false },
    BrowserWindow: { fromWebContents: vi.fn(() => null) },
    ipcMain: { handle: vi.fn() },
}));
vi.mock('@electron/utils/createLogger', () => ({
    createLogger: () => ({
        debug: vi.fn(),
        info: vi.fn(),
        warn: vi.fn(),
        error: vi.fn(),
    }),
}));

vi.mock('@electron/utils/pathValidator', () => ({
    resolveAllowedReadPath: mocks.resolveAllowedReadPath,
    resolveAllowedWritePath: mocks.resolveAllowedWritePath,
}));
vi.mock('@electron/file-access/documentStore', async () => {
    class WorkingCopyMaterializationError extends Error {
        readonly code: string;
        readonly retryable: boolean;

        constructor(code: string, message: string, options: { retryable?: boolean } = {}) {
            super(message);
            this.name = 'WorkingCopyMaterializationError';
            this.code = code;
            this.retryable = options.retryable ?? false;
        }
    }
    return {
        ...(await vi.importActual<Record<string, unknown>>('@electron/file-access/documentStore')),
        requireManagedWorkingCopyPath: (path: string) => mocks.requireManagedWorkingCopyPath(path),
        getWorkingCopyBackingEntry: mocks.getWorkingCopyBackingEntry,
        runWithWorkingCopyReadBacking: (...args: unknown[]) => mocks.runWithWorkingCopyReadBacking(...args),
        ensureWorkingCopyMaterialized: (...args: unknown[]) => mocks.ensureWorkingCopyMaterialized(...args),
        WorkingCopyMaterializationError,
    };
});

vi.mock('@electron/features/ocr/main/jobManager', () => ({
    handleOcrCreateSearchablePdfAsync: mocks.handleOcrCreateSearchablePdfAsync,
    handleOcrCancel: mocks.handleOcrCancel,
    handleOcrAcknowledgeResultFile: mocks.handleOcrAcknowledgeResultFile,
    subscribeManagedOcrProgress: vi.fn(),
}));
vi.mock('@electron/pdf/pdfPageCount', () => ({
    getPdfPageCount: mocks.getPdfPageCount,
}));
vi.mock('@electron/features/ocr/main/documentText', () => ({
    readDocumentTextSnapshot: (...args: unknown[]) => mocks.readDocumentTextSnapshot(...args),
    readDocumentTextWindow: (...args: unknown[]) => mocks.readDocumentTextWindow(...args),
}));

const { ocrMainBindings } = await import('@electron/features/ocr/mainBindings');

function registerOcrFeatureHandlers() {
    const registrar: Parameters<typeof registerPlatformFeatureHandlers>[0] = {
        handle: (channel, handler) => {
            mocks.handlers.set(channel, (...args: unknown[]) => Reflect.apply(handler, undefined, args));
        },
    };
    registerPlatformFeatureHandlers(registrar, OCR_PLATFORM_FEATURE, ocrMainBindings);
}

function createMockSender(id: number) {
    return {
        id,
        isDestroyed: vi.fn(() => false),
        once: vi.fn(),
        on: vi.fn(),
        removeListener: vi.fn(),
    };
}

function getHandler(channel: string) {
    const handler = mocks.handlers.get(channel);
    if (!handler) {
        throw new Error(`IPC handler is not registered for channel "${channel}"`);
    }
    return handler;
}

describe('OCR platform feature main bindings', () => {
    beforeEach(() => {
        mocks.handlers.clear();
        vi.clearAllMocks();
        resetMainOperationLifecycleForTests();
        mocks.resolveAllowedReadPath.mockResolvedValue('/tmp/working-copy.pdf');
        mocks.resolveAllowedWritePath.mockResolvedValue('/tmp/working-copy.pdf');
        mocks.getWorkingCopyBackingEntry.mockReturnValue(null);
        mocks.runWithWorkingCopyReadBacking.mockImplementation(
            async (_logicalPath: string, operation: (physicalPath: string) => Promise<unknown>) =>
                operation('/Users/alice/Documents/source.pdf'),
        );
        mocks.ensureWorkingCopyMaterialized.mockImplementation(async (path: string) => ({
            logicalRef: path,
            physicalWorkingCopyPath: path,
            sourceFingerprint: '',
        }));
        mocks.requireManagedWorkingCopyPath.mockImplementation(async (path: string) => path);
        mocks.getPdfPageCount.mockResolvedValue(10);

        mocks.handleOcrCreateSearchablePdfAsync.mockResolvedValue({
            started: true,
            jobId: 'default-job-id',
        });
        mocks.handleOcrCancel.mockReturnValue({ canceled: true });
        mocks.handleOcrAcknowledgeResultFile.mockResolvedValue({ cleaned: true });
        mocks.readDocumentTextSnapshot.mockResolvedValue({ pages: [] });
        mocks.readDocumentTextWindow.mockResolvedValue({ pages: [] });
        registerOcrFeatureHandlers();
    });

    it('keeps lazy OCR catalog reads on the logical path while using its physical backing', async () => {
        const logicalPath = '/tmp/evb-working-copy/lazy.pdf';
        const physicalPath = '/Users/alice/Documents/source.pdf';
        const revision = 'ocr-revision';
        mocks.requireManagedWorkingCopyPath.mockResolvedValue(logicalPath);
        mocks.getWorkingCopyBackingEntry.mockReturnValue({ backingState: 'lazy-original' });
        mocks.runWithWorkingCopyReadBacking.mockImplementation(
            async (
                logicalRef: string,
                operation: (physicalReadPath: string) => Promise<unknown>,
                options: { ownerWebContentsId?: number },
            ) => {
                expect(logicalRef).toBe(logicalPath);
                expect(options).toEqual({ ownerWebContentsId: 31 });
                return operation(physicalPath);
            },
        );

        const snapshotHandler = getHandler('ocr:resolveDocumentTextCatalog');
        await snapshotHandler({ sender: createMockSender(31) }, logicalPath, revision, 1);

        expect(mocks.resolveAllowedReadPath).not.toHaveBeenCalled();
        expect(mocks.resolveAllowedWritePath).toHaveBeenCalledWith(logicalPath);
        expect(mocks.readDocumentTextSnapshot).toHaveBeenCalledWith(logicalPath, physicalPath, revision, 1, expect.any(AbortSignal));
    });

    it('cancels a renderer-owned scalar catalog read through the OCR request id', async () => {
        const logicalPath = '/tmp/working-copy.pdf';
        const requestId = 'docx-export-catalog-1';
        let releaseRead: (() => void) | undefined;
        const readGate = new Promise<void>((resolve) => {
            releaseRead = resolve;
        });
        mocks.handleOcrCancel.mockReturnValue({
            canceled: false,
            reason: 'not-found',
        });
        mocks.readDocumentTextSnapshot.mockImplementationOnce(async (...args: unknown[]) => {
            const signal = args[4] as AbortSignal;
            await readGate;
            signal.throwIfAborted();
            return { pages: [] };
        });

        const readPromise = getHandler('ocr:resolveDocumentTextCatalog')(
            { sender: createMockSender(43) },
            logicalPath,
            'ocr-revision',
            1,
            requestId,
        );
        await vi.waitFor(() => expect(mocks.readDocumentTextSnapshot).toHaveBeenCalledTimes(1));

        expect(getHandler('ocr:cancel')({ sender: createMockSender(43) }, requestId)).toMatchObject({ canceled: true });
        const signal = mocks.readDocumentTextSnapshot.mock.calls[0]?.[4] as AbortSignal;
        expect(signal.aborted).toBe(true);

        releaseRead?.();
        await expect(readPromise).rejects.toMatchObject({ name: 'AbortError' });
    });

    it('cancels a searchable PDF while its working copy is still preparing, before any OCR job starts', async () => {
        mocks.ensureWorkingCopyMaterialized.mockImplementationOnce(
            (_path: string, options: { signal: AbortSignal }) =>
                new Promise((_resolve, reject) => {
                    options.signal.addEventListener('abort', () => reject(new Error('Working-copy materialization was cancelled')), {
                        once: true,
                    });
                }),
        );
        mocks.handleOcrCancel.mockReturnValue({
            canceled: false,
            reason: 'not-found',
        });

        const startPromise = getHandler('ocr:createSearchablePdf')(
            { sender: createMockSender(51) },
            '/tmp/working-copy.pdf',
            [
                {
                    pageNumber: 1,
                    languages: ['eng'],
                },
            ],
            'ocr-cancel-while-preparing',
        );
        await vi.waitFor(() => expect(mocks.ensureWorkingCopyMaterialized).toHaveBeenCalledTimes(1));

        expect(getHandler('ocr:cancel')({ sender: createMockSender(51) }, 'ocr-cancel-while-preparing')).toMatchObject({ canceled: true });
        await expect(startPromise).resolves.toMatchObject({ started: false });
        expect(mocks.handleOcrCreateSearchablePdfAsync).not.toHaveBeenCalled();
    });

    it('returns typed invalid-request details for malformed OCR cancel payloads', async () => {
        const handler = getHandler('ocr:cancel');

        const result = (await handler({ sender: createMockSender(20) }, '')) as {
            canceled: boolean;
            reason?: string;
            error?: string;
            errorEnvelope?: {
                code: string;
                retryable: boolean;
            };
        };

        expect(result).toMatchObject({
            canceled: false,
            reason: 'invalid-request',
            errorEnvelope: {
                code: 'OCR_INVALID_PAYLOAD',
                retryable: false,
            },
        });
        expect(result.error).toContain('requestId');
        expect(mocks.handleOcrCancel).not.toHaveBeenCalled();
    });

    it('rejects unmanaged OCR catalog paths', async () => {
        mocks.requireManagedWorkingCopyPath.mockRejectedValue(new Error('not managed'));

        const handler = getHandler('ocr:resolveDocumentTextCatalog');
        await expect(handler({ sender: createMockSender(32) }, '/Users/alice/Documents/unmanaged.pdf', 'ocr-revision', 1)).rejects.toThrow(
            'sourcePdfPath is not a managed working copy: not managed',
        );
        expect(mocks.runWithWorkingCopyReadBacking).not.toHaveBeenCalled();
        expect(mocks.readDocumentTextSnapshot).not.toHaveBeenCalled();
    });

    it('normalizes searchable PDF OCR options before queuing the worker job', async () => {
        const handler = getHandler('ocr:createSearchablePdf');
        const result = (await handler(
            { sender: createMockSender(16) },
            '/tmp/working-copy.pdf',
            [
                {
                    pageNumber: 1,
                    languages: ['eng'],
                },
            ],
            'job-options',
            {
                renderDpi: 299.6,
                qualityProfile: 'poor-scan',
                preprocessingMode: 'clean',
                pageSegmentationMode: 11,
            },
        )) as { started: boolean };

        expect(result.started).toBe(true);
        expect(mocks.handleOcrCreateSearchablePdfAsync).toHaveBeenCalledWith(
            expect.anything(),
            '/tmp/working-copy.pdf',
            [
                {
                    pageNumber: 1,
                    languages: ['eng'],
                },
            ],
            'job-options',
            {
                renderDpi: 300,
                qualityProfile: 'poor-scan',
                preprocessingMode: 'clean',
                pageSegmentationMode: 11,
            },
            expect.any(AbortSignal),
        );
    });

    it('rejects invalid searchable PDF OCR options before queuing the worker job', async () => {
        const handler = getHandler('ocr:createSearchablePdf');
        const result = (await handler(
            { sender: createMockSender(18) },
            '/tmp/working-copy.pdf',
            [
                {
                    pageNumber: 1,
                    languages: ['eng'],
                },
            ],
            'job-invalid-options',
            { pageSegmentationMode: 99 },
        )) as {
            started: boolean;
            error?: string;
            errorEnvelope?: {
                code: string;
                retryable: boolean;
            };
        };

        expect(result.started).toBe(false);
        expect(result.error).toContain('pageSegmentationMode');
        expect(result.errorEnvelope).toMatchObject({
            code: 'OCR_INVALID_PAYLOAD',
            retryable: false,
        });
        expect(mocks.handleOcrCreateSearchablePdfAsync).not.toHaveBeenCalled();
    });

    it('accepts up to 4 languages and rejects requests exceeding 4 languages, including across per-page overrides', async () => {
        const handler = getHandler('ocr:createSearchablePdf');
        const fourLanguageResult = (await handler(
            { sender: createMockSender(20) },
            '/tmp/working-copy.pdf',
            {
                kind: 'all',
                pageCount: 2,
                languages: ['heb', 'eng', 'ell', 'rus'],
            },
            'job-four-languages',
        )) as { started: boolean };
        expect(fourLanguageResult).toMatchObject({ started: true });
        mocks.handleOcrCreateSearchablePdfAsync.mockClear();

        const overCapResult = (await handler(
            { sender: createMockSender(21) },
            '/tmp/working-copy.pdf',
            {
                kind: 'all',
                pageCount: 2,
                languages: ['eng', 'rus', 'ell', 'heb', 'deu'],
            },
            'job-five-languages',
        )) as {
            started: boolean;
            error: string;
            errorEnvelope?: {
                code: string;
                retryable: boolean;
            };
        };

        expect(overCapResult).toMatchObject({
            started: false,
            errorEnvelope: {
                code: 'OCR_INVALID_PAYLOAD',
                retryable: false,
            },
        });

        const mixedPageResult = (await handler(
            { sender: createMockSender(22) },
            '/tmp/working-copy.pdf',
            [
                {
                    pageNumber: 1,
                    languages: ['eng', 'rus'],
                },
                {
                    pageNumber: 2,
                    languages: ['ell', 'heb'],
                },
                {
                    pageNumber: 3,
                    languages: ['deu'],
                },
            ],
            'job-mixed-page-languages',
        )) as {
            started: boolean;
            errorEnvelope?: {
                code: string;
                retryable: boolean;
            };
        };

        expect(mixedPageResult).toMatchObject({
            started: false,
            errorEnvelope: {
                code: 'OCR_INVALID_PAYLOAD',
                retryable: false,
            },
        });
        await expect(
            handler(
                { sender: createMockSender(23) },
                '/tmp/working-copy.pdf',
                {
                    kind: 'all',
                    pageCount: 1,
                    languages: [...AVAILABLE_OCR_LANGUAGE_CODES],
                },
                'job-all-supported-languages',
            ),
        ).resolves.toMatchObject({
            started: false,
            errorEnvelope: {
                code: 'OCR_INVALID_PAYLOAD',
                retryable: false,
            },
        });
        expect(mocks.handleOcrCreateSearchablePdfAsync).not.toHaveBeenCalled();
    });

    it('refuses pages past the document and duplicate explicit pages before any model is prepared', async () => {
        mocks.getPdfPageCount.mockResolvedValue(2);
        const handler = getHandler('ocr:createSearchablePdf');
        const invalidPayload = {
            started: false,
            errorEnvelope: {
                code: 'OCR_INVALID_PAYLOAD',
                retryable: false,
            },
        };

        await expect(
            handler({ sender: createMockSender(24) }, '/tmp/working-copy.pdf', [{ pageNumber: 3, languages: ['eng'] }], 'job-past-end'),
        ).resolves.toMatchObject({
            ...invalidPayload,
            error: 'pages: page 3 is outside the document, which has 2 pages',
        });
        await expect(
            handler(
                { sender: createMockSender(25) },
                '/tmp/working-copy.pdf',
                { kind: 'range', firstPage: 1, lastPage: 3, languages: ['eng'] },
                'job-range-past-end',
            ),
        ).resolves.toMatchObject({
            ...invalidPayload,
            error: 'pages: page 3 is outside the document, which has 2 pages',
        });
        await expect(
            handler(
                { sender: createMockSender(26) },
                '/tmp/working-copy.pdf',
                [
                    { pageNumber: 1, languages: ['eng'] },
                    { pageNumber: 1, languages: ['eng'] },
                ],
                'job-duplicate-pages',
            ),
        ).resolves.toMatchObject({
            ...invalidPayload,
            error: 'pages lists page 1 more than once',
        });
        expect(mocks.handleOcrCreateSearchablePdfAsync).not.toHaveBeenCalled();

        await expect(
            handler(
                { sender: createMockSender(27) },
                '/tmp/working-copy.pdf',
                [
                    { pageNumber: 2, languages: ['eng'] },
                    { pageNumber: 1, languages: ['eng'] },
                ],
                'job-last-page',
            ),
        ).resolves.toMatchObject({ started: true });
        expect(mocks.handleOcrCreateSearchablePdfAsync).toHaveBeenCalledWith(
            expect.anything(),
            '/tmp/working-copy.pdf',
            [
                { pageNumber: 1, languages: ['eng'] },
                { pageNumber: 2, languages: ['eng'] },
            ],
            'job-last-page',
            {},
            expect.any(AbortSignal),
        );
    });

    it('rejects disallowed sourcePdfPath before queuing OCR worker job', async () => {
        mocks.ensureWorkingCopyMaterialized.mockRejectedValue(new Error('sourcePdfPath is not a managed working copy'));

        const handler = getHandler('ocr:createSearchablePdf');
        const result = (await handler(
            { sender: createMockSender(14) },
            '/tmp/outside.pdf',
            [
                {
                    pageNumber: 1,
                    languages: ['eng'],
                },
            ],
            'job-invalid-working-copy-path',
        )) as {
            started: boolean;
            errorEnvelope?: {
                code: string;
                retryable: boolean;
            };
            error?: string;
        };

        expect(result.started).toBe(false);
        expect(result.error).toContain('sourcePdfPath');
        expect(result.errorEnvelope).toMatchObject({
            code: 'OCR_INVALID_PAYLOAD',
            retryable: false,
        });
        expect(mocks.handleOcrCreateSearchablePdfAsync).not.toHaveBeenCalled();
    });

    it('does not expose stack details in generic searchable PDF failures', async () => {
        mocks.handleOcrCreateSearchablePdfAsync.mockRejectedValue(new Error('worker exploded with a private stack'));

        const handler = getHandler('ocr:createSearchablePdf');
        const result = (await handler(
            { sender: createMockSender(19) },
            '/tmp/working-copy.pdf',
            [
                {
                    pageNumber: 1,
                    languages: ['eng'],
                },
            ],
            'job-generic-failure',
        )) as {
            started: boolean;
            errorEnvelope?: {
                code: string;
                message: string;
                details?: {
                    timestamp: number;
                    details?: string;
                };
            };
        };

        expect(result.started).toBe(false);
        expect(result.errorEnvelope).toMatchObject({
            code: 'OCR_INTERNAL_ERROR',
            message: 'worker exploded with a private stack',
        });
        expect(result.errorEnvelope?.details?.details).toBeUndefined();
    });

    it.each([
        {
            channel: 'ocr:resolveDocumentTextCatalog',
            resolver: 'readDocumentTextSnapshot',
            args: [1],
        },
        {
            channel: 'ocr:resolveDocumentTextCatalogWindow',
            resolver: 'readDocumentTextWindow',
            args: [1, 1, 1],
        },
    ] as const)('aborts $channel when its working copy closes mid-read (SRCH-006)', async ({ channel, resolver, args }) => {
        const logicalPath = '/tmp/working-copy.pdf';
        let observedSignal: AbortSignal | undefined;
        mocks[resolver].mockImplementation(async (...resolverArgs: unknown[]) => {
            observedSignal = resolverArgs[4] as AbortSignal | undefined;
            expect(snapshotCancellableWorkingCopyDependents(logicalPath)).toHaveLength(1);
            expect(
                cancelMainOperationsForClosingWorkingCopy(logicalPath, 'working copy closed', { isRegistrationCurrent: () => true }),
            ).toHaveLength(1);
            observedSignal?.throwIfAborted();
            return { pages: [] };
        });

        await expect(getHandler(channel)({ sender: createMockSender(41) }, logicalPath, 'ocr-revision', ...args)).rejects.toThrow(
            'working copy closed',
        );
        expect(observedSignal?.aborted).toBe(true);
        expect(snapshotMainOperations()).toEqual([]);
    });
});
