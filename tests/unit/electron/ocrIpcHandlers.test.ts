import { EventEmitter } from 'node:events';
import { mkdtemp, rm, truncate, writeFile } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { createOcrEnginePool } from '@electron/features/ocr/main/ocrEnginePool';
import { createOcrEngineHost, OcrEngineHostExitError } from '@electron/features/ocr/main/ocrEngineHostClient';
import { getUnprovenNativeTerminationDetail } from '@electron/utils/nativeTerminationProof';
import * as v from 'valibot';
import { createOcrPassInitKey, OCR_PASS_PLANS_SCHEMA } from '@contracts/browserOcrEngine';
import { createTesseractPassPlan } from '@ocr-core/tesseractRecipe';
import type { TOcrEngineHostEvent, TOcrEngineHostRequest } from '@electron/features/ocr/main/ocrEngineHostProtocol';
import { JobBroker } from '@electron/resources/jobBroker';
import type { TRegisteredHandler } from '@tests/unit/electron/helpers/ipcRegistryHarness';
import { afterEach, beforeEach, describe, expect, it, onTestFinished, vi } from 'vitest';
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

const utility = vi.hoisted(() => ({
    fork: undefined as unknown as (path: string, args: string[], options: { serviceName?: string }) => unknown,
}));

vi.mock('electron', () => ({
    app: { isPackaged: false },
    BrowserWindow: { fromWebContents: vi.fn(() => null) },
    ipcMain: { handle: vi.fn() },
    utilityProcess: { fork: (path: string, args: string[], options: { serviceName?: string }) => utility.fork(path, args, options) },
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
    postMessage({ id, request }: { id: number; request?: { passes?: Array<{ initKey: string }> } }) {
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
                result: { passes: [] },
                ...(wasmMemoryBytes === undefined ? {} : { wasmMemoryBytes }),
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
    return [createTesseractPassPlan({ outputBase: '/work/out', languages, dpi: 300 })];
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
                pool.run({ image: new Uint8Array([0]), passes: enginePasses('fra') }, new AbortController().signal),
                pool.run({ image: new Uint8Array([0]), passes: enginePasses('fra') }, new AbortController().signal),
            ];
            await vi.waitFor(() => expect(boundary.workers).toHaveLength(2));
            reply.resolve();
            await Promise.all(warmUps);
            boundary.replyGate = undefined;
            expect(broker.getSnapshot().used.estimatedResidentBytes).toBe(2 * PAGE_HEAP_BYTES);

            // Each now needs 150 MiB more; together they do not fit.
            await expect(
                Promise.all([
                    pool.run({ image: new Uint8Array([0]), passes: enginePasses('eng') }, new AbortController().signal),
                    pool.run({ image: new Uint8Array([0]), passes: enginePasses('eng') }, new AbortController().signal),
                ]),
            ).resolves.toHaveLength(2);
            expect(broker.getSnapshot().queued).toBe(0);
        } finally {
            pool.terminate();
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
            const pass1 = pool.run({ image: new Uint8Array([0]), passes: enginePasses('eng') }, abort1.signal).catch((error: unknown) => {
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
            const pass2Error = pool.run({ image: new Uint8Array([0]), passes: enginePasses('eng') }, abort2.signal).then(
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
            const first = pool.run({ image: new Uint8Array([0]), passes: [english!] }, new AbortController().signal);
            const second = pool.run({ image: new Uint8Array([0]), passes: [french!] }, new AbortController().signal);
            await vi.waitFor(() => expect(boundary.workers.flatMap((worker) => worker.initKeys)).toHaveLength(2));
            held.resolve();
            await Promise.all([first, second]);
            boundary.replyGate = undefined;
            const englishWorker = boundary.workers.find((worker) => worker.initKeys[0] === english!.initKey)!;
            const frenchWorker = boundary.workers.find((worker) => worker.initKeys[0] === french!.initKey)!;
            expect(englishWorker).not.toBe(frenchWorker);

            // Both idle: each language goes back to the worker that keeps it warm, whichever idles first.
            for (const pass of [french!, english!, french!, french!, english!]) {
                await pool.run({ image: new Uint8Array([0]), passes: [pass] }, new AbortController().signal);
            }
            expect(frenchWorker.initKeys).toEqual(Array.from({ length: 4 }, () => french!.initKey));
            expect(englishWorker.initKeys).toEqual(Array.from({ length: 3 }, () => english!.initKey));
            expect(boundary.workers).toHaveLength(2);
        } finally {
            pool.terminate();
        }
    });

    it('keeps a warm idle worker for one script when spawning a second lane for a different script fits inside the pool cap', async () => {
        const pool = createOcrEnginePool({
            size: () => 2,
            tessdataDir: '/unused/models',
            startLane: startFakeLane,
            broker: new JobBroker(POOL_CAPACITY),
        });
        try {
            const [english] = enginePasses('eng');
            const [french] = enginePasses('fra');
            const [german] = enginePasses('deu');

            // Sequential passes on two scripts: worker 1 stays warm on `eng`, worker 2 opens for `fra`.
            await pool.run({ image: new Uint8Array([0]), passes: [english!] }, new AbortController().signal);
            await pool.run({ image: new Uint8Array([0]), passes: [french!] }, new AbortController().signal);
            expect(boundary.workers).toHaveLength(2);

            // Returning to `eng` and `fra` reuses each script's own warm worker without re-instantiating.
            await pool.run({ image: new Uint8Array([0]), passes: [english!] }, new AbortController().signal);
            await pool.run({ image: new Uint8Array([0]), passes: [french!] }, new AbortController().signal);
            expect(boundary.workers[0]!.initKeys).toEqual([english!.initKey, english!.initKey]);
            expect(boundary.workers[1]!.initKeys).toEqual([french!.initKey, french!.initKey]);

            // Once the pool is at capacity (2/2), a third script reuses an idle worker rather than exceeding `size`.
            await pool.run({ image: new Uint8Array([0]), passes: [german!] }, new AbortController().signal);
            expect(boundary.workers).toHaveLength(2);
        } finally {
            pool.terminate();
        }
    });

    it('opens threaded lanes with maxThreads, charges cpuTokens, reuses them for 1-thread passes, and upgrades under-threaded idle lanes', async () => {
        const broker = new JobBroker({
            ...POOL_CAPACITY,
            cpuTokens: 8,
        });
        const laneThreadRequests: Array<number | undefined> = [];
        const pool = createOcrEnginePool({
            size: () => 1,
            tessdataDir: '/unused/models',
            startLane: (laneOptions) => {
                laneThreadRequests.push(laneOptions?.maxThreads);
                return startFakeLane();
            },
            broker,
        });
        try {
            const [english] = enginePasses('eng');

            // 1-thread pass starts a single-threaded lane (no maxThreads override).
            await pool.run({ image: new Uint8Array([0]), passes: [english!] }, new AbortController().signal);
            expect(laneThreadRequests).toEqual([undefined]);

            // 4-thread pass when pool is full retires the 1-thread idle lane and spawns a 4-thread lane,
            // charging 4 cpuTokens while running.
            const held = Promise.withResolvers<void>();
            boundary.replyGate = held.promise;
            const threadedRun = pool.run({ image: new Uint8Array([0]), passes: [english!], threads: 4 }, new AbortController().signal);
            await vi.waitFor(() => expect(laneThreadRequests).toEqual([undefined, 4]));
            expect(broker.getSnapshot().used.cpuTokens).toBe(4);
            held.resolve();
            await threadedRun;
            boundary.replyGate = undefined;
            expect(broker.getSnapshot().used.cpuTokens).toBe(0);

            // Subsequent 1-thread pass reuses the warm 4-thread lane without respawning.
            await pool.run({ image: new Uint8Array([0]), passes: [english!], threads: 1 }, new AbortController().signal);
            expect(laneThreadRequests).toEqual([undefined, 4]);
        } finally {
            pool.terminate();
        }
    });
});

describe('createTesseractEngine WASM memory introspection', () => {
    it('keys warm instances by initKey: per-call parameters reuse one, languages and Init variables split them', () => {
        const plan = (overrides: Partial<Parameters<typeof createTesseractPassPlan>[0]> = {}) =>
            createTesseractPassPlan({ outputBase: '/work/out', languages: ['eng'], dpi: 300, ...overrides });
        const base = plan();

        // dpi, page segmentation, Sauvola thresholding and character boxes are set on every call of the -r3 CLI.
        for (const runtimeVariant of [
            plan({ dpi: 150 }),
            plan({ options: { pageSegmentationMode: 6 } }),
            plan({ options: { qualityProfile: 'poor-scan' } }),
            { ...base, runtime: { ...base.runtime, hocrCharBoxes: true } },
            plan({ outputBase: '/work/other' }),
        ]) {
            expect(runtimeVariant.initKey).toBe(base.initKey);
        }
        // Languages, dictionaries and character alternatives (lstm_choice_mode, which SetVariable would not pass on to sub-languages) are Init's.
        expect(plan({ languages: ['fra'] }).initKey).not.toBe(base.initKey);
        expect(plan({ languages: ['eng', 'fra'] }).initKey).not.toBe(plan({ languages: ['fra', 'eng'] }).initKey);
        expect(plan({ options: { qualityProfile: 'accurate' } }).initKey).not.toBe(base.initKey);
        const characters = plan({ characters: true });
        expect(characters.initKey).not.toBe(base.initKey);
        expect(characters.initVariables).toContainEqual(['lstm_choice_mode', '2']);
        expect(plan({ languages: ['ell'] }).models).toEqual(['ell', 'grc']);
        expect(plan({ languages: ['srp'] })).toMatchObject({ languages: ['srp', '~srp_latn'], models: ['srp'] });
        // The contract refuses a plan whose key does not name its Init values, or that sets a per-call variable at Init.
        expect(v.is(OCR_PASS_PLANS_SCHEMA, [base])).toBe(true);
        expect(v.is(OCR_PASS_PLANS_SCHEMA, [{ ...base, initKey: plan({ languages: ['fra'] }).initKey }])).toBe(false);
        const smuggled = { ...base, initVariables: [...base.initVariables, ['thresholding_method', '2'] as [string, string]] };
        expect(v.is(OCR_PASS_PLANS_SCHEMA, [{ ...smuggled, initKey: createOcrPassInitKey(smuggled) }])).toBe(false);
        expect(v.is(OCR_PASS_PLANS_SCHEMA, [{ ...base, models: ['eng', 'fra'] }])).toBe(false);
        // Its `-l` list names each pinned language once and excludes only what those languages declare.
        const withLanguages = (pass: typeof base, languages: string[]) => {
            const changed = { ...pass, languages };
            return { ...changed, initKey: createOcrPassInitKey(changed) };
        };
        const serbian = plan({ languages: ['srp'] });
        expect(v.is(OCR_PASS_PLANS_SCHEMA, [serbian])).toBe(true);
        expect(v.is(OCR_PASS_PLANS_SCHEMA, [withLanguages(base, ['eng', 'eng'])])).toBe(false);
        expect(v.is(OCR_PASS_PLANS_SCHEMA, [withLanguages(serbian, ['srp', '~srp_latn', '~srp_latn'])])).toBe(false);
        expect(v.is(OCR_PASS_PLANS_SCHEMA, [withLanguages(base, ['eng', 'klingon'])])).toBe(false);
        expect(v.is(OCR_PASS_PLANS_SCHEMA, [withLanguages(base, ['eng', '~srp_latn'])])).toBe(false);
        expect(v.is(OCR_PASS_PLANS_SCHEMA, [withLanguages(base, ['eng', '~osd'])])).toBe(false);
        expect(v.is(OCR_PASS_PLANS_SCHEMA, [withLanguages(serbian, ['srp'])])).toBe(false);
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
    readonly path: string;
    readonly serviceName: string | undefined;

    constructor(path: string, serviceName: string | undefined) {
        super();
        this.path = path;
        this.serviceName = serviceName;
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
                const { lane, message } = request;
                void Promise.resolve(boundary.replyGate).then(() => {
                    if (this.lanes.has(lane)) {
                        this.send({ type: 'reply', lane, reply: { id: message.id, ok: true, result: { passes: [] } } });
                    }
                });
                return;
            }
            case 'end':
                if (this.lanes.delete(request.lane)) {
                    void Promise.resolve().then(() => this.send({ type: 'exit', lane: request.lane, code: 1 }));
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

describe('OCR engine utility process', () => {
    const children: FakeUtilityChild[] = [];
    const workerData = { engineDir: '/app/wasm', tessdataDir: '/models' };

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
        onTestFinished(() => rm(dir, { recursive: true, force: true }));
        await writeFile(join(dir, 'eng.traineddata'), '');
        await truncate(join(dir, 'eng.traineddata'), 40 * MIB);
        return dir;
    }

    function runPage(pool: ReturnType<typeof createOcrEnginePool>, signal = new AbortController().signal) {
        return pool.run({ image: new Uint8Array([0]), passes: enginePasses('eng') }, signal);
    }

    it('fails the pages in flight when the utility process dies, frees their memory, and restarts it for the next page', async () => {
        const host = createHost();
        const broker = new JobBroker(POOL_CAPACITY);
        const pool = createOcrEnginePool({ size: () => 2, tessdataDir: await createModels(), startLane: () => host.startLane(), broker });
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
                expect((error as Error).cause).toMatchObject({ exitCode: 134, pid: children[0]!.pid, code: 'OCR_ENGINE_HOST_EXITED' });
            }
            expect(broker.getSnapshot()).toMatchObject({ active: 0, queued: 0, used: { cpuTokens: 0, estimatedResidentBytes: 0 } });

            reply.resolve();
            boundary.replyGate = undefined;
            await expect(runPage(pool)).resolves.toEqual({ passes: [] });
            expect(children).toHaveLength(2);
        } finally {
            pool.terminate();
            host.shutdown();
        }
    });

    async function createPagePool(host: ReturnType<typeof createHost>, broker = new JobBroker(POOL_CAPACITY)) {
        return {
            broker,
            pool: createOcrEnginePool({ size: () => 2, tessdataDir: await createModels(), startLane: () => host.startLane(), broker }),
        };
    }

    it('fails and ends only the lane whose message main cannot read', async () => {
        const host = createHost();
        const { pool } = await createPagePool(host);
        try {
            const reply = Promise.withResolvers<void>();
            boundary.replyGate = reply.promise;
            const broken = runPage(pool);
            const other = runPage(pool);
            await vi.waitFor(() => expect(children[0]?.requests.filter((request) => request.type === 'run')).toHaveLength(2));

            children[0]!.emit('message', { type: 'reply', lane: 0, reply: { id: 0, ok: true, result: { passes: 'not passes' } } });

            await expect(broken).rejects.toThrow('The OCR engine returned an invalid result');
            expect(children[0]!.requests).toContainEqual({ type: 'end', lane: 0 });
            expect(children[0]!.killed).toBe(false);
            reply.resolve();
            await expect(other).resolves.toEqual({ passes: [] });
        } finally {
            pool.terminate();
            host.shutdown();
        }
    });
});
