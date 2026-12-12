import { EventEmitter } from 'node:events';
import type * as TJobBrokerModule from '@electron/resources/jobBroker';
import { MAX_DOCUMENT_ALLOCATION_BYTES } from '@contracts/electronApiDocuments';
import { PDF_COMBINE_MATCHED_IMAGE_PAGE_WIDTH_POINTS } from '@contracts/pdfCombineOutputPolicy';
import { beforeEach, describe, expect, it, vi } from 'vitest';

const mocks = vi.hoisted(() => ({
    broker: { current: null as TJobBrokerModule.JobBroker | null },
    readPdfNativePageGeometry: vi.fn(),
    openFileAsDocument: vi.fn(),
    createDocumentFromFile: vi.fn(async (..._args: unknown[]) => ({ ref: '/tmp/working-combined.pdf' })),
    createPdfFileFromInputPaths: vi.fn(async (..._args: unknown[]) => '/tmp/combined.pdf'),
    getWorkingCopyBackingEntry: vi.fn(),
    addRecentInputs: vi.fn(async (..._args: unknown[]) => undefined),
    findKeptOriginal: vi.fn(async (..._args: unknown[]) => undefined),
}));

vi.mock('fs', async (importOriginal) => ({
    ...(await importOriginal<typeof import('fs')>()),
    existsSync: () => true,
}));
vi.mock('fs/promises', () => ({
    stat: vi.fn(async () => ({ size: MAX_DOCUMENT_ALLOCATION_BYTES + 1 })),
}));
vi.mock('@electron/resources/jobBroker', async (importOriginal) => {
    const actual = await importOriginal<typeof TJobBrokerModule>();
    return {
        ...actual,
        mainJobBroker: {
            acquire: (request: TJobBrokerModule.IJobBrokerRequest) => mocks.broker.current!.acquire(request),
            run: <T>(request: TJobBrokerModule.IJobBrokerRequest, work: (context: TJobBrokerModule.IJobBrokerRunContext) => Promise<T>) =>
                mocks.broker.current!.run(request, work),
        },
    };
});
vi.mock('@electron/features/documents/main/documentWorkingCopyHandlers', () => ({
    createDocumentFromFile: (...args: unknown[]) => mocks.createDocumentFromFile(...args),
    openFileAsDocument: (...args: unknown[]) => mocks.openFileAsDocument(...args),
}));
vi.mock('@electron/image/pdfConversion', async (importOriginal) => {
    const actual = await importOriginal<typeof import('@electron/image/pdfConversion')>();
    return {
        ...actual,
        createPdfFileFromInputPaths: (...args: unknown[]) => mocks.createPdfFileFromInputPaths(...args),
    };
});
vi.mock('@electron/utils/managedScratchTemp', () => ({
    usingManagedScratchScope: async <T>(_prefix: string, _root: string, work: (tempDir: string) => Promise<T>) => work('/tmp/scratch'),
}));
vi.mock('@electron/file-access/documentStore', () => ({
    cleanupWorkingCopy: vi.fn(async () => undefined),
    documentRevisionToken: () => 'rev-1',
    getWorkingCopyBackingEntry: (...args: unknown[]) => mocks.getWorkingCopyBackingEntry(...args),
    onDocumentRevisionChanged: vi.fn(() => () => undefined),
    onOpenDocumentClosed: vi.fn(() => () => undefined),
    runWithWorkingCopyReadBacking: (_ref: string, read: (path: string) => Promise<unknown>) => read('/tmp/large-book.pdf'),
    WorkingCopyMaterializationError: class WorkingCopyMaterializationError extends Error {},
}));
vi.mock('@electron/file-access/openPathCapabilities', () => ({
    allowOpenPaths: vi.fn(),
    requireOpenPath: (path: string) => path,
}));
vi.mock('@electron/features/documents/main/addRecentInputs.service', () => ({
    addRecentInputs: (...args: unknown[]) => mocks.addRecentInputs(...args),
}));
vi.mock('@electron/utils/normalizeExistingPath', () => ({
    normalizeExistingPath: (path: string) => path,
}));
vi.mock('@electron/utils/pathValidator', () => ({
    isReservedTempPath: () => false,
}));
vi.mock('@electron/operation-lifecycle/mainOperationLifecycle', () => ({
    registerMainOperation: () => {
        const controller = new AbortController();
        return {
            id: 'op-open-1',
            signal: controller.signal,
            abort: (reason?: string) => controller.abort(new DOMException(reason ?? 'Aborted', 'AbortError')),
            complete: vi.fn(),
        };
    },
}));
vi.mock('@electron/features/scan-cleanup/public/generatedOutputs', () => ({
    isScanCleanupGeneratedOutputPath: () => false,
    touchScanCleanupGeneratedOutput: vi.fn(async () => undefined),
}));
vi.mock('@electron/file-access/keptOriginalNotices', () => ({
    findKeptOriginal: (...args: unknown[]) => mocks.findKeptOriginal(...args),
}));
vi.mock('@electron/features/page-ops/public/nativePageOpsPath', () => ({
    resolveNativePageOpsPath: () => '/tools/evb-pdf-page-ops',
}));
vi.mock('@electron/utils/appTempDir', () => ({
    getAppTempDir: () => '/tmp',
}));
vi.mock('@electron/pdf/pdfPageSizes', () => ({
    readPdfNativePageGeometry: (...args: unknown[]) => mocks.readPdfNativePageGeometry(...args),
}));
vi.mock('@electron/native-tools/runNativeCommand', () => ({
    cancelNativeCommandGroup: vi.fn(),
}));
vi.mock('@electron/utils/createLogger', () => ({
    createLogger: () => ({
        debug: vi.fn(),
        info: vi.fn(),
        warn: vi.fn(),
        error: vi.fn(),
    }),
}));

