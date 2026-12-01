import {EventEmitter} from 'node:events';
import {mkdtemp, rm, truncate, writeFile} from 'node:fs/promises';
import {tmpdir} from 'node:os';
import {join} from 'node:path';
import {createOcrEnginePool} from '@electron/features/ocr/main/ocrEnginePool';
import {createOcrEngineHost, OcrEngineHostExitError} from '@electron/features/ocr/main/ocrEngineHostClient';
import {getUnprovenNativeTerminationDetail} from '@electron/utils/nativeTerminationProof';
import * as v from 'valibot';
import {createOcrPassInitKey, OCR_PASS_PLANS_SCHEMA} from '@contracts/browserOcrEngine';
import {encodePnm, isBilevelPnm} from '@ocr-core/ppmRaster';
import {recognizeOcrPages} from '@ocr-core/recognizeOcrPages';
import {createTesseractEngine, resolveTesseractRequestModels} from '@ocr-core/tesseractEngine';
import {createTesseractPassPlan} from '@ocr-core/tesseractRecipe';
import {OCR_ENGINE_SERVICE_NAME} from '@electron/processDeathRecovery';
import {
    decodeOcrEngineHostEvent,
    type TOcrEngineHostEvent,
    type TOcrEngineHostRequest,
} from '@electron/features/ocr/main/ocrEngineHostProtocol';
import {JobBroker} from '@electron/resources/jobBroker';
import type {TRegisteredHandler} from '@tests/unit/electron/helpers/ipcRegistryHarness';
import {tesseractHocr} from '@tests/helpers/tesseractHocr';
import {afterEach, beforeEach, describe, expect, it, onTestFinished, vi} from 'vitest';
import {OCR_PLATFORM_FEATURE} from '@contracts/ocrPlatformFeature';
import {AVAILABLE_OCR_LANGUAGE_CODES} from '@contracts/ocrLanguages';
import {
    cancelMainOperationsForClosingWorkingCopy,
    resetMainOperationLifecycleForTests,
    snapshotCancellableWorkingCopyDependents,
    snapshotMainOperations,
} from '@electron/operation-lifecycle/mainOperationLifecycle';
import {registerPlatformFeatureHandlers} from '@electron/platform-ipc/validatedIpcRegistrar';

const mocks = vi.hoisted(() => ({
    handlers: new Map<string, TRegisteredHandler>(),
    handleOcrCreateSearchablePdfAsync: vi.fn(),
    handleOcrCancel: vi.fn(),
    handleOcrAcknowledgeResultFile: vi.fn(),
    getPdfPageCount: vi.fn<(path: string, options?: {signal?: AbortSignal}) => Promise<number>>(),
    getWorkingCopyBackingEntry: vi.fn(),
    readDocumentTextSnapshot: vi.fn(),
    readDocumentTextWindow: vi.fn(),
    resolveAllowedReadPath: vi.fn<(path: string) => Promise<string | null>>(),
    runWithWorkingCopyReadBacking: vi.fn(),
    ensureWorkingCopyMaterialized: vi.fn(),
    requireManagedWorkingCopyPath: vi.fn<(path: string) => Promise<string>>(),
    resolveAllowedWritePath: vi.fn<(path: string) => Promise<string | null>>(),
}));

const utility = vi.hoisted(() => ({
    fork: undefined as unknown as (path: string, args: string[], options: {serviceName?: string}) => unknown,
}));