const { openInputPaths } = await import('@electron/features/documents/main/openInputPaths.service');
const { resetOpeningPageGeometryOwnerForTests, waitForOpeningPageGeometrySettledForTests } =
    await import('@electron/features/documents/main/openingPageGeometryOwner');

function createMockSender(id: number) {
    return Object.assign(new EventEmitter(), {
        id,
        isDestroyed: () => false,
    }) as never;
}

describe('openInputPaths broker admission', () => {
    beforeEach(async () => {
        vi.clearAllMocks();
        await resetOpeningPageGeometryOwnerForTests();
        const {
            JobBroker,
            MAIN_JOB_BROKER_INTERACTIVE_RESERVE,
            MAIN_JOB_BROKER_MAX_INTERACTIVE_JOB_RESOURCES,
            resolveMainJobBrokerCapacity,
        } = await vi.importActual<typeof TJobBrokerModule>('@electron/resources/jobBroker');
        mocks.broker.current = new JobBroker(
            resolveMainJobBrokerCapacity({
                logicalCpus: 2,
                totalRamBytes: 4 * 1024 ** 3,
                safeMode: false,
                detectedTier: 'low',
                performanceMode: 'auto',
                tier: 'low',
            }),
            {
                maxInteractiveJobResources: MAIN_JOB_BROKER_MAX_INTERACTIVE_JOB_RESOURCES,
                interactiveReserve: MAIN_JOB_BROKER_INTERACTIVE_RESERVE,
            },
        );
    });

    it('returns >512 MiB open immediately without blocking on geometry and settles under one low-tier broker lease', async () => {
        const entry = {
            ref: '/tmp/working-large-book.pdf',
            openingPageGeometry: undefined as unknown,
        };
        mocks.openFileAsDocument.mockResolvedValueOnce({
            entry,
            wasEncrypted: false,
        });
        mocks.getWorkingCopyBackingEntry.mockReturnValue(entry);
        const pendingGeometry = Promise.withResolvers<
            Array<{
                pageNumber: number;
                xPoints: number;
                yPoints: number;
                widthPoints: number;
                heightPoints: number;
                rotation: number;
                userUnit: number;
            }>
        >();
        let observedBrokerRun: unknown;
        let observedSignal: AbortSignal | undefined;
        mocks.readPdfNativePageGeometry.mockImplementationOnce((_path: string, opts: { brokerRun?: unknown; signal?: AbortSignal }) => {
            observedBrokerRun = opts.brokerRun;
            observedSignal = opts.signal;
            return pendingGeometry.promise;
        });

        const result = await openInputPaths(['/tmp/large-book.pdf'], { recordRecent: false }, createMockSender(7));

        expect(result).toEqual({
            kind: 'pdf',
            workingPath: '/tmp/working-large-book.pdf',
            originalPath: '/tmp/large-book.pdf',
        });
        // Non-blocking: openInputPaths returned while geometry is still running and NOT canceled.
        await vi.waitFor(() => expect(mocks.readPdfNativePageGeometry).toHaveBeenCalledTimes(1));
        expect(observedSignal?.aborted).toBe(false);
        expect(observedBrokerRun).toBeDefined();
        expect(mocks.broker.current!.getSnapshot()).toMatchObject({
            active: 1,
            queued: 0,
        });

        pendingGeometry.resolve([
            {
                pageNumber: 1,
                xPoints: 0,
                yPoints: 0,
                widthPoints: 612,
                heightPoints: 792,
                rotation: 0,
                userUnit: 1,
            },
        ]);
        await waitForOpeningPageGeometrySettledForTests(entry as never);

        expect(entry.openingPageGeometry).toMatchObject({
            kind: 'exact',
            pageCount: 1,
        });
        expect(mocks.broker.current!.getSnapshot()).toMatchObject({
            active: 0,
            queued: 0,
        });
    });

    it('cancels the in-flight opening geometry job when an unclaimed >512 MiB open fails before returning', async () => {
        const entry = {
            ref: '/tmp/working-aborted-large.pdf',
            openingPageGeometry: undefined as unknown,
        };
        mocks.openFileAsDocument.mockResolvedValueOnce({
            entry,
            wasEncrypted: false,
        });
        mocks.getWorkingCopyBackingEntry.mockReturnValue(entry);
        let capturedSignal: AbortSignal | undefined;
        mocks.readPdfNativePageGeometry.mockImplementationOnce(
            (_path: string, opts: { signal?: AbortSignal }) =>
                new Promise((_resolve, reject) => {
                    capturedSignal = opts.signal;
                    opts.signal?.addEventListener('abort', () => reject(opts.signal?.reason ?? new Error('aborted')), { once: true });
                }),
        );
        mocks.findKeptOriginal.mockRejectedValueOnce(new Error('kept original lookup failed'));

        await expect(openInputPaths(['/tmp/large-book.pdf'], { recordRecent: false }, createMockSender(7))).rejects.toThrow(
            'kept original lookup failed',
        );

        expect(capturedSignal?.aborted).toBe(true);
        expect(mocks.broker.current!.getSnapshot()).toMatchObject({
            active: 0,
            queued: 0,
        });
    });

    it('forwards requiresSaveAsOnFirstSave from openFileAsDocument without marking the document generated', async () => {
        const entry = {
            ref: '/tmp/working-signed-repaired.pdf',
            openingPageGeometry: undefined as unknown,
        };
        mocks.openFileAsDocument.mockResolvedValueOnce({
            entry,
            wasEncrypted: false,
            requiresSaveAsOnFirstSave: true,
        });
        mocks.getWorkingCopyBackingEntry.mockReturnValue(entry);
        mocks.readPdfNativePageGeometry.mockResolvedValueOnce([]);

        const result = await openInputPaths(['/tmp/signed-repaired.pdf'], { recordRecent: false }, createMockSender(7));
        await waitForOpeningPageGeometrySettledForTests(entry as never);

        expect(result).toEqual({
            kind: 'pdf',
            workingPath: '/tmp/working-signed-repaired.pdf',
            originalPath: '/tmp/signed-repaired.pdf',
            requiresSaveAsOnFirstSave: true,
        });
    });

    it('maps matchImagePageWidths to the target width constant only when forceCombine is true', async () => {
        await openInputPaths(['/tmp/a.png', '/tmp/b.png'], { forceCombine: true, matchImagePageWidths: true }, createMockSender(7));

        expect(mocks.createPdfFileFromInputPaths).toHaveBeenCalledWith(
            ['/tmp/a.png', '/tmp/b.png'],
            expect.any(String),
            expect.objectContaining({ imagePageWidthPoints: PDF_COMBINE_MATCHED_IMAGE_PAGE_WIDTH_POINTS }),
        );

        mocks.createPdfFileFromInputPaths.mockClear();
        await openInputPaths(['/tmp/a.png', '/tmp/b.png'], { matchImagePageWidths: true }, createMockSender(7));

        expect(mocks.createPdfFileFromInputPaths).toHaveBeenCalledOnce();
        expect(mocks.createPdfFileFromInputPaths.mock.calls[0]?.[2]).not.toHaveProperty('imagePageWidthPoints');
    });
});