vi.mock('electron', () => ({
    app: {isPackaged: false},
    BrowserWindow: {fromWebContents: vi.fn(() => null)},
    ipcMain: {handle: vi.fn()},
    utilityProcess: {fork: (path: string, args: string[], options: {serviceName?: string}) => utility.fork(path, args, options)},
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

        constructor(code: string, message: string, options: {retryable?: boolean} = {}) {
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

const {ocrMainBindings} = await import('@electron/features/ocr/mainBindings');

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
        mocks.handleOcrCancel.mockReturnValue({canceled: true});
        mocks.handleOcrAcknowledgeResultFile.mockResolvedValue({cleaned: true});
        mocks.readDocumentTextSnapshot.mockResolvedValue({pages: []});
        mocks.readDocumentTextWindow.mockResolvedValue({pages: []});
        registerOcrFeatureHandlers();
    });

    it('keeps lazy OCR catalog reads on the logical path while using its physical backing', async () => {
        const logicalPath = '/tmp/evb-working-copy/lazy.pdf';
        const physicalPath = '/Users/alice/Documents/source.pdf';
        const revision = 'ocr-revision';
        mocks.requireManagedWorkingCopyPath.mockResolvedValue(logicalPath);
        mocks.getWorkingCopyBackingEntry.mockReturnValue({backingState: 'lazy-original'});
        mocks.runWithWorkingCopyReadBacking.mockImplementation(
            async (
                logicalRef: string,
                operation: (physicalReadPath: string) => Promise<unknown>,
                options: {ownerWebContentsId?: number},
            ) => {
                expect(logicalRef).toBe(logicalPath);
                expect(options).toEqual({ownerWebContentsId: 31});
                return operation(physicalPath);
            },
        );

        const snapshotHandler = getHandler('ocr:resolveDocumentTextCatalog');
        await snapshotHandler({sender: createMockSender(31)}, logicalPath, revision, 1);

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
            return {pages: []};
        });

        const readPromise = getHandler('ocr:resolveDocumentTextCatalog')(
            {sender: createMockSender(43)},
            logicalPath,
            'ocr-revision',
            1,
            requestId,
        );
        await vi.waitFor(() => expect(mocks.readDocumentTextSnapshot).toHaveBeenCalledTimes(1));

        expect(getHandler('ocr:cancel')({sender: createMockSender(43)}, requestId)).toMatchObject({canceled: true});
        const signal = mocks.readDocumentTextSnapshot.mock.calls[0]?.[4] as AbortSignal;
        expect(signal.aborted).toBe(true);

        releaseRead?.();
        await expect(readPromise).rejects.toMatchObject({name: 'AbortError'});
    });

    it('cancels a renderer-owned window catalog read through the OCR request id', async () => {
        const logicalPath = '/tmp/working-copy.pdf';
        const requestId = 'docx-export-window-catalog-1';
        let releaseRead: (() => void) | undefined;
        const readGate = new Promise<void>((resolve) => {
            releaseRead = resolve;
        });
        mocks.handleOcrCancel.mockReturnValue({
            canceled: false,
            reason: 'not-found',
        });
        mocks.readDocumentTextWindow.mockImplementationOnce(async (...args: unknown[]) => {
            const signal = args[4] as AbortSignal;
            await readGate;
            signal.throwIfAborted();
            return {pages: []};
        });

        const readPromise = getHandler('ocr:resolveDocumentTextCatalogWindow')(
            {sender: createMockSender(44)},
            logicalPath,
            'ocr-revision',
            1,
            64,
            100_001,
            requestId,
        );
        await vi.waitFor(() => expect(mocks.readDocumentTextWindow).toHaveBeenCalledTimes(1));

        expect(getHandler('ocr:cancel')({sender: createMockSender(44)}, requestId)).toMatchObject({canceled: true});
        const signal = mocks.readDocumentTextWindow.mock.calls[0]?.[4] as AbortSignal;
        expect(signal.aborted).toBe(true);

        releaseRead?.();
        await expect(readPromise).rejects.toMatchObject({name: 'AbortError'});
    });

    it('cancels a searchable PDF while its working copy is still preparing, before any OCR job starts', async () => {
        mocks.ensureWorkingCopyMaterialized.mockImplementationOnce(
            (_path: string, options: {signal: AbortSignal}) =>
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
            {sender: createMockSender(51)},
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

        expect(getHandler('ocr:cancel')({sender: createMockSender(51)}, 'ocr-cancel-while-preparing')).toMatchObject({canceled: true});
        await expect(startPromise).resolves.toMatchObject({started: false});
        expect(mocks.handleOcrCreateSearchablePdfAsync).not.toHaveBeenCalled();
    });

    it('cancels a searchable PDF whose working copy closes while its pages are counted, before any OCR job starts', async () => {
        const logicalPath = '/tmp/working-copy.pdf';
        let closed: ReturnType<typeof cancelMainOperationsForClosingWorkingCopy> = null;
        mocks.getPdfPageCount.mockImplementationOnce(async (_path, options) => {
            // The close sees the count as a dependent of the working copy and stops it.
            expect(snapshotCancellableWorkingCopyDependents(logicalPath)).toHaveLength(1);
            closed = cancelMainOperationsForClosingWorkingCopy(logicalPath, 'working copy closed', {isRegistrationCurrent: () => true});
            options?.signal?.throwIfAborted();
            return 10;
        });

        await expect(
            getHandler('ocr:createSearchablePdf')(
                {sender: createMockSender(52)},
                logicalPath,
                {kind: 'all', pageCount: 2, languages: ['eng']},
                'ocr-close-while-counting',
            ),
        ).resolves.toMatchObject({started: false, error: 'working copy closed'});
        expect(closed).toHaveLength(1);
        expect(mocks.handleOcrCreateSearchablePdfAsync).not.toHaveBeenCalled();
        expect(snapshotMainOperations()).toEqual([]);
    });

    it('rejects unmanaged OCR catalog paths', async () => {
        mocks.requireManagedWorkingCopyPath.mockRejectedValue(new Error('not managed'));

        const handler = getHandler('ocr:resolveDocumentTextCatalog');
        await expect(handler({sender: createMockSender(32)}, '/Users/alice/Documents/unmanaged.pdf', 'ocr-revision', 1)).rejects.toThrow(
            'sourcePdfPath is not a managed working copy: not managed',
        );
        expect(mocks.runWithWorkingCopyReadBacking).not.toHaveBeenCalled();
        expect(mocks.readDocumentTextSnapshot).not.toHaveBeenCalled();
    });

    it('marks timeout start failures as typed retriable errors', async () => {
        mocks.handleOcrCreateSearchablePdfAsync.mockResolvedValue({
            started: false,
            jobId: 'job-timeout',
            error: 'qpdf timed out after 5000ms',
        });

        const handler = getHandler('ocr:createSearchablePdf');
        const result = (await handler(
            {sender: createMockSender(12)},
            '/tmp/working-copy.pdf',
            [
                {
                    pageNumber: 1,
                    languages: ['eng'],
                },
            ],
            'job-timeout',
        )) as {
            started: boolean;
            errorEnvelope?: {
                code: string;
                retryable: boolean;
            };
        };

        expect(result.started).toBe(false);
        expect(result.errorEnvelope).toMatchObject({
            code: 'OCR_INTERNAL_ERROR',
            retryable: true,
        });
    });

    it('uses the typed start-failure code instead of reparsing the message', async () => {
        mocks.handleOcrCreateSearchablePdfAsync.mockResolvedValue({
            started: false,
            jobId: 'job-duplicate',
            error: 'OCR job with id "job-duplicate" already exists',
            errorCode: 'OCR_QUEUE_BACKPRESSURE',
        });

        const handler = getHandler('ocr:createSearchablePdf');
        const result = (await handler(
            {sender: createMockSender(14)},
            '/tmp/working-copy.pdf',
            [
                {
                    pageNumber: 1,
                    languages: ['eng'],
                },
            ],
            'job-duplicate',
        )) as {
            started: boolean;
            errorCode?: string;
            errorEnvelope?: {
                code: string;
                retryable: boolean;
            };
        };

        expect(result.started).toBe(false);
        expect(result.errorCode).toBeUndefined();
        expect(result.errorEnvelope).toMatchObject({
            code: 'OCR_QUEUE_BACKPRESSURE',
            retryable: true,
        });
    });

    it('normalizes searchable PDF OCR options before queuing the worker job', async () => {
        const handler = getHandler('ocr:createSearchablePdf');
        const result = (await handler(
            {sender: createMockSender(16)},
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
        )) as {started: boolean};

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

    it('preserves legacy numeric render DPI for searchable PDF jobs', async () => {
        const handler = getHandler('ocr:createSearchablePdf');
        await handler(
            {sender: createMockSender(17)},
            '/tmp/working-copy.pdf',
            [
                {
                    pageNumber: 1,
                    languages: ['eng'],
                },
            ],
            'job-legacy-dpi',
            240,
        );

        expect(mocks.handleOcrCreateSearchablePdfAsync).toHaveBeenCalledWith(
            expect.anything(),
            '/tmp/working-copy.pdf',
            [
                {
                    pageNumber: 1,
                    languages: ['eng'],
                },
            ],
            'job-legacy-dpi',
            {renderDpi: 240},
            expect.any(AbortSignal),
        );
    });

    it('rejects invalid searchable PDF OCR options before queuing the worker job', async () => {
        const handler = getHandler('ocr:createSearchablePdf');
        const result = (await handler(
            {sender: createMockSender(18)},
            '/tmp/working-copy.pdf',
            [
                {
                    pageNumber: 1,
                    languages: ['eng'],
                },
            ],
            'job-invalid-options',
            {pageSegmentationMode: 99},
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
            {sender: createMockSender(20)},
            '/tmp/working-copy.pdf',
            {
                kind: 'all',
                pageCount: 2,
                languages: ['heb', 'eng', 'ell', 'rus'],
            },
            'job-four-languages',
        )) as {started: boolean};
        expect(fourLanguageResult).toMatchObject({started: true});
        mocks.handleOcrCreateSearchablePdfAsync.mockClear();

        const overCapResult = (await handler(
            {sender: createMockSender(21)},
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
            {sender: createMockSender(22)},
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
                {sender: createMockSender(23)},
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
            handler({sender: createMockSender(24)}, '/tmp/working-copy.pdf', [{pageNumber: 3, languages: ['eng']}], 'job-past-end'),
        ).resolves.toMatchObject({
            ...invalidPayload,
            error: 'pages: page 3 is outside the document, which has 2 pages',
        });
        await expect(
            handler(
                {sender: createMockSender(25)},
                '/tmp/working-copy.pdf',
                {kind: 'range', firstPage: 1, lastPage: 3, languages: ['eng']},
                'job-range-past-end',
            ),
        ).resolves.toMatchObject({
            ...invalidPayload,
            error: 'pages: page 3 is outside the document, which has 2 pages',
        });
        await expect(
            handler(
                {sender: createMockSender(26)},
                '/tmp/working-copy.pdf',
                [
                    {pageNumber: 1, languages: ['eng']},
                    {pageNumber: 1, languages: ['eng']},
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
                {sender: createMockSender(27)},
                '/tmp/working-copy.pdf',
                [
                    {pageNumber: 2, languages: ['eng']},
                    {pageNumber: 1, languages: ['eng']},
                ],
                'job-last-page',
            ),
        ).resolves.toMatchObject({started: true});
        expect(mocks.handleOcrCreateSearchablePdfAsync).toHaveBeenCalledWith(
            expect.anything(),
            '/tmp/working-copy.pdf',
            [
                {pageNumber: 1, languages: ['eng']},
                {pageNumber: 2, languages: ['eng']},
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
            {sender: createMockSender(14)},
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
            {sender: createMockSender(19)},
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

    it('returns typed invalid-request details for malformed OCR cancel payloads', async () => {
        const handler = getHandler('ocr:cancel');

        const result = (await handler({sender: createMockSender(20)}, '')) as {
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
    ] as const)('aborts $channel when its working copy closes mid-read (SRCH-006)', async ({channel, resolver, args}) => {
        const logicalPath = '/tmp/working-copy.pdf';
        let observedSignal: AbortSignal | undefined;
        mocks[resolver].mockImplementation(async (...resolverArgs: unknown[]) => {
            observedSignal = resolverArgs[4] as AbortSignal | undefined;
            expect(snapshotCancellableWorkingCopyDependents(logicalPath)).toHaveLength(1);
            expect(
                cancelMainOperationsForClosingWorkingCopy(logicalPath, 'working copy closed', {isRegistrationCurrent: () => true}),
            ).toHaveLength(1);
            observedSignal?.throwIfAborted();
            return {pages: []};
        });

        await expect(getHandler(channel)({sender: createMockSender(41)}, logicalPath, 'ocr-revision', ...args)).rejects.toThrow(
            'working copy closed',
        );
        expect(observedSignal?.aborted).toBe(true);
        expect(snapshotMainOperations()).toEqual([]);
    });
});

const boundary = vi.hoisted(() => ({
    workers: [] as FakeLane[],
    // Hold a pass's reply, or a worker's exit after terminate, until resolved.
    replyGate: undefined as Promise<void> | undefined,
    terminateGate: undefined as Promise<void> | undefined,
    constructorError: undefined as (() => Error | undefined) | undefined,
    wasmMemoryBytes: undefined as (() => number | undefined) | undefined,
}));

/** An engine lane as the pool sees it, answering every page with no passes. */
class FakeLane extends EventEmitter {
    dead = false;
    terminatedAfterDeath = false;
    /** The initKey of each pass this lane was sent, in order. */
    readonly initKeys: string[] = [];
    constructor() {
        super();
        boundary.workers.push(this);
    }
    postMessage({id, request}: {id: number; request?: {passes?: Array<{initKey: string}>}}) {
        // As in Node, a message to an exited worker is dropped without an error.
        if (this.dead) {
            return;
        }
        this.initKeys.push(...(request?.passes ?? []).map((pass) => pass.initKey));
        const wasmMemoryBytes = boundary.wasmMemoryBytes?.();
        void Promise.resolve(boundary.replyGate).then(() =>
            this.emit('message', {
                id,
                ok: true,
                result: {passes: []},
                ...(wasmMemoryBytes === undefined ? {} : {wasmMemoryBytes}),
            }),
        );
    }
    async terminate() {
        await boundary.terminateGate;
        if (this.dead) {
            this.terminatedAfterDeath = true;
        }
        this.dead = true;
        this.emit('exit', 0);
        return 0;
    }
}

function startFakeLane() {
    const error = boundary.constructorError?.();
    if (error) {
        throw error;
    }
    return new FakeLane();
}

const MIB = 1024 ** 2;
const POOL_CAPACITY = {
    cpuTokens: 4,
    estimatedResidentBytes: 1024 * MIB,
    nativeProcesses: 4,
    ioWeight: 4,
};
// A one-byte page without a PNM header counts as one pixel.
const PAGE_HEAP_BYTES = 192 * MIB + 12;
/** One page's pass in these languages, as the shared page job plans it. */
function enginePasses(...languages: string[]) {
    return [createTesseractPassPlan({outputBase: '/work/out', languages, dpi: 300})];
}

describe('OCR engine pool idle shutdown', () => {
    afterEach(() => {
        vi.clearAllTimers();
        vi.useRealTimers();
        boundary.workers.length = 0;
        boundary.replyGate = undefined;
        boundary.terminateGate = undefined;
        boundary.constructorError = undefined;
        boundary.wasmMemoryBytes = undefined;
    });

    it.each(['terminate', 'worker exit'] as const)('releases the idle timer after %s', async (end) => {
        vi.useFakeTimers();
        const pool = createOcrEnginePool({
            size: () => 1,
            tessdataDir: '/unused/models',
            startLane: startFakeLane,
            broker: new JobBroker(POOL_CAPACITY),
        });
        await expect(
            pool.run(
                {
                    image: new Uint8Array([0]),
                    passes: enginePasses('eng'),
                },
                new AbortController().signal,
            ),
        ).resolves.toEqual({passes: []});
        expect(vi.getTimerCount()).toBe(1);
        const worker = boundary.workers[0]!;
        if (end === 'terminate') {
            pool.terminate();
        } else {
            worker.dead = true;
            worker.emit('exit', 0);
        }
        try {
            // A timer holding a dead worker must be released immediately.
            expect.soft(vi.getTimerCount()).toBe(0);
            await vi.advanceTimersByTimeAsync(60_000);
            expect(worker.terminatedAfterDeath).toBe(false);
        } finally {
            pool.terminate();
        }
    });

    async function createTessdata(modelBytes: number, otherModels: Record<string, number> = {}) {
        const dir = await mkdtemp(join(tmpdir(), 'ocr-pool-models-'));
        onTestFinished(() =>
            rm(dir, {
                recursive: true,
                force: true,
            }),
        );
        for (const [code, bytes] of Object.entries({
            eng: modelBytes,
            ...otherModels,
        })) {
            const model = join(dir, `${code}.traineddata`);
            await writeFile(model, '');
            await truncate(model, bytes);
        }
        return dir;
    }

    it('charges a warm worker its largest pass, a core only while it runs, until it has exited', async () => {
        const broker = new JobBroker(POOL_CAPACITY);
        const pool = createOcrEnginePool({
            size: () => 1,
            tessdataDir: await createTessdata(40 * MIB),
            startLane: startFakeLane,
            broker,
        });
        const largest = 2.5 * 40 * MIB + PAGE_HEAP_BYTES;

        await pool.run({image: new Uint8Array([0]), passes: enginePasses('eng')}, new AbortController().signal);
        // Idle and warm: its memory stays charged, its core does not.
        expect(broker.getSnapshot()).toMatchObject({
            active: 1,
            used: {cpuTokens: 0, estimatedResidentBytes: largest},
        });

        // A pass loading fewer models still runs in the memory the worker holds.
        const reply = Promise.withResolvers<void>();
        boundary.replyGate = reply.promise;
        const smaller = pool.run({image: new Uint8Array([0]), passes: enginePasses('fra')}, new AbortController().signal);
        await vi.waitFor(() =>
            expect(broker.getSnapshot().used).toMatchObject({
                cpuTokens: 1,
                estimatedResidentBytes: largest,
            }),
        );
        reply.resolve();
        await smaller;
        expect(broker.getSnapshot().used).toMatchObject({cpuTokens: 0, estimatedResidentBytes: largest});

        const exited = Promise.withResolvers<void>();
        boundary.terminateGate = exited.promise;
        pool.terminate();
        await new Promise((resolve) => setImmediate(resolve));
        // Asked to stop but not gone yet: the memory is still in use.
        expect(broker.getSnapshot().used.estimatedResidentBytes).toBe(largest);
        exited.resolve();
        await vi.waitFor(() =>
            expect(broker.getSnapshot()).toMatchObject({
                active: 0,
                used: {cpuTokens: 0, estimatedResidentBytes: 0},
            }),
        );
    });

    it('charges a worker that changes languages for every model its engine keeps', async () => {
        const broker = new JobBroker(POOL_CAPACITY);
        const pool = createOcrEnginePool({
            size: () => 1,
            tessdataDir: await createTessdata(40 * MIB, {fra: 30 * MIB}),
            startLane: startFakeLane,
            broker,
        });
        try {
            await pool.run({image: new Uint8Array([0]), passes: enginePasses('eng')}, new AbortController().signal);
            await pool.run({image: new Uint8Array([0]), passes: enginePasses('fra')}, new AbortController().signal);

            // French in use, and the English model's bytes the engine still keeps.
            expect(broker.getSnapshot().used.estimatedResidentBytes).toBe(2.5 * 30 * MIB + PAGE_HEAP_BYTES + 40 * MIB);
        } finally {
            pool.terminate();
        }
    });

    it('does not deadlock two warm workers that each wait for memory the other holds', async () => {
        const broker = new JobBroker({
            ...POOL_CAPACITY,
            estimatedResidentBytes: 512 * MIB,
        });
        const pool = createOcrEnginePool({
            size: () => 2,
            tessdataDir: await createTessdata(60 * MIB),
            startLane: startFakeLane,
            broker,
        });
        try {
            // Two warm workers, each holding a page's heap.
            const reply = Promise.withResolvers<void>();
            boundary.replyGate = reply.promise;
            const warmUps = [
                pool.run({image: new Uint8Array([0]), passes: enginePasses('fra')}, new AbortController().signal),
                pool.run({image: new Uint8Array([0]), passes: enginePasses('fra')}, new AbortController().signal),
            ];
            await vi.waitFor(() => expect(boundary.workers).toHaveLength(2));
            reply.resolve();
            await Promise.all(warmUps);
            boundary.replyGate = undefined;
            expect(broker.getSnapshot().used.estimatedResidentBytes).toBe(2 * PAGE_HEAP_BYTES);

            // Each now needs 150 MiB more; together they do not fit.
            await expect(
                Promise.all([
                    pool.run({image: new Uint8Array([0]), passes: enginePasses('eng')}, new AbortController().signal),
                    pool.run({image: new Uint8Array([0]), passes: enginePasses('eng')}, new AbortController().signal),
                ]),
            ).resolves.toHaveLength(2);
            expect(broker.getSnapshot().queued).toBe(0);
        } finally {
            pool.terminate();
        }
    });

    it('does not end a warm worker whose pass the broker granted in the same turn as memory-short work', async () => {
        const broker = new JobBroker({
            ...POOL_CAPACITY,
            cpuTokens: 1,
            estimatedResidentBytes: 512 * MIB,
        });
        const pool = createOcrEnginePool({
            size: () => 1,
            tessdataDir: await createTessdata(60 * MIB),
            startLane: startFakeLane,
            broker,
        });
        try {
            await pool.run({image: new Uint8Array([0]), passes: enginePasses('fra')}, new AbortController().signal);
            const cpuBlocker = await broker.acquire({
                ownerId: 'cpu-blocker',
                kind: 'render',
                priority: 'user',
                resources: {
                    cpuTokens: 1,
                    estimatedResidentBytes: 0,
                    nativeProcesses: 0,
                    ioWeight: 0,
                },
            });
            const reply = Promise.withResolvers<void>();
            boundary.replyGate = reply.promise;
            const pass = pool.run({image: new Uint8Array([0]), passes: enginePasses('eng')}, new AbortController().signal);
            await vi.waitFor(() => expect(broker.getSnapshot().queued).toBe(1));

            // Sol's probe: the release grants the pass, and work short of
            // memory arrives before the pass's code resumes.
            cpuBlocker.release();
            const waiting = broker.acquire({
                ownerId: 'scan-cleanup',
                kind: 'page',
                priority: 'user',
                resources: {
                    cpuTokens: 0,
                    estimatedResidentBytes: 300 * MIB,
                    nativeProcesses: 1,
                    ioWeight: 1,
                },
            });

            await new Promise((resolve) => setImmediate(resolve));
            // The granted worker runs its pass; it is not ended under it.
            expect(boundary.workers).toHaveLength(1);
            expect(boundary.workers[0]!.dead).toBe(false);

            reply.resolve();
            await expect(pass).resolves.toEqual({passes: []});
            (await waiting).release();
        } finally {
            pool.terminate();
        }
    });

    it.each([
        ['while its pass waits for a core', false],
        ['in the turn the broker grants its pass', true],
    ] as const)('runs a pass on a fresh worker when the warm one exits %s', async (_when, exitAfterGrant) => {
        const broker = new JobBroker({
            ...POOL_CAPACITY,
            cpuTokens: 1,
        });
        const pool = createOcrEnginePool({
            size: () => 1,
            tessdataDir: await createTessdata(40 * MIB),
            startLane: startFakeLane,
            broker,
        });
        try {
            await pool.run({image: new Uint8Array([0]), passes: enginePasses('eng')}, new AbortController().signal);
            const cpuBlocker = await broker.acquire({
                ownerId: 'cpu-blocker',
                kind: 'render',
                priority: 'user',
                resources: {
                    cpuTokens: 1,
                    estimatedResidentBytes: 0,
                    nativeProcesses: 0,
                    ioWeight: 0,
                },
            });
            const pass = pool.run({image: new Uint8Array([0]), passes: enginePasses('eng')}, new AbortController().signal);
            await vi.waitFor(() => expect(broker.getSnapshot().queued).toBe(1));

            // Sol's probe: the warm worker dies while its pass waits for a core.
            const warm = boundary.workers[0]!;
            const die = () => {
                warm.dead = true;
                warm.emit('exit', 1);
            };
            if (exitAfterGrant) {
                cpuBlocker.release();
                die();
            } else {
                die();
                // The pass leaves the dead worker at once and waits in the broker
                // before constructing a fresh worker thread.
                await vi.waitFor(() => expect(broker.getSnapshot().queued).toBe(1));
                expect(boundary.workers).toHaveLength(1);
                cpuBlocker.release();
            }

            await expect(pass).resolves.toEqual({passes: []});
            expect(boundary.workers).toHaveLength(2);
            expect(boundary.workers[1]!.dead).toBe(false);
            expect(broker.getSnapshot().used.cpuTokens).toBe(0);
        } finally {
            pool.terminate();
        }
    });

    it('starts no worker for a waiting pass once the pool is shut down', async () => {
        const pool = createOcrEnginePool({
            size: () => 1,
            tessdataDir: await createTessdata(40 * MIB),
            startLane: startFakeLane,
            broker: new JobBroker(POOL_CAPACITY),
        });
        const reply = Promise.withResolvers<void>();
        boundary.replyGate = reply.promise;
        const running = pool.run({image: new Uint8Array([0]), passes: enginePasses('eng')}, new AbortController().signal);
        void running.catch(() => undefined);
        await vi.waitFor(() => expect(boundary.workers).toHaveLength(1));
        const waiting = pool.run({image: new Uint8Array([0]), passes: enginePasses('eng')}, new AbortController().signal);

        pool.terminate();

        await expect(waiting).rejects.toThrow(/shut down/u);
        await expect(running).rejects.toThrow(/exited/u);
        expect(boundary.workers).toHaveLength(1);
        reply.resolve();
    });

    it("takes a queued pass out of the broker at shutdown while its worker's memory stays charged until exit", async () => {
        const broker = new JobBroker({
            ...POOL_CAPACITY,
            cpuTokens: 1,
        });
        const pool = createOcrEnginePool({
            size: () => 1,
            tessdataDir: await createTessdata(40 * MIB),
            startLane: startFakeLane,
            broker,
        });
        const largest = 2.5 * 40 * MIB + PAGE_HEAP_BYTES;
        await pool.run({image: new Uint8Array([0]), passes: enginePasses('eng')}, new AbortController().signal);
        const cpuBlocker = await broker.acquire({
            ownerId: 'cpu-blocker',
            kind: 'render',
            priority: 'user',
            resources: {
                cpuTokens: 1,
                estimatedResidentBytes: 0,
                nativeProcesses: 0,
                ioWeight: 0,
            },
        });
        const pass = pool.run({image: new Uint8Array([0]), passes: enginePasses('eng')}, new AbortController().signal);
        await vi.waitFor(() => expect(broker.getSnapshot().queued).toBe(1));

        // Sol's probe: the warm worker's thread does not stop yet.
        const exited = Promise.withResolvers<void>();
        boundary.terminateGate = exited.promise;
        pool.terminate();

        await expect(pass).rejects.toThrow(/shut down/u);
        expect(broker.getSnapshot()).toMatchObject({
            queued: 0,
            used: {estimatedResidentBytes: largest},
        });
        exited.resolve();
        await vi.waitFor(() => expect(broker.getSnapshot().used.estimatedResidentBytes).toBe(0));
        cpuBlocker.release();
    });

    it('ends a warm worker whose queued pass was canceled while other work waits for its memory', async () => {
        const broker = new JobBroker({
            ...POOL_CAPACITY,
            cpuTokens: 1,
            estimatedResidentBytes: 512 * MIB,
        });
        const pool = createOcrEnginePool({
            size: () => 1,
            tessdataDir: await createTessdata(60 * MIB),
            startLane: startFakeLane,
            broker,
        });
        try {
            await pool.run({image: new Uint8Array([0]), passes: enginePasses('fra')}, new AbortController().signal);
            const cpuBlocker = await broker.acquire({
                ownerId: 'cpu-blocker',
                kind: 'render',
                priority: 'user',
                resources: {
                    cpuTokens: 1,
                    estimatedResidentBytes: 0,
                    nativeProcesses: 0,
                    ioWeight: 0,
                },
            });
            const passAbort = new AbortController();
            const pass = pool.run({image: new Uint8Array([0]), passes: enginePasses('eng')}, passAbort.signal);
            void pass.catch(() => undefined);
            await vi.waitFor(() => expect(broker.getSnapshot().queued).toBe(1));

            // Sol's probe, in one turn: the pass is canceled, the core frees,
            // and work arrives that needs the memory the warm worker holds.
            passAbort.abort();
            cpuBlocker.release();
            const started = performance.now();
            const waiting = broker.acquire({
                ownerId: 'scan-cleanup',
                kind: 'page',
                priority: 'user',
                resources: {
                    cpuTokens: 1,
                    estimatedResidentBytes: 400 * MIB,
                    nativeProcesses: 1,
                    ioWeight: 1,
                },
            });

            await expect(pass).rejects.toMatchObject({name: 'AbortError'});
            // Granted once the parked worker exits, not after its 60 s idle time.
            const lease = await waiting;
            expect(performance.now() - started).toBeLessThan(5_000);
            expect(boundary.workers[0]!.dead).toBe(true);
            lease.release();
        } finally {
            pool.terminate();
        }
    });

    it('ends a worker whose pass finishes while other work waits for its memory', async () => {
        const broker = new JobBroker({
            ...POOL_CAPACITY,
            estimatedResidentBytes: 512 * MIB,
        });
        const pool = createOcrEnginePool({
            size: () => 1,
            tessdataDir: await createTessdata(40 * MIB),
            startLane: startFakeLane,
            broker,
        });
        try {
            const reply = Promise.withResolvers<void>();
            boundary.replyGate = reply.promise;
            const pass = pool.run({image: new Uint8Array([0]), passes: enginePasses('eng')}, new AbortController().signal);
            await vi.waitFor(() => expect(broker.getSnapshot().used.cpuTokens).toBe(1));
            let granted = false;
            const waiting = broker
                .acquire({
                    ownerId: 'scan-cleanup',
                    kind: 'page',
                    priority: 'user',
                    resources: {
                        cpuTokens: 1,
                        estimatedResidentBytes: 300 * MIB,
                        nativeProcesses: 1,
                        ioWeight: 1,
                    },
                })
                .then((lease) => {
                    granted = true;
                    return lease;
                });
            await new Promise((resolve) => setImmediate(resolve));
            expect(granted).toBe(false);

            reply.resolve();
            await pass;
            // The worker went idle while that work waited; it ends instead of
            // keeping its memory for its 60 s idle time.
            const lease = await waiting;
            expect(boundary.workers[0]?.dead).toBe(true);
            lease.release();
        } finally {
            pool.terminate();
        }
    });

    it('ends an idle worker when other work is short of the memory it holds', async () => {
        const broker = new JobBroker({
            ...POOL_CAPACITY,
            estimatedResidentBytes: 400 * MIB,
        });
        const pool = createOcrEnginePool({
            size: () => 1,
            tessdataDir: await createTessdata(40 * MIB),
            startLane: startFakeLane,
            broker,
        });
        try {
            await pool.run({image: new Uint8Array([0]), passes: enginePasses('eng')}, new AbortController().signal);
            expect(broker.getSnapshot().used.estimatedResidentBytes).toBe(2.5 * 40 * MIB + PAGE_HEAP_BYTES);

            const started = performance.now();
            const lease = await broker.acquire({
                ownerId: 'scan-cleanup',
                kind: 'page',
                priority: 'user',
                resources: {
                    cpuTokens: 1,
                    estimatedResidentBytes: 200 * MIB,
                    nativeProcesses: 1,
                    ioWeight: 1,
                },
            });

            // Granted once the idle worker exited, not after its 60 s idle time.
            expect(performance.now() - started).toBeLessThan(5_000);
            expect(boundary.workers[0]?.dead).toBe(true);
            expect(broker.getSnapshot().used.estimatedResidentBytes).toBe(200 * MIB);
            lease.release();
        } finally {
            pool.terminate();
        }
    });

    it('waits for the first broker lease before constructing a fresh worker thread', async () => {
        const broker = new JobBroker({
            ...POOL_CAPACITY,
            cpuTokens: 1,
        });
        const cpuBlocker = await broker.acquire({
            ownerId: 'cpu-blocker',
            kind: 'render',
            priority: 'user',
            resources: {
                cpuTokens: 1,
                estimatedResidentBytes: 0,
                nativeProcesses: 0,
                ioWeight: 0,
            },
        });
        const pool = createOcrEnginePool({
            size: () => 1,
            tessdataDir: await createTessdata(40 * MIB),
            startLane: startFakeLane,
            broker,
        });
        try {
            const pass = pool.run({image: new Uint8Array([0]), passes: enginePasses('eng')}, new AbortController().signal);
            await vi.waitFor(() => expect(broker.getSnapshot().queued).toBe(1));
            expect(boundary.workers).toHaveLength(0);

            cpuBlocker.release();
            await pass;
            expect(boundary.workers).toHaveLength(1);
        } finally {
            pool.terminate();
        }
    });

    it('propagates a synchronous lane start error without retrying', async () => {
        const broker = new JobBroker(POOL_CAPACITY);
        let attempts = 0;
        boundary.constructorError = () => {
            attempts += 1;
            return attempts === 1 ? new Error('worker spawn boom 1') : undefined;
        };
        const pool = createOcrEnginePool({
            size: () => 1,
            tessdataDir: await createTessdata(40 * MIB),
            startLane: startFakeLane,
            broker,
        });
        try {
            await expect(
                pool.run(
                    {
                        image: new Uint8Array([0]),
                        passes: enginePasses('eng'),
                    },
                    new AbortController().signal,
                ),
            ).rejects.toThrow('worker spawn boom 1');
            expect(attempts).toBe(1);
            expect(boundary.workers).toHaveLength(0);
            expect(broker.getSnapshot()).toMatchObject({
                active: 0,
                queued: 0,
                used: {
                    cpuTokens: 0,
                    estimatedResidentBytes: 0,
                },
            });
        } finally {
            pool.terminate();
        }
    });

    it('does not construct a fresh worker when canceled in the same turn a queued lease is granted', async () => {
        const broker = new JobBroker({
            ...POOL_CAPACITY,
            cpuTokens: 1,
        });
        const cpuBlocker = await broker.acquire({
            ownerId: 'cpu-blocker',
            kind: 'render',
            priority: 'user',
            resources: {
                cpuTokens: 1,
                estimatedResidentBytes: 0,
                nativeProcesses: 0,
                ioWeight: 0,
            },
        });
        const pool = createOcrEnginePool({
            size: () => 1,
            tessdataDir: await createTessdata(40 * MIB),
            startLane: startFakeLane,
            broker,
        });
        try {
            const controller = new AbortController();
            const pass = pool.run(
                {
                    image: new Uint8Array([0]),
                    passes: enginePasses('eng'),
                },
                controller.signal,
            );
            await vi.waitFor(() => expect(broker.getSnapshot().queued).toBe(1));

            cpuBlocker.release();
            controller.abort(new Error('pass canceled'));
            await expect(pass).rejects.toThrow('pass canceled');
            expect(boundary.workers).toHaveLength(0);
            expect(broker.getSnapshot()).toMatchObject({
                active: 0,
                queued: 0,
                used: {
                    cpuTokens: 0,
                    estimatedResidentBytes: 0,
                },
            });
        } finally {
            pool.terminate();
        }
    });

    it('charges actual retained WASM heap above pre-pass estimate and keeps that charge across subsequent small pages', async () => {
        const broker = new JobBroker(POOL_CAPACITY);
        const pool = createOcrEnginePool({
            size: () => 1,
            tessdataDir: await createTessdata(40 * MIB),
            startLane: startFakeLane,
            broker,
            maxRetainedWasmBytes: 512 * MIB,
        });
        try {
            const reportedHeap = 360 * MIB;
            boundary.wasmMemoryBytes = () => reportedHeap;

            await pool.run({image: new Uint8Array([0]), passes: enginePasses('eng')}, new AbortController().signal);

            // Actual retained bytes = 360 MiB WASM heap + 40 MiB cached model > 292 MiB estimate.
            expect(boundary.workers).toHaveLength(1);
            expect(boundary.workers[0]!.dead).toBe(false);
            expect(broker.getSnapshot().used).toMatchObject({
                cpuTokens: 0,
                estimatedResidentBytes: reportedHeap + 40 * MIB,
            });

            // Subsequent small page reuses the warm worker and keeps the high-water broker charge.
            boundary.wasmMemoryBytes = () => 360 * MIB;
            await pool.run({image: new Uint8Array([0]), passes: enginePasses('eng')}, new AbortController().signal);
            expect(boundary.workers).toHaveLength(1);
            expect(broker.getSnapshot().used).toMatchObject({
                cpuTokens: 0,
                estimatedResidentBytes: reportedHeap + 40 * MIB,
            });

            pool.terminate();
            await vi.waitFor(() =>
                expect(broker.getSnapshot()).toMatchObject({
                    active: 0,
                    used: {cpuTokens: 0, estimatedResidentBytes: 0},
                }),
            );
        } finally {
            pool.terminate();
        }
    });

    it('recycles a worker cleanly between pages once retained WASM heap exceeds the high-water cap', async () => {
        const broker = new JobBroker({
            ...POOL_CAPACITY,
            estimatedResidentBytes: 2048 * MIB,
        });
        const pool = createOcrEnginePool({
            size: () => 1,
            tessdataDir: await createTessdata(40 * MIB),
            startLane: startFakeLane,
            broker,
            maxRetainedWasmBytes: 512 * MIB,
        });
        const exitGate = Promise.withResolvers<void>();
        try {
            const foldoutHeap = 768 * MIB;
            boundary.terminateGate = exitGate.promise;
            boundary.wasmMemoryBytes = () => foldoutHeap;

            // Active foldout page resolves cleanly without interruption.
            await expect(
                pool.run({image: new Uint8Array([0]), passes: enginePasses('eng')}, new AbortController().signal),
            ).resolves.toEqual({passes: []});

            // CPU is released immediately; memory stays charged until the bloated worker finishes exiting.
            expect(broker.getSnapshot().used).toMatchObject({
                cpuTokens: 0,
                estimatedResidentBytes: foldoutHeap + 40 * MIB,
            });

            // Next normal page submitted while the foldout worker is retiring starts on a fresh worker, never the retiring one.
            boundary.wasmMemoryBytes = () => 200 * MIB;
            const nextPage = pool.run({image: new Uint8Array([0]), passes: enginePasses('eng')}, new AbortController().signal);
            exitGate.resolve();
            boundary.terminateGate = undefined;
            await expect(nextPage).resolves.toEqual({passes: []});
            await vi.waitFor(() => expect(boundary.workers[0]!.dead).toBe(true));
            expect(boundary.workers).toHaveLength(2);
            expect(boundary.workers[1]!.dead).toBe(false);
            expect(broker.getSnapshot().used).toMatchObject({
                cpuTokens: 0,
                estimatedResidentBytes: 2.5 * 40 * MIB + PAGE_HEAP_BYTES,
            });
        } finally {
            exitGate.resolve();
            pool.terminate();
        }
    });

    it('recycles between pages when retained WASM heap growth exceeds remaining broker headroom', async () => {
        const broker = new JobBroker({
            ...POOL_CAPACITY,
            cpuTokens: 1,
            estimatedResidentBytes: 512 * MIB,
        });
        const pool = createOcrEnginePool({
            size: () => 1,
            tessdataDir: await createTessdata(40 * MIB),
            startLane: startFakeLane,
            broker,
            maxRetainedWasmBytes: 600 * MIB,
        });
        try {
            // Another job occupies 200 MiB, leaving only 312 MiB of broker memory.
            const other = await broker.acquire({
                ownerId: 'other-job',
                kind: 'render',
                priority: 'user',
                resources: {
                    cpuTokens: 0,
                    estimatedResidentBytes: 200 * MIB,
                    nativeProcesses: 0,
                    ioWeight: 0,
                },
            });
            const exitGate = Promise.withResolvers<void>();
            const waitingAbort = new AbortController();
            try {
                // Pre-pass estimate is 292 MiB (fits in 312 MiB), but actual WASM heap grew to 420 MiB
                // (+40 MiB model = 460 MiB > 312 MiB available). Hold exit to verify the full pass lease
                // (including CPU) stays held until exit so no replacement work is admitted prematurely.
                boundary.terminateGate = exitGate.promise;
                boundary.wasmMemoryBytes = () => 420 * MIB;
                await expect(
                    pool.run({image: new Uint8Array([0]), passes: enginePasses('eng')}, new AbortController().signal),
                ).resolves.toEqual({passes: []});

                let admittedBeforeExit = false;
                const waitingJob = broker
                    .acquire({
                        ownerId: 'next-job',
                        kind: 'render',
                        priority: 'user',
                        resources: {
                            cpuTokens: 1,
                            estimatedResidentBytes: 16 * MIB,
                            nativeProcesses: 0,
                            ioWeight: 0,
                        },
                        signal: waitingAbort.signal,
                    })
                    .then((lease) => {
                        admittedBeforeExit = true;
                        return lease;
                    });
                await new Promise((resolve) => setImmediate(resolve));
                expect(admittedBeforeExit).toBe(false);
                expect(broker.getSnapshot().used.cpuTokens).toBe(1);

                exitGate.resolve();
                boundary.terminateGate = undefined;
                const nextLease = await waitingJob;
                expect(boundary.workers[0]!.dead).toBe(true);
                nextLease.release();
                expect(broker.getSnapshot().used.estimatedResidentBytes).toBe(200 * MIB);

                // Even with spare broker CPU capacity and multiple pool slots, no replacement
                // OCR pass may start until an undercharged lane exits and frees its heap.
                const spareBroker = new JobBroker({
                    ...POOL_CAPACITY,
                    cpuTokens: 4,
                    estimatedResidentBytes: 1024 * MIB,
                });
                const sparePool = createOcrEnginePool({
                    size: () => 2,
                    tessdataDir: await createTessdata(200 * MIB),
                    startLane: startFakeLane,
                    broker: spareBroker,
                    maxRetainedWasmBytes: 1200 * MIB,
                });
                const exitGate2 = Promise.withResolvers<void>();
                try {
                    boundary.terminateGate = exitGate2.promise;
                    boundary.wasmMemoryBytes = () => 1100 * MIB;
                    const workersBefore = boundary.workers.length;
                    await expect(
                        sparePool.run({image: new Uint8Array([0]), passes: enginePasses('eng')}, new AbortController().signal),
                    ).resolves.toEqual({passes: []});

                    boundary.wasmMemoryBytes = () => 200 * MIB;
                    const replacement = sparePool.run(
                        {image: new Uint8Array([0]), passes: enginePasses('eng')},
                        new AbortController().signal,
                    );
                    await new Promise((resolve) => setImmediate(resolve));
                    // Only the retiring undercharged worker exists; replacement has NOT started yet.
                    expect(boundary.workers).toHaveLength(workersBefore + 1);

                    exitGate2.resolve();
                    boundary.terminateGate = undefined;
                    await expect(replacement).resolves.toEqual({passes: []});
                    expect(boundary.workers).toHaveLength(workersBefore + 2);
                } finally {
                    exitGate2.resolve();
                    sparePool.terminate();
                }
            } finally {
                waitingAbort.abort();
                exitGate.resolve();
                other.release();
            }
        } finally {
            pool.terminate();
        }
    });

    it('recycles a worker whose unclamped WASM heap plus cached models exceed broker capacity', async () => {
        const broker = new JobBroker({
            ...POOL_CAPACITY,
            estimatedResidentBytes: 512 * MIB,
        });
        const pool = createOcrEnginePool({
            size: () => 1,
            tessdataDir: await createTessdata(200 * MIB),
            startLane: startFakeLane,
            broker,
            maxRetainedWasmBytes: 600 * MIB,
        });
        try {
            // Pre-pass estimate clamps to 512 MiB, while actual retained total is 500 MiB + 200 MiB = 700 MiB > 512 MiB.
            boundary.wasmMemoryBytes = () => 500 * MIB;
            await expect(
                pool.run({image: new Uint8Array([0]), passes: enginePasses('eng')}, new AbortController().signal),
            ).resolves.toEqual({passes: []});

            await vi.waitFor(() => {
                expect(boundary.workers[0]!.dead).toBe(true);
                expect(broker.getSnapshot()).toMatchObject({
                    active: 0,
                    used: {cpuTokens: 0, estimatedResidentBytes: 0},
                });
            });
        } finally {
            pool.terminate();
        }
    });

    it('retains and releases the retained-heap top-up lease when another job is granted during the same dispatch, and recycles undercharged on queue-full rejection', async () => {
        // Part 1: Synchronous memory reclaim inside broker.acquire(top-up) grants both
        // a queued job and the top-up lease in one dispatch() without leaking either lease.
        const broker = new JobBroker({
            ...POOL_CAPACITY,
            cpuTokens: 2,
            estimatedResidentBytes: 640 * MIB,
        });
        let reclaimableReleased = false;
        const syncReclaimable = await broker.acquire({
            ownerId: 'idle-cache',
            kind: 'cache',
            priority: 'background',
            resources: {
                cpuTokens: 0,
                estimatedResidentBytes: 240 * MIB,
                nativeProcesses: 0,
                ioWeight: 0,
            },
        });
        const unregisterReclaimer = broker.registerMemoryReclaimer(() => {
            if (!reclaimableReleased) {
                reclaimableReleased = true;
                syncReclaimable.release();
            }
        });
        const pool = createOcrEnginePool({
            size: () => 1,
            tessdataDir: await createTessdata(40 * MIB),
            startLane: startFakeLane,
            broker,
            maxRetainedWasmBytes: 512 * MIB,
        });
        const reply = Promise.withResolvers<void>();
        const waiterAbort = new AbortController();
        try {
            boundary.replyGate = reply.promise;
            boundary.wasmMemoryBytes = () => 360 * MIB;
            const pass = pool.run({image: new Uint8Array([0]), passes: enginePasses('eng')}, new AbortController().signal);
            await vi.waitFor(() => expect(broker.getSnapshot().used.cpuTokens).toBe(1));

            // Queue a 120 MiB waiter that does not fit yet (240 + 292 + 120 = 652 > 640)
            // while holding back reclaimableReleased until the top-up triggers dispatch.
            reclaimableReleased = true;
            const extraWaiter = broker.acquire({
                ownerId: 'queued-owner',
                kind: 'other',
                priority: 'foreground',
                resources: {
                    cpuTokens: 0,
                    estimatedResidentBytes: 120 * MIB,
                    nativeProcesses: 0,
                    ioWeight: 0,
                },
                signal: waiterAbort.signal,
            });
            expect(broker.getSnapshot().queued).toBe(1);
            // Re-arm reclaimer so top-up's broker.acquire triggers reclaim + grants BOTH in one dispatch.
            reclaimableReleased = false;
            // Free 240 MiB inside the reclaimer when top-up arrives (top-up needs 108 MiB, waiter needs 120 MiB;
            // 292 + 120 + 108 = 520 <= 640 so both grant together).
            reply.resolve();
            await pass;
            const grantedExtraLease = await extraWaiter;
            expect(reclaimableReleased).toBe(true);
            expect(broker.getSnapshot().used.estimatedResidentBytes).toBe(360 * MIB + 40 * MIB + 120 * MIB);

            grantedExtraLease.release();
            pool.terminate();
            await vi.waitFor(() =>
                expect(broker.getSnapshot()).toMatchObject({
                    active: 0,
                    queued: 0,
                    used: {cpuTokens: 0, estimatedResidentBytes: 0},
                }),
            );
        } finally {
            waiterAbort.abort();
            reply.resolve();
            unregisterReclaimer();
            syncReclaimable.release();
            pool.terminate();
        }

        // Part 2: When broker.acquire rejects synchronously (full queue) on top-up,
        // keepWorker must NOT release CPU; it must retain the full pass lease and
        // retire the lane via underchargedExiting, reopening admission after the
        // bounded exit wait while the lease stays charged until the lane exits.
        // The broker has a spare core, so only the pool gate holds a next pass.
        vi.useFakeTimers();
        const fullQueueBroker = new JobBroker(
            {
                ...POOL_CAPACITY,
                cpuTokens: 2,
                estimatedResidentBytes: 1024 * MIB,
            },
            {maxQueuedJobs: 1},
        );
        const fullQueuePool = createOcrEnginePool({
            size: () => 1,
            tessdataDir: await createTessdata(40 * MIB),
            startLane: startFakeLane,
            broker: fullQueueBroker,
            maxRetainedWasmBytes: 512 * MIB,
            exitProofTimeoutMs: 500,
        });
        const reply2 = Promise.withResolvers<void>();
        const reply3 = Promise.withResolvers<void>();
        const exit2 = Promise.withResolvers<void>();
        const queueFillerAbort = new AbortController();
        try {
            boundary.replyGate = reply2.promise;
            boundary.terminateGate = exit2.promise;
            boundary.wasmMemoryBytes = () => 360 * MIB;
            const pass2 = fullQueuePool.run({image: new Uint8Array([0]), passes: enginePasses('eng')}, new AbortController().signal);
            await vi.waitFor(() => expect(fullQueueBroker.getSnapshot().used.cpuTokens).toBe(1));

            // Fill the 1-slot broker queue so top-up acquire rejects with "queue is full".
            const queueFiller = fullQueueBroker.acquire({
                ownerId: 'queue-filler',
                kind: 'other',
                priority: 'user',
                resources: {cpuTokens: 2, estimatedResidentBytes: 0, nativeProcesses: 0, ioWeight: 0},
                signal: queueFillerAbort.signal,
            });
            void queueFiller.catch(() => undefined);
            expect(fullQueueBroker.getSnapshot().queued).toBe(1);

            reply2.resolve();
            await expect(pass2).resolves.toEqual({passes: []});
            // Top-up rejected -> CPU stays held (not granted to queueFiller!) while retiring.
            expect(fullQueueBroker.getSnapshot()).toMatchObject({
                queued: 1,
                used: {cpuTokens: 1},
            });

            // With the broker queue free, a next pass waits at the pool gate alone.
            queueFillerAbort.abort();
            boundary.replyGate = reply3.promise;
            const pass3 = fullQueuePool.run({image: new Uint8Array([0]), passes: enginePasses('eng')}, new AbortController().signal);
            await vi.advanceTimersByTimeAsync(400);
            expect(fullQueueBroker.getSnapshot()).toMatchObject({active: 1, used: {cpuTokens: 1}});

            // The undercharged lane has not exited within exitProofTimeoutMs: the
            // pool gate reopens and the next pass runs on the spare core, while
            // the stalled lane's full lease (its core included) stays held.
            await vi.advanceTimersByTimeAsync(100);
            expect(fullQueueBroker.getSnapshot()).toMatchObject({active: 2, used: {cpuTokens: 2}});
            reply3.resolve();
            await expect(pass3).resolves.toEqual({passes: []});
            expect(fullQueueBroker.getSnapshot().used.cpuTokens).toBe(1);

            exit2.resolve();
            fullQueuePool.terminate();
            await vi.waitFor(() =>
                expect(fullQueueBroker.getSnapshot()).toMatchObject({
                    active: 0,
                    queued: 0,
                    used: {cpuTokens: 0, estimatedResidentBytes: 0},
                }),
            );
        } finally {
            queueFillerAbort.abort();
            reply2.resolve();
            reply3.resolve();
            exit2.resolve();
            fullQueuePool.terminate();
            vi.useRealTimers();
        }
    });

    it('waits for lane exit acknowledgement on cancel and marks unproven termination if exit times out', async () => {
        vi.useFakeTimers();
        const broker = new JobBroker(POOL_CAPACITY);
        const pool = createOcrEnginePool({
            size: () => 1,
            tessdataDir: await createTessdata(40 * MIB),
            startLane: startFakeLane,
            broker,
            exitProofTimeoutMs: 500,
        });
        const reply1 = Promise.withResolvers<void>();
        const exit1 = Promise.withResolvers<void>();
        const exit2 = Promise.withResolvers<void>();
        try {
            // Delayed exit before timeout: run stays pending until exit is confirmed.
            boundary.replyGate = reply1.promise;
            boundary.terminateGate = exit1.promise;
            const abort1 = new AbortController();
            let settled1 = false;
            const pass1 = pool.run({image: new Uint8Array([0]), passes: enginePasses('eng')}, abort1.signal).catch((error: unknown) => {
                settled1 = true;
                return error;
            });
            await vi.waitFor(() => expect(boundary.workers).toHaveLength(1));

            abort1.abort(new Error('canceled-1'));
            await vi.advanceTimersByTimeAsync(250);
            expect(settled1).toBe(false);

            exit1.resolve();
            const error1 = await pass1;
            expect(error1).toBeInstanceOf(Error);
            expect((error1 as Error).message).toBe('canceled-1');
            expect(getUnprovenNativeTerminationDetail(error1)).toBeUndefined();
            expect(boundary.workers[0]!.dead).toBe(true);
            expect(broker.getSnapshot().used.estimatedResidentBytes).toBe(0);

            // Wedged exit past exitProofTimeoutMs: rejects with unproven termination and keeps memory charged until exit.
            boundary.terminateGate = exit2.promise;
            const abort2 = new AbortController();
            const pass2Error = pool.run({image: new Uint8Array([0]), passes: enginePasses('eng')}, abort2.signal).then(
                () => null,
                (caught: unknown) => caught,
            );
            await vi.waitFor(() => expect(boundary.workers).toHaveLength(2));

            abort2.abort(new Error('canceled-2'));
            await vi.advanceTimersByTimeAsync(500);
            const error2 = await pass2Error;
            expect(error2).toBeInstanceOf(Error);
            expect(getUnprovenNativeTerminationDetail(error2)).toBeDefined();
            expect(broker.getSnapshot().used.estimatedResidentBytes).toBeGreaterThan(0);

            exit2.resolve();
            await vi.waitFor(() => expect(broker.getSnapshot().used.estimatedResidentBytes).toBe(0));
        } finally {
            reply1.resolve();
            exit1.resolve();
            exit2.resolve();
            pool.terminate();
            vi.useRealTimers();
        }
    });
});

describe('OCR engine pool initKey affinity', () => {
    afterEach(() => {
        boundary.workers.length = 0;
        boundary.replyGate = undefined;
    });

    it('gives a pass the idle worker whose warm instance has its initKey before any other idle worker', async () => {
        const pool = createOcrEnginePool({
            size: () => 2,
            tessdataDir: '/unused/models',
            startLane: startFakeLane,
            broker: new JobBroker(POOL_CAPACITY),
        });
        try {
            const [english] = enginePasses('eng');
            const [french] = enginePasses('fra');
            // Two pages at once warm two workers, one per language.
            const held = Promise.withResolvers<void>();
            boundary.replyGate = held.promise;
            const first = pool.run({image: new Uint8Array([0]), passes: [english!]}, new AbortController().signal);
            const second = pool.run({image: new Uint8Array([0]), passes: [french!]}, new AbortController().signal);
            await vi.waitFor(() => expect(boundary.workers.flatMap((worker) => worker.initKeys)).toHaveLength(2));
            held.resolve();
            await Promise.all([first, second]);
            boundary.replyGate = undefined;
            const englishWorker = boundary.workers.find((worker) => worker.initKeys[0] === english!.initKey)!;
            const frenchWorker = boundary.workers.find((worker) => worker.initKeys[0] === french!.initKey)!;
            expect(englishWorker).not.toBe(frenchWorker);

            // Both idle: each language goes back to the worker that keeps it warm, whichever idles first.
            for (const pass of [french!, english!, french!, french!, english!]) {
                await pool.run({image: new Uint8Array([0]), passes: [pass]}, new AbortController().signal);
            }
            expect(frenchWorker.initKeys).toEqual(Array.from({length: 4}, () => french!.initKey));
            expect(englishWorker.initKeys).toEqual(Array.from({length: 3}, () => english!.initKey));
            expect(boundary.workers).toHaveLength(2);
        } finally {
            pool.terminate();
        }
    });
});

describe('createTesseractEngine WASM memory introspection', () => {
    // Minimal valid WebAssembly module exporting a 1-page (64 KiB) growable linear memory named "m".
    const MINIMAL_MEMORY_WASM = new Uint8Array([
        0x00,
        0x61,
        0x73,
        0x6d, // magic
        0x01,
        0x00,
        0x00,
        0x00, // version
        0x05,
        0x03,
        0x01,
        0x00,
        0x01, // memory section: 1 memory, min=1 page
        0x07,
        0x05,
        0x01,
        0x01,
        0x6d,
        0x02,
        0x00, // export section: "m" -> memory 0
    ]);

    /** A fake engine instance on the minimal module: it writes every output its argv asks for and records its calls. */
    function createFakeEngine(options: {onCall?: (args: string[], memory: WebAssembly.Memory) => number} = {}) {
        const wasmModule = new WebAssembly.Module(MINIMAL_MEMORY_WASM);
        const instances: Array<{mounted: string[]; calls: string[][]}> = [];
        const loadedModels: string[] = [];
        const recognize = createTesseractEngine({
            loadEngine: async () => ({
                module: wasmModule,
                factory: async ({instantiateWasm}) => {
                    let created!: WebAssembly.Instance;
                    await new Promise<void>((resolve) => {
                        instantiateWasm({}, (instance) => {
                            created = instance;
                            resolve();
                        });
                    });
                    const record = {mounted: [] as string[], calls: [] as string[][]};
                    instances.push(record);
                    const files = new Map<string, Uint8Array>();
                    return {
                        stackSave: () => 0,
                        stackRestore: () => undefined,
                        callMain: (args: string[]) => {
                            record.calls.push(args);
                            const exitCode = options.onCall?.(args, created.exports.m as WebAssembly.Memory) ?? 0;
                            if (exitCode !== 0) {
                                return exitCode;
                            }
                            const outputBase = args[1]!;
                            files.set(
                                `${outputBase}.hocr`,
                                new TextEncoder().encode(
                                    '<div class="ocr_page"><span class="ocr_line" title="bbox 10 10 30 22"><span class="ocrx_word" title="bbox 10 10 30 22">word</span></span></div>',
                                ),
                            );
                            return 0;
                        },
                        FS: {
                            mkdirTree: () => undefined,
                            writeFile: (path, data) => {
                                if (path.startsWith('/tessdata/')) {
                                    record.mounted.push(path);
                                }
                                files.set(path, data);
                            },
                            readFile: (path) => {
                                const data = files.get(path);
                                if (!data) {
                                    throw new Error(`missing ${path}`);
                                }
                                return data;
                            },
                            unlink: (path) => {
                                files.delete(path);
                            },
                        },
                    };
                },
            }),
            loadModel: async (code) => {
                loadedModels.push(code);
                return new Uint8Array([1, 2, 3]);
            },
        });
        return {recognize, instances, loadedModels};
    }

    // A gray page: Tesseract binarizes it, with Sauvola when the profile asks for it.
    const GRAY_PAGE = encodePnm(2, 1, 1, new Uint8Array([0, 128]));

    it('reports live WebAssembly linear memory across growth and resets to zero after a failure', async () => {
        let nextGrowPages = 0;
        let nextExitCode = 0;
        const {recognize} = createFakeEngine({
            onCall: (_args, memory) => {
                if (nextGrowPages > 0) {
                    memory.grow(nextGrowPages);
                    nextGrowPages = 0;
                }
                return nextExitCode;
            },
        });

        expect(recognize.getWasmMemoryBytes()).toBe(0);

        await recognize({image: GRAY_PAGE, passes: enginePasses('eng')});
        expect(recognize.getWasmMemoryBytes()).toBe(64 * 1024);

        // A foldout grows WASM linear memory by 4 pages (+256 KiB) on the reused instance.
        nextGrowPages = 4;
        await recognize({image: GRAY_PAGE, passes: enginePasses('eng')});
        expect(recognize.getWasmMemoryBytes()).toBe(5 * 64 * 1024);

        // A failed pass drops the active instance: nothing is retained.
        nextExitCode = 1;
        await expect(recognize({image: GRAY_PAGE, passes: enginePasses('eng')})).rejects.toThrow(/Tesseract exited with code 1/u);
        expect(recognize.getWasmMemoryBytes()).toBe(0);
    });

    it('charges a pool worker the memory of its warm instance, not of a larger one an initKey change dropped', async () => {
        const WASM_PAGE = 64 * 1024;
        let growPages = 0;
        let largestMemoryBytes = 0;
        const {recognize, instances} = createFakeEngine({
            onCall: (_args, memory) => {
                memory.grow(growPages);
                growPages = 0;
                largestMemoryBytes = Math.max(largestMemoryBytes, memory.buffer.byteLength);
                return 0;
            },
        });
        /** A lane that replies as `ocrEngineWorker` does: the result and its engine's retained memory. */
        class EngineLane extends EventEmitter {
            postMessage({id, request}: {id: number; request: Parameters<typeof recognize>[0]}) {
                void recognize(request).then((result) =>
                    this.emit('message', {id, ok: true, result, wasmMemoryBytes: recognize.getWasmMemoryBytes()}),
                );
            }
            async terminate() {
                this.emit('exit', 0);
                return 0;
            }
        }
        const lanes: EngineLane[] = [];
        const tessdataDir = await mkdtemp(join(tmpdir(), 'ocr-pool-models-'));
        onTestFinished(() => rm(tessdataDir, {recursive: true, force: true}));
        await Promise.all(['eng', 'fra'].map((code) => writeFile(join(tessdataDir, `${code}.traineddata`), new Uint8Array(1024))));
        const pool = createOcrEnginePool({
            size: () => 1,
            tessdataDir,
            startLane: () => {
                const lane = new EngineLane();
                lanes.push(lane);
                return lane as never;
            },
            broker: new JobBroker(POOL_CAPACITY),
            maxRetainedWasmBytes: 8 * WASM_PAGE,
        });
        try {
            // The English instance grows past the cap; the French pass after it drops it for a fresh one-page instance.
            growPages = 15;
            await pool.run({image: GRAY_PAGE, passes: [...enginePasses('eng'), ...enginePasses('fra')]}, new AbortController().signal);
            expect(instances).toHaveLength(2);
            expect(largestMemoryBytes).toBe(16 * WASM_PAGE);
            expect(recognize.getWasmMemoryBytes()).toBe(WASM_PAGE);

            // The worker retains one page of memory, well under the cap, so the next page runs on it.
            await pool.run({image: GRAY_PAGE, passes: enginePasses('fra')}, new AbortController().signal);
            expect(lanes).toHaveLength(1);
        } finally {
            pool.terminate();
        }
    });

    it('keys warm instances by initKey: per-call parameters reuse one, languages and Init variables split them', () => {
        const plan = (overrides: Partial<Parameters<typeof createTesseractPassPlan>[0]> = {}) =>
            createTesseractPassPlan({outputBase: '/work/out', languages: ['eng'], dpi: 300, ...overrides});
        const base = plan();

        // dpi, page segmentation, Sauvola thresholding and character boxes are set on every call of the -r3 CLI.
        for (const runtimeVariant of [
            plan({dpi: 150}),
            plan({options: {pageSegmentationMode: 6}}),
            plan({options: {qualityProfile: 'poor-scan'}}),
            {...base, runtime: {...base.runtime, hocrCharBoxes: true}},
            plan({outputBase: '/work/other'}),
        ]) {
            expect(runtimeVariant.initKey).toBe(base.initKey);
        }
        // Languages, dictionaries and character alternatives (lstm_choice_mode, which SetVariable would not pass on to sub-languages) are Init's.
        expect(plan({languages: ['fra']}).initKey).not.toBe(base.initKey);
        expect(plan({languages: ['eng', 'fra']}).initKey).not.toBe(plan({languages: ['fra', 'eng']}).initKey);
        expect(plan({options: {qualityProfile: 'accurate'}}).initKey).not.toBe(base.initKey);
        const characters = plan({characters: true});
        expect(characters.initKey).not.toBe(base.initKey);
        expect(characters.initVariables).toContainEqual(['lstm_choice_mode', '2']);
        expect(plan({languages: ['ell']}).models).toEqual(['ell', 'grc']);
        expect(plan({languages: ['srp']})).toMatchObject({languages: ['srp', '~srp_latn'], models: ['srp']});
        // The contract refuses a plan whose key does not name its Init values, or that sets a per-call variable at Init.
        expect(v.is(OCR_PASS_PLANS_SCHEMA, [base])).toBe(true);
        expect(v.is(OCR_PASS_PLANS_SCHEMA, [{...base, initKey: plan({languages: ['fra']}).initKey}])).toBe(false);
        const smuggled = {...base, initVariables: [...base.initVariables, ['thresholding_method', '2'] as [string, string]]};
        expect(v.is(OCR_PASS_PLANS_SCHEMA, [{...smuggled, initKey: createOcrPassInitKey(smuggled)}])).toBe(false);
        expect(v.is(OCR_PASS_PLANS_SCHEMA, [{...base, models: ['eng', 'fra']}])).toBe(false);
        // Its `-l` list names each pinned language once and excludes only what those languages declare.
        const withLanguages = (pass: typeof base, languages: string[]) => {
            const changed = {...pass, languages};
            return {...changed, initKey: createOcrPassInitKey(changed)};
        };
        const serbian = plan({languages: ['srp']});
        expect(v.is(OCR_PASS_PLANS_SCHEMA, [serbian])).toBe(true);
        expect(v.is(OCR_PASS_PLANS_SCHEMA, [withLanguages(base, ['eng', 'eng'])])).toBe(false);
        expect(v.is(OCR_PASS_PLANS_SCHEMA, [withLanguages(serbian, ['srp', '~srp_latn', '~srp_latn'])])).toBe(false);
        expect(v.is(OCR_PASS_PLANS_SCHEMA, [withLanguages(base, ['eng', 'klingon'])])).toBe(false);
        expect(v.is(OCR_PASS_PLANS_SCHEMA, [withLanguages(base, ['eng', '~srp_latn'])])).toBe(false);
        expect(v.is(OCR_PASS_PLANS_SCHEMA, [withLanguages(base, ['eng', '~osd'])])).toBe(false);
        expect(v.is(OCR_PASS_PLANS_SCHEMA, [withLanguages(serbian, ['srp'])])).toBe(false);
    });

    it('mounts each pass its own sub-language closure and keeps one warm instance per initKey', async () => {
        const {recognize, instances, loadedModels} = createFakeEngine();
        const plan = (languages: string[], outputBase: string, characters: boolean, extra = {}) =>
            createTesseractPassPlan({outputBase, languages, dpi: 300, characters, ...extra});

        // Early Print passes on a Latin page: ita_old and fra must NOT mount the unrelated 101.4 MiB lat.
        await recognize({
            image: GRAY_PAGE,
            passes: [plan(['lat'], '/work/out', true), plan(['ita_old'], '/work/ita_old', true), plan(['fra'], '/work/fra', true)],
        });
        expect(instances.map((instance) => instance.mounted)).toEqual([
            ['/tessdata/lat.traineddata'],
            ['/tessdata/ita_old.traineddata'],
            ['/tessdata/fra.traineddata'],
        ]);

        // Another fra character pass at another resolution, page segmentation and thresholding reuses the warm instance.
        await recognize({
            image: GRAY_PAGE,
            passes: [plan(['fra'], '/work/fra', true, {dpi: 150, options: {pageSegmentationMode: 6, qualityProfile: 'poor-scan'}})],
        });
        expect(instances).toHaveLength(3);
        const reusedCall = instances[2]!.calls.at(-1)!;
        expect(reusedCall.join(' ')).toContain('--dpi 150 --psm 6');
        expect(reusedCall).toContain('thresholding_method=2');

        // Without characters the pass has other Init variables (no lstm_choice_mode): a fresh instance.
        await recognize({image: GRAY_PAGE, passes: [plan(['fra'], '/work/out', false)]});
        expect(instances).toHaveLength(4);
        expect(instances[3]!.mounted).toEqual(['/tessdata/fra.traineddata']);

        // `ell` mounts its `grc` sub-language too; Serbian excludes `~srp_latn` and mounts only `srp`.
        await recognize({image: GRAY_PAGE, passes: [plan(['ell'], '/work/out', false)]});
        expect(instances[4]!.mounted).toEqual(['/tessdata/ell.traineddata', '/tessdata/grc.traineddata']);
        await recognize({image: GRAY_PAGE, passes: [plan(['srp'], '/work/out', false)]});
        expect(instances[5]!.mounted).toEqual(['/tessdata/srp.traineddata']);
        expect(instances[5]!.calls[0]).toEqual(expect.arrayContaining(['-l', 'srp+~srp_latn']));
        expect(loadedModels).toContain('grc');

        // Desktop admission charges exactly the union of the passes' mounts.
        expect(
            resolveTesseractRequestModels({
                passes: [plan(['lat'], '/work/out', false), plan(['ita_old'], '/work/ita_old', true), plan(['ell'], '/work/x', true)],
            }),
        ).toEqual(['ell', 'grc', 'ita_old', 'lat']);
    });

    it.each([
        ['a page the cleanup binarized (PGM of black and white)', encodePnm(3, 1, 1, new Uint8Array([0, 255, 255])), false],
        ['a gray page (PGM)', encodePnm(3, 1, 1, new Uint8Array([0, 128, 255])), true],
        ['a color render (PPM)', encodePnm(1, 1, 3, new Uint8Array([0, 0, 0])), true],
    ])('reads %s with Sauvola thresholding only when it is not already bilevel', async (_label, image, sauvola) => {
        const {recognize, instances} = createFakeEngine();
        const poorScan = createTesseractPassPlan({
            outputBase: '/work/out',
            languages: ['eng'],
            dpi: 300,
            options: {qualityProfile: 'poor-scan'},
        });
        await recognize({image, passes: [poorScan]});
        expect(instances[0]!.calls[0]!.includes('thresholding_method=2')).toBe(sauvola);
        // A balanced pass never asks for Sauvola, whatever the page.
        await recognize({image, passes: enginePasses('eng')});
        expect(instances[0]!.calls[1]).not.toContain('thresholding_method=2');
        expect(isBilevelPnm(image)).toBe(!sauvola);
    });

    it('reads a page once for all its passes, early-print rereads included', async () => {
        const {recognize} = createFakeEngine();
        const longSHocr = new TextEncoder().encode(
            tesseractHocr(1000, 100, [
                {
                    lines: [
                        {
                            box: [10, 10, 610, 22],
                            words: Array.from({length: 20}, (_, i) => ({text: 'feftum', box: [10 + i * 30, 10, 30 + i * 30, 22] as const})),
                        },
                    ],
                },
            ]),
        );
        const itaOldCharHocr = new TextEncoder().encode(
            `<!DOCTYPE html><html><body><div class='ocr_page' title='bbox 0 0 1000 100'><span class='ocr_line' id='line_1_1' title="bbox 10 10 610 22; x_size 12">${Array.from(
                {length: 20},
                (_, i) => {
                    const left = 10 + i * 30;
                    const chars = [...'ſeſtum']
                        .map(
                            (ch, cIdx) =>
                                `<span class='ocrx_cinfo' title='x_bboxes ${left + cIdx * 3} 10 ${left + (cIdx + 1) * 3} 22; x_conf 95'>${ch}</span>`,
                        )
                        .join('');
                    return `<span class='ocrx_word' id='word_1_${i + 1}' title='bbox ${left} 10 ${left + 20} 22; x_wconf 95'>${chars}</span>`;
                },
            ).join(' ')}</span></div></body></html>`,
        );
        const recordedPassModels: string[][][] = [];
        const rendered: number[] = [];
        const released: number[] = [];
        await recognizeOcrPages({
            pages: [{pageNumber: 1, languages: ['lat']}],
            extractionDpi: 300,
            sourceDpiByPage: new Map(),
            options: {},
            lanes: 1,
            signal: new AbortController().signal,
            renderPage: async (pageNumber) => {
                rendered.push(pageNumber);
                return {image: GRAY_PAGE, width: 100, height: 100};
            },
            releaseRaster: (pageNumber) => released.push(pageNumber),
            runEngine: async (req) => {
                recordedPassModels.push(req.passes.map((pass) => pass.models));
                if (req.passes.length === 1 && req.passes[0]!.models.includes('ita_old')) {
                    return {passes: [{stderr: '', outputs: [itaOldCharHocr]}]};
                }
                if (req.passes.length === 1) {
                    return {passes: [{stderr: '', outputs: [longSHocr]}]};
                }
                return recognize(req);
            },
            prepareEarlyPrintModels: async () => undefined,
            readModel: async () => new Uint8Array([1]),
            acceptPage: async () => undefined,
        });
        expect(recordedPassModels).toEqual([[['lat']], [['ita_old']], [['lat'], ['fra']]]);
        expect(rendered).toEqual([1]);
        expect(released).toEqual([1]);
    });
});

/** The OCR utility process as main sees it, running its lanes as the real host does. */
class FakeUtilityChild extends EventEmitter {
    static nextPid = 4_000;
    // Whether a forked child starts on its own, or waits for `spawn()`.
    static autoSpawn = true;
    readonly pid = FakeUtilityChild.nextPid++;
    readonly requests: TOcrEngineHostRequest[] = [];
    readonly lanes = new Set<number>();
    exitOnShutdown = true;
    exited = false;
    killed = false;
    constructor(
        readonly path: string,
        readonly serviceName: string | undefined,
    ) {
        super();
        if (FakeUtilityChild.autoSpawn) {
            void Promise.resolve().then(() => this.spawn());
        }
    }
    spawn() {
        if (!this.exited) {
            this.emit('spawn');
        }
    }
    postMessage(request: TOcrEngineHostRequest) {
        if (this.exited) {
            return;
        }
        this.requests.push(request);
        switch (request.type) {
            case 'start':
                this.lanes.add(request.lane);
                return;
            case 'run': {
                const {lane, message} = request;
                void Promise.resolve(boundary.replyGate).then(() => {
                    if (this.lanes.has(lane)) {
                        this.send({type: 'reply', lane, reply: {id: message.id, ok: true, result: {passes: []}}});
                    }
                });
                return;
            }
            case 'end':
                if (this.lanes.delete(request.lane)) {
                    void Promise.resolve().then(() => this.send({type: 'exit', lane: request.lane, code: 1}));
                }
                return;
            case 'shutdown':
                if (this.exitOnShutdown) {
                    void Promise.resolve().then(() => this.exit(0));
                }
                return;
        }
    }
    send(event: TOcrEngineHostEvent) {
        if (!this.exited) {
            this.emit('message', event);
        }
    }
    exit(code: number) {
        if (this.exited) {
            return;
        }
        this.exited = true;
        this.lanes.clear();
        this.emit('exit', code);
    }
    kill() {
        this.killed = true;
        this.exit(15);
        return true;
    }
}

/**
 * An OCR utility process whose lanes answer pages only when told to, and
 * whose lanes named in `ignoredEnds` never answer their end request, as a
 * thread wedged inside Tesseract does.
 */
class StuckLaneUtilityChild extends FakeUtilityChild {
    readonly ignoredEnds = new Set<number>();
    readonly heldReplies = new Map<number, () => void>();
    refuseRuns = false;
    refuseStarts = false;
    // A killed process whose exit main has not seen yet.
    holdExitOnKill = false;
    override postMessage(request: TOcrEngineHostRequest) {
        if (this.exited) {
            return;
        }
        if ((this.refuseRuns && request.type === 'run') || (this.refuseStarts && request.type === 'start')) {
            throw new Error('channel closed');
        }
        if (request.type === 'end' && this.ignoredEnds.has(request.lane)) {
            this.requests.push(request);
            return;
        }
        if (request.type === 'run') {
            this.requests.push(request);
            const {lane, message} = request;
            this.heldReplies.set(lane, () => {
                if (this.lanes.has(lane)) {
                    this.send({type: 'reply', lane, reply: {id: message.id, ok: true, result: {passes: []}}});
                }
            });
            return;
        }
        super.postMessage(request);
    }
    reply(lane: number) {
        this.heldReplies.get(lane)?.();
        this.heldReplies.delete(lane);
    }
    override kill() {
        if (!this.holdExitOnKill) {
            return super.kill();
        }
        this.killed = true;
        return true;
    }
}

describe('OCR engine utility process', () => {
    const children: FakeUtilityChild[] = [];
    const workerData = {engineDir: '/app/wasm', tessdataDir: '/models'};

    beforeEach(() => {
        utility.fork = (path, _args, options) => {
            const child = new FakeUtilityChild(path, options.serviceName);
            children.push(child);
            return child;
        };
    });

    afterEach(() => {
        vi.clearAllTimers();
        vi.useRealTimers();
        children.length = 0;
        boundary.replyGate = undefined;
        FakeUtilityChild.autoSpawn = true;
    });

    function createHost() {
        return createOcrEngineHost({
            hostPath: '/app/ocr-engine-host.js',
            workerPath: '/app/ocr-engine-worker.js',
            workerData,
        });
    }

    async function createModels() {
        const dir = await mkdtemp(join(tmpdir(), 'ocr-host-models-'));
        onTestFinished(() => rm(dir, {recursive: true, force: true}));
        await writeFile(join(dir, 'eng.traineddata'), '');
        await truncate(join(dir, 'eng.traineddata'), 40 * MIB);
        return dir;
    }

    function runPage(pool: ReturnType<typeof createOcrEnginePool>, signal = new AbortController().signal) {
        return pool.run({image: new Uint8Array([0]), passes: enginePasses('eng')}, signal);
    }

    it('runs every lane in one utility process and exits it once the last lane has ended', async () => {
        const host = createHost();
        const first = host.startLane();
        const second = host.startLane();
        expect(children).toHaveLength(1);
        expect(children[0]).toMatchObject({path: '/app/ocr-engine-host.js', serviceName: OCR_ENGINE_SERVICE_NAME});
        // Lanes asked for before the process started reach it once it has.
        await vi.waitFor(() => expect(children[0]!.lanes.size).toBe(2));
        expect(children[0]!.requests[0]).toEqual({type: 'start', lane: 0, workerPath: '/app/ocr-engine-worker.js', workerData});

        await first.terminate();
        expect(children[0]!.requests.some((request) => request.type === 'shutdown')).toBe(false);
        await second.terminate();
        // No lanes left: the process is asked to exit and does, returning all its memory.
        await vi.waitFor(() => expect(children[0]!.exited).toBe(true));
        expect(children[0]!.requests.at(-1)).toEqual({type: 'shutdown'});
        expect(children[0]!.killed).toBe(false);

        // The next lane starts a fresh process.
        const third = host.startLane();
        expect(children).toHaveLength(2);
        await third.terminate();
        await vi.waitFor(() => expect(children[1]!.exited).toBe(true));
    });

    it('exits the utility process when its idle lanes reach their idle time, and restarts it for the next page', async () => {
        vi.useFakeTimers();
        const host = createHost();
        const broker = new JobBroker(POOL_CAPACITY);
        const pool = createOcrEnginePool({size: () => 2, tessdataDir: await createModels(), startLane: () => host.startLane(), broker});
        try {
            await expect(Promise.all([runPage(pool), runPage(pool)])).resolves.toHaveLength(2);
            expect(children).toHaveLength(1);
            expect(broker.getSnapshot().used.estimatedResidentBytes).toBeGreaterThan(0);

            await vi.advanceTimersByTimeAsync(60_000);
            expect(children[0]!.exited).toBe(true);
            expect(children[0]!.killed).toBe(false);
            expect(broker.getSnapshot()).toMatchObject({active: 0, used: {cpuTokens: 0, estimatedResidentBytes: 0}});

            await expect(runPage(pool)).resolves.toEqual({passes: []});
            expect(children).toHaveLength(2);
            expect(children[1]!.exited).toBe(false);
        } finally {
            pool.terminate();
            host.shutdown();
        }
    });

    it('fails the pages in flight when the utility process dies, frees their memory, and restarts it for the next page', async () => {
        const host = createHost();
        const broker = new JobBroker(POOL_CAPACITY);
        const pool = createOcrEnginePool({size: () => 2, tessdataDir: await createModels(), startLane: () => host.startLane(), broker});
        try {
            const reply = Promise.withResolvers<void>();
            boundary.replyGate = reply.promise;
            const pages = [runPage(pool), runPage(pool)];
            await vi.waitFor(() => expect(children[0]?.requests.filter((request) => request.type === 'run')).toHaveLength(2));

            children[0]!.exit(134);

            for (const page of pages) {
                const error = await page.then(
                    () => null,
                    (caught: unknown) => caught,
                );
                expect(error).toBeInstanceOf(Error);
                expect((error as Error).message).toMatch(/OCR engine process exited unexpectedly \(exit code 134/u);
                expect((error as Error).cause).toBeInstanceOf(OcrEngineHostExitError);
                expect((error as Error).cause).toMatchObject({exitCode: 134, pid: children[0]!.pid, code: 'OCR_ENGINE_HOST_EXITED'});
            }
            expect(broker.getSnapshot()).toMatchObject({active: 0, queued: 0, used: {cpuTokens: 0, estimatedResidentBytes: 0}});

            reply.resolve();
            boundary.replyGate = undefined;
            await expect(runPage(pool)).resolves.toEqual({passes: []});
            expect(children).toHaveLength(2);
        } finally {
            pool.terminate();
            host.shutdown();
        }
    });

    it('cancels a busy page by ending its lane inside the utility process, which keeps running other lanes', async () => {
        const host = createHost();
        const broker = new JobBroker(POOL_CAPACITY);
        const pool = createOcrEnginePool({size: () => 2, tessdataDir: await createModels(), startLane: () => host.startLane(), broker});
        try {
            const reply = Promise.withResolvers<void>();
            boundary.replyGate = reply.promise;
            const canceled = new AbortController();
            const page = runPage(pool, canceled.signal);
            const other = runPage(pool);
            await vi.waitFor(() => expect(children[0]?.requests.filter((request) => request.type === 'run')).toHaveLength(2));

            canceled.abort(new Error('user canceled'));
            await expect(page).rejects.toThrow('user canceled');
            await vi.waitFor(() => expect(children[0]!.requests).toContainEqual({type: 'end', lane: 0}));
            expect(children[0]!.exited).toBe(false);

            reply.resolve();
            await expect(other).resolves.toEqual({passes: []});
            expect(children).toHaveLength(1);
        } finally {
            pool.terminate();
            host.shutdown();
        }
    });

    it('asks the utility process to exit at shutdown and kills it if it has not after its grace time', async () => {
        vi.useFakeTimers();
        const host = createHost();
        const lane = host.startLane();
        const exits: number[] = [];
        lane.on('exit', (code) => exits.push(code));
        await vi.advanceTimersByTimeAsync(0);
        children[0]!.exitOnShutdown = false;

        host.shutdown();
        await vi.advanceTimersByTimeAsync(0);
        expect(children[0]!.requests.at(-1)).toEqual({type: 'shutdown'});
        expect(children[0]!.killed).toBe(false);

        await vi.advanceTimersByTimeAsync(5_000);
        expect(children[0]!.killed).toBe(true);
        // An exit main asked for fails nothing; the lane just ends.
        expect(exits).toEqual([15]);
    });

    async function createPagePool(host: ReturnType<typeof createHost>, broker = new JobBroker(POOL_CAPACITY)) {
        return {
            broker,
            pool: createOcrEnginePool({size: () => 2, tessdataDir: await createModels(), startLane: () => host.startLane(), broker}),
        };
    }

    async function failureOf(page: Promise<unknown>) {
        return page.then(
            () => null,
            (caught: unknown) => caught as Error,
        );
    }

    it('reports a fatal error of the utility process without throwing into main, and fails its pages on the exit that follows', async () => {
        const host = createHost();
        const {pool, broker} = await createPagePool(host);
        try {
            const reply = Promise.withResolvers<void>();
            boundary.replyGate = reply.promise;
            const page = runPage(pool);
            await vi.waitFor(() => expect(children[0]?.requests.some((request) => request.type === 'run')).toBe(true));

            // An EventEmitter 'error' with no listener would throw here.
            expect(() => children[0]!.emit('error', 'FatalError', 'v8::ToLocalChecked Empty MaybeLocal', '')).not.toThrow();
            children[0]!.exit(133);

            const error = await failureOf(page);
            expect(error?.cause).toBeInstanceOf(OcrEngineHostExitError);
            expect(error?.cause).toMatchObject({exitCode: 133, failure: 'FatalError at v8::ToLocalChecked Empty MaybeLocal'});
            expect(error?.message).toContain('FatalError at v8::ToLocalChecked Empty MaybeLocal');
            expect(broker.getSnapshot().used).toMatchObject({cpuTokens: 0, estimatedResidentBytes: 0});
            reply.resolve();
        } finally {
            pool.terminate();
            host.shutdown();
        }
    });

    it('fails and ends only the lane whose message main cannot read', async () => {
        const host = createHost();
        const {pool} = await createPagePool(host);
        try {
            const reply = Promise.withResolvers<void>();
            boundary.replyGate = reply.promise;
            const broken = runPage(pool);
            const other = runPage(pool);
            await vi.waitFor(() => expect(children[0]?.requests.filter((request) => request.type === 'run')).toHaveLength(2));

            children[0]!.emit('message', {type: 'reply', lane: 0, reply: {id: 0, ok: true, result: {passes: 'not passes'}}});

            await expect(broken).rejects.toThrow('The OCR engine returned an invalid result');
            expect(children[0]!.requests).toContainEqual({type: 'end', lane: 0});
            expect(children[0]!.killed).toBe(false);
            reply.resolve();
            await expect(other).resolves.toEqual({passes: []});
        } finally {
            pool.terminate();
            host.shutdown();
        }
    });

    it.each([
        ['no lane', {type: 'reply'}],
        ['a lane that is not a number', {type: 'exit', lane: 'zero', code: 0}],
        ['a lane it does not run', {type: 'reply', lane: 99, reply: null}],
    ])('fails every page and kills the utility process for a message with %s', async (_case, message) => {
        const host = createHost();
        const {pool, broker} = await createPagePool(host);
        try {
            const reply = Promise.withResolvers<void>();
            boundary.replyGate = reply.promise;
            const pages = [runPage(pool), runPage(pool)];
            await vi.waitFor(() => expect(children[0]?.requests.filter((request) => request.type === 'run')).toHaveLength(2));

            children[0]!.emit('message', message);

            for (const page of pages) {
                await expect(page).rejects.toThrow('The OCR engine process sent a message main cannot read');
            }
            expect(children[0]!.killed).toBe(true);
            await vi.waitFor(() => expect(broker.getSnapshot().used).toMatchObject({cpuTokens: 0, estimatedResidentBytes: 0}));

            reply.resolve();
            boundary.replyGate = undefined;
            await expect(runPage(pool)).resolves.toEqual({passes: []});
            expect(children).toHaveLength(2);
        } finally {
            pool.terminate();
            host.shutdown();
        }
    });

    it('starts a fresh utility process for a lane asked for while the previous one is still exiting', async () => {
        vi.useFakeTimers();
        const host = createHost();
        const first = host.startLane();
        await vi.advanceTimersByTimeAsync(0);
        const retiring = children[0]!;
        retiring.exitOnShutdown = false;
        await first.terminate();
        expect(retiring.requests.at(-1)).toEqual({type: 'shutdown'});

        const next = host.startLane();
        const nextExits: number[] = [];
        next.on('exit', (code) => nextExits.push(code));
        await vi.advanceTimersByTimeAsync(0);
        expect(children).toHaveLength(2);
        expect(children[1]!.lanes.has(1)).toBe(true);
        expect(retiring.requests.filter((request) => request.type === 'start')).toHaveLength(1);

        retiring.exit(0);
        // Its exit clears its own kill timer and touches nothing of the fresh process.
        await vi.advanceTimersByTimeAsync(5_000);
        expect(retiring.killed).toBe(false);
        expect(children[1]!).toMatchObject({exited: false, killed: false});
        expect(nextExits).toEqual([]);

        await next.terminate();
        await vi.advanceTimersByTimeAsync(0);
        expect(children[1]!.exited).toBe(true);
    });

    it('starts no process when forking throws, and forks again for the next lane', () => {
        const host = createHost();
        const fork = utility.fork;
        utility.fork = () => {
            throw new Error('utility fork boom');
        };
        expect(() => host.startLane()).toThrow('utility fork boom');
        utility.fork = fork;

        const lane = host.startLane();
        expect(children).toHaveLength(1);
        void lane.terminate();
    });

    it('fails a lane whose utility process exits before it started, and forks again for the next lane', async () => {
        FakeUtilityChild.autoSpawn = false;
        const host = createHost();
        const lane = host.startLane();
        const errors: Error[] = [];
        lane.on('error', (error) => errors.push(error));
        const exited = lane.terminate();

        children[0]!.exit(1);

        await expect(exited).resolves.toBe(1);
        expect(errors).toHaveLength(1);
        expect(errors[0]).toBeInstanceOf(OcrEngineHostExitError);
        expect(errors[0]).toMatchObject({exitCode: 1});
        expect(children[0]!.requests).toEqual([]);

        host.startLane();
        expect(children).toHaveLength(2);
        children[1]!.spawn();
        expect(children[1]!.requests).toHaveLength(1);
        host.shutdown();
    });

    it('sends only the exit request to a process told to close before it started, and gives it its grace time once it has', async () => {
        vi.useFakeTimers();
        FakeUtilityChild.autoSpawn = false;
        const host = createHost();
        host.startLane();
        const child = children[0]!;
        child.exitOnShutdown = false;

        host.shutdown();
        // Its grace time runs out before it starts: there is nothing to kill yet.
        await vi.advanceTimersByTimeAsync(5_000);
        expect(child.killed).toBe(false);

        child.spawn();
        expect(child.requests).toEqual([{type: 'shutdown'}]);
        await vi.advanceTimersByTimeAsync(4_999);
        expect(child.killed).toBe(false);
        await vi.advanceTimersByTimeAsync(1);
        expect(child.killed).toBe(true);
    });

    describe('a lane that does not end', () => {
        const stuck: StuckLaneUtilityChild[] = [];

        beforeEach(() => {
            stuck.length = 0;
            utility.fork = (path, _args, options) => {
                const child = new StuckLaneUtilityChild(path, options.serviceName);
                children.push(child);
                stuck.push(child);
                return child;
            };
        });

        // Starts a page whose reply the process holds, and returns its lane.
        async function startHeldPage(pool: ReturnType<typeof createOcrEnginePool>, ownerId: string, signal = new AbortController().signal) {
            const before = new Set(stuck.at(-1)?.heldReplies.keys() ?? []);
            const page = pool.run({image: new Uint8Array([0]), passes: enginePasses('eng')}, signal, ownerId);
            void page.catch(() => undefined);
            await vi.waitFor(() => expect(stuck.at(-1)?.heldReplies.size).toBe(before.size + 1));
            const lane = [...stuck.at(-1)!.heldReplies.keys()].find((candidate) => !before.has(candidate))!;
            return {page, lane};
        }

        it("kills its process after the grace time, requeues another job's page, ends the parked lane and frees leases only on exit", async () => {
            vi.useFakeTimers();
            const host = createHost();
            const broker = new JobBroker(POOL_CAPACITY);
            const pool = createOcrEnginePool({size: () => 3, tessdataDir: await createModels(), startLane: () => host.startLane(), broker});
            try {
                const canceled = new AbortController();
                const canceledPage = await startHeldPage(pool, 'ocr:job-a', canceled.signal);
                const otherJobPage = await startHeldPage(pool, 'ocr:job-b');
                const parked = await startHeldPage(pool, 'ocr:job-c');
                stuck[0]!.reply(parked.lane);
                await expect(parked.page).resolves.toEqual({passes: []});
                const process = stuck[0]!;
                expect(process.lanes.size).toBe(3);

                process.ignoredEnds.add(canceledPage.lane);
                canceled.abort(new Error('user canceled'));
                const canceledFailure = failureOf(canceledPage.page);
                await vi.advanceTimersByTimeAsync(4_999);
                expect(process.requests).toContainEqual({type: 'end', lane: canceledPage.lane});
                expect(process.killed).toBe(false);
                // The canceled lane still holds its core and memory: it has not exited.
                expect(broker.getSnapshot().used.cpuTokens).toBe(2);

                await vi.advanceTimersByTimeAsync(1);
                expect(process.killed).toBe(true);
                const error = await canceledFailure;
                expect(error?.message).toBe('user canceled');
                // The process exit proves the lane no longer reads its page.
                expect(getUnprovenNativeTerminationDetail(error)).toBeUndefined();

                // The other job's page was displaced, not failed: it runs again on a fresh process.
                await vi.waitFor(() => expect(stuck[1]?.heldReplies.size).toBe(1));
                expect(process.lanes.size).toBe(0);
                stuck[1]!.reply([...stuck[1]!.heldReplies.keys()][0]!);
                await expect(otherJobPage.page).resolves.toEqual({passes: []});
                expect(children).toHaveLength(2);
                // Only the requeued page's warm lane is charged now: memory, no core.
                expect(broker.getSnapshot()).toMatchObject({active: 1, used: {cpuTokens: 0}});
            } finally {
                pool.terminate();
                host.shutdown();
            }
            await vi.waitFor(() =>
                expect(broker.getSnapshot()).toMatchObject({active: 0, used: {cpuTokens: 0, estimatedResidentBytes: 0}}),
            );
        });

        it('admits the page waiting for the only core once the lane holding it is killed', async () => {
            vi.useFakeTimers();
            const host = createHost();
            const broker = new JobBroker({...POOL_CAPACITY, cpuTokens: 1});
            const pool = createOcrEnginePool({size: () => 2, tessdataDir: await createModels(), startLane: () => host.startLane(), broker});
            try {
                const canceled = new AbortController();
                const canceledPage = await startHeldPage(pool, 'ocr:job-a', canceled.signal);
                const waiting = pool.run(
                    {image: new Uint8Array([0]), passes: enginePasses('eng')},
                    new AbortController().signal,
                    'ocr:job-b',
                );
                await vi.waitFor(() => expect(broker.getSnapshot().queued).toBe(1));

                stuck[0]!.ignoredEnds.add(canceledPage.lane);
                canceled.abort(new Error('user canceled'));
                await vi.advanceTimersByTimeAsync(4_999);
                expect(broker.getSnapshot()).toMatchObject({queued: 1, used: {cpuTokens: 1}});
                expect(stuck).toHaveLength(1);

                await vi.advanceTimersByTimeAsync(1);
                expect(stuck[0]!.killed).toBe(true);
                await expect(canceledPage.page).rejects.toThrow('user canceled');
                await vi.waitFor(() => expect(stuck[1]?.heldReplies.size).toBe(1));
                stuck[1]!.reply([...stuck[1]!.heldReplies.keys()][0]!);
                await expect(waiting).resolves.toEqual({passes: []});
            } finally {
                pool.terminate();
                host.shutdown();
            }
            await vi.waitFor(() =>
                expect(broker.getSnapshot()).toMatchObject({active: 0, used: {cpuTokens: 0, estimatedResidentBytes: 0}}),
            );
        });

        it('retires a process that refuses a request: that page fails, the other pages run again on a fresh process', async () => {
            const host = createHost();
            const broker = new JobBroker(POOL_CAPACITY);
            const pool = createOcrEnginePool({size: () => 3, tessdataDir: await createModels(), startLane: () => host.startLane(), broker});
            try {
                const first = await startHeldPage(pool, 'ocr:job-a');
                const second = await startHeldPage(pool, 'ocr:job-b');
                stuck[0]!.refuseRuns = true;

                const refused = pool.run(
                    {image: new Uint8Array([0]), passes: enginePasses('eng')},
                    new AbortController().signal,
                    'ocr:job-c',
                );
                await expect(refused).rejects.toThrow('The OCR engine process could not take a request (channel closed)');
                expect(stuck[0]!.killed).toBe(true);

                await vi.waitFor(() => expect(stuck[1]?.heldReplies.size).toBe(2));
                for (const lane of [...stuck[1]!.heldReplies.keys()]) {
                    stuck[1]!.reply(lane);
                }
                await expect(first.page).resolves.toEqual({passes: []});
                await expect(second.page).resolves.toEqual({passes: []});
                expect(children).toHaveLength(2);
            } finally {
                pool.terminate();
                host.shutdown();
            }
            await vi.waitFor(() =>
                expect(broker.getSnapshot()).toMatchObject({active: 0, used: {cpuTokens: 0, estimatedResidentBytes: 0}}),
            );
        });

        it('fails a page with the refusal of its lane start on a running process, keeping its charge until the process exits', async () => {
            const host = createHost();
            const broker = new JobBroker(POOL_CAPACITY);
            const pool = createOcrEnginePool({size: () => 3, tessdataDir: await createModels(), startLane: () => host.startLane(), broker});
            try {
                const running = await startHeldPage(pool, 'ocr:job-a');
                const process = stuck[0]!;
                process.refuseStarts = true;
                process.holdExitOnKill = true;

                const refused = pool.run(
                    {image: new Uint8Array([0]), passes: enginePasses('eng')},
                    new AbortController().signal,
                    'ocr:job-b',
                );
                const refusal = failureOf(refused);
                await vi.waitFor(() => expect(process.killed).toBe(true));
                // Both lanes of the killed process, the refused one included,
                // stay charged while it may still run.
                await new Promise((resolve) => setImmediate(resolve));
                expect(broker.getSnapshot().used.cpuTokens).toBe(2);

                process.exit(15);
                expect((await refusal)?.message).toContain('The OCR engine process could not take a request (channel closed)');
                // The displaced page runs again on a fresh process.
                await vi.waitFor(() => expect(stuck[1]?.heldReplies.size).toBe(1));
                stuck[1]!.reply([...stuck[1]!.heldReplies.keys()][0]!);
                await expect(running.page).resolves.toEqual({passes: []});
            } finally {
                pool.terminate();
                host.shutdown();
            }
            await vi.waitFor(() =>
                expect(broker.getSnapshot()).toMatchObject({active: 0, used: {cpuTokens: 0, estimatedResidentBytes: 0}}),
            );
        });
    });
});

// An engine worker thread that answers every page with the image bytes (or file contents) it was given.
const ECHO_ENGINE_WORKER_SOURCE = `
import {readFile} from 'node:fs/promises';
import {parentPort} from 'node:worker_threads';
parentPort.on('message', async ({id, request}) => {
    const bytes = request.image instanceof Uint8Array
        ? request.image
        : new Uint8Array(await readFile(request.image.path));
    parentPort.postMessage({id, ok: true, result: {passes: [{stderr: '', outputs: [bytes]}]}});
});
`;

describe('OCR engine utility process entry', () => {
    it('runs lanes as real worker threads, ends a lane on request, and exits on shutdown', async () => {
        const dir = await mkdtemp(join(tmpdir(), 'ocr-host-entry-'));
        onTestFinished(() => rm(dir, {recursive: true, force: true}));
        const workerPath = join(dir, 'echo-engine.mjs');
        const workerData = {engineDir: dir, tessdataDir: dir};
        await writeFile(workerPath, ECHO_ENGINE_WORKER_SOURCE);

        const port = new EventEmitter();
        const events: unknown[] = [];
        const parentPort = {
            on: (event: string, listener: (message: {data: unknown}) => void) => port.on(event, listener),
            postMessage: (event: unknown) => events.push(event),
        };
        const exited = Promise.withResolvers<number | undefined>();
        const exit = vi.spyOn(process, 'exit').mockImplementation(((code?: number) => {
            exited.resolve(code);
        }) as typeof process.exit);
        Object.defineProperty(process, 'parentPort', {value: parentPort, configurable: true});
        onTestFinished(() => {
            exit.mockRestore();
            Reflect.deleteProperty(process, 'parentPort');
        });
        await import('@electron/features/ocr/main/ocrEngineHost');

        const post = (data: TOcrEngineHostRequest) => port.emit('message', {data});
        const rasterPath = join(dir, 'page-1.ppm');
        await writeFile(rasterPath, new Uint8Array([9, 8, 7]));
        post({type: 'start', lane: 7, workerPath, workerData});
        post({type: 'start', lane: 8, workerPath, workerData});
        post({type: 'run', lane: 7, message: {id: 3, request: {image: new Uint8Array([1, 2, 3]), passes: enginePasses('eng')}}});
        await vi.waitFor(() =>
            expect(events).toContainEqual({
                type: 'reply',
                lane: 7,
                reply: {id: 3, ok: true, result: {passes: [{stderr: '', outputs: [new Uint8Array([1, 2, 3])]}]}},
            }),
        );
        post({
            type: 'run',
            lane: 7,
            message: {
                id: 6,
                request: {image: {kind: 'file', path: rasterPath, width: 100, height: 100}, passes: enginePasses('eng')},
            },
        });
        await vi.waitFor(() =>
            expect(events).toContainEqual({
                type: 'reply',
                lane: 7,
                reply: {id: 6, ok: true, result: {passes: [{stderr: '', outputs: [new Uint8Array([9, 8, 7])]}]}},
            }),
        );
        // Main reads what the utility process sent with the engine's result contract.
        expect(events.map(decodeOcrEngineHostEvent)).not.toContain(null);

        // A malformed request is answered at once rather than ending the
        // process or leaving its page to wait for its time limit: a page it
        // names fails alone, and otherwise its lane fails.
        port.emit('message', {data: {type: 'run', lane: 7, message: {id: 11, request: {image: 'not a raster', passes: []}}}});
        expect(events.at(-1)).toEqual({
            type: 'reply',
            lane: 7,
            reply: {id: 11, ok: false, error: 'The OCR engine process rejected a malformed request'},
        });
        port.emit('message', {data: {type: 'run', lane: 7}});
        expect(events.at(-1)).toEqual({type: 'error', lane: 7, message: 'The OCR engine process rejected a malformed request'});
        expect(events.map(decodeOcrEngineHostEvent)).not.toContain(null);
        post({type: 'end', lane: 7});
        await vi.waitFor(() => expect(events).toContainEqual({type: 'exit', lane: 7, code: 1}));
        expect(events.filter((event) => (event as {type: string}).type === 'exit')).toHaveLength(1);

        // Ending a lane the process does not have answers at once, so main never waits on it.
        post({type: 'end', lane: 99});
        expect(events).toContainEqual({type: 'exit', lane: 99, code: 1});

        // A page that cannot be sent to its worker fails that lane alone.
        post({
            type: 'run',
            lane: 8,
            message: {
                id: 4,
                request: {
                    image: new Uint8Array([4]),
                    // A valid plan that structured clone cannot copy.
                    passes: [Object.assign(enginePasses('eng')[0]!, {notCloneable: () => undefined})],
                },
            },
        });
        expect(events.at(-1)).toMatchObject({type: 'error', lane: 8});
        post({type: 'run', lane: 8, message: {id: 5, request: {image: new Uint8Array([5]), passes: enginePasses('eng')}}});
        await vi.waitFor(() =>
            expect(events).toContainEqual(expect.objectContaining({type: 'reply', lane: 8, reply: expect.objectContaining({id: 5})})),
        );

        post({type: 'shutdown'});
        // Once shutting down it takes no more work: an end for a lane it does
        // not have, answered at once above, now gets no answer.
        post({type: 'start', lane: 9, workerPath, workerData});
        post({type: 'end', lane: 77});
        expect(events.some((event) => (event as {lane?: number}).lane === 77)).toBe(false);
        post({type: 'shutdown'});
        await expect(exited.promise).resolves.toBe(0);
        expect(events).toContainEqual({type: 'exit', lane: 8, code: 1});
        expect(events.some((event) => (event as {lane?: number}).lane === 9)).toBe(false);
        expect(exit).toHaveBeenCalledTimes(1);
    });
});
