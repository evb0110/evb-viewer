import { EventEmitter } from 'node:events';
import { mkdtemp, rm, stat, writeFile } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import {
    cleanupWorkingCopy,
    commitDocumentMutation,
    documentRevisionToken,
    openDocumentFromFile,
    rewriteOpenDocument,
    setDocumentStoreRootForTests,
} from '@electron/file-access/documentStore';
import { mainJobBroker } from '@electron/resources/jobBroker';
import { readingViewSourceOf } from '@electron/recentReadingViews';
import { PdfPageOpsNativeError } from '@node-runtime/pdfPageOpsHost';
import type * as TAppTempDir from '@electron/utils/appTempDir';
import type * as TRecentReadingViews from '@electron/recentReadingViews';

const mocks = vi.hoisted(() => ({
    appTempDir: '',
    readPdfNativePageGeometry: vi.fn(),
    validatePdfFileForOpening: vi.fn(),
    recentFiles: [] as Array<{ originalPath: string; fileName: string; timestamp: number; fileSize: number }>,
    recentReadingView: null as unknown,
}));

vi.mock('electron', () => ({
    app: { getPath: () => mocks.appTempDir },
    webContents: { fromId: () => undefined },
}));
vi.mock('@electron/utils/appTempDir', async (importOriginal) => ({
    ...(await importOriginal<typeof TAppTempDir>()),
    getAppTempDir: () => mocks.appTempDir,
}));
vi.mock('@electron/features/page-ops/public/nativePageOpsPath', () => ({
    resolveNativePageOpsPath: () => '/tools/evb-pdf-page-ops',
    readNativePdfCatalogPart: vi.fn(),
}));
vi.mock('@electron/pdf/pdfPageSizes', () => ({
    readPdfNativePageGeometry: (...args: unknown[]) => mocks.readPdfNativePageGeometry(...args),
}));
vi.mock('@electron/features/documents/main/pdfConformance', () => ({
    analyzePdfConformanceFile: vi.fn(),
    validatePdfFile: vi.fn(),
    validatePdfFileForOpening: (...args: unknown[]) => mocks.validatePdfFileForOpening(...args),
    validatePdfFileForSave: vi.fn(),
}));
vi.mock('@electron/features/documents/main/documentFilePathResolution', () => ({
    resolveExistingReadablePdfPath: async (filePath: unknown) => String(filePath),
}));
vi.mock('@electron/recentFiles', () => ({
    getRecentFiles: async () => mocks.recentFiles,
}));
vi.mock('@electron/recentReadingViews', async (importOriginal) => ({
    ...(await importOriginal<typeof TRecentReadingViews>()),
    readRecentReadingViewOf: async () => mocks.recentReadingView,
}));
vi.mock('@electron/file-access/openPathCapabilities', () => ({
    allowOpenPath: (filePath: string) => filePath,
}));

const {
    adoptPreflightOpeningGeometry,
    getOrStartOpeningPageGeometry,
    resetOpeningPageGeometryOwnerForTests,
    startOpeningPageGeometry,
    waitForOpeningPageGeometrySettledForTests,
} = await import('@electron/features/documents/main/openingPageGeometryOwner');
const { handlePdfNativePageSizes, handlePdfOpeningGeometry } = await import('@electron/features/documents/main/nativePdfMetadata');
const { handleValidatePdfPath } = await import('@electron/features/documents/main/documentPdfValidationHandlers');

const SAMPLE_PAGES = [
    {
        pageNumber: 1,
        xPoints: 0,
        yPoints: 0,
        widthPoints: 612,
        heightPoints: 792,
        rotation: 0,
        userUnit: 1,
    },
    {
        pageNumber: 2,
        xPoints: 0,
        yPoints: 0,
        widthPoints: 842,
        heightPoints: 595,
        rotation: 90,
        userUnit: 1.5,
    },
];

function createMockSender(id: number) {
    const emitter = new EventEmitter();
    let destroyed = false;
    return Object.assign(emitter, {
        id,
        isDestroyed: () => destroyed,
        destroy() {
            destroyed = true;
            emitter.emit('destroyed');
        },
        navigateMainFrame() {
            emitter.emit('did-start-navigation', {}, 'https://viewer.test/next', false, true);
        },
    });
}

describe('single revision-bound opening geometry owner', () => {
    let directory = '';
    let originalPath = '';

    beforeEach(async () => {
        vi.clearAllMocks();
        await resetOpeningPageGeometryOwnerForTests();
        directory = await mkdtemp(join(tmpdir(), 'evb-opening-geometry-owner-'));
        mocks.appTempDir = directory;
        mocks.recentFiles = [];
        mocks.recentReadingView = null;
        await setDocumentStoreRootForTests(join(directory, 'store'));
        originalPath = join(directory, 'book.pdf');
        await writeFile(originalPath, '%PDF-1.7\n1 0 obj\n<<>>\nendobj\n%%EOF\n');
        mocks.readPdfNativePageGeometry.mockResolvedValue(SAMPLE_PAGES);
        mocks.validatePdfFileForOpening.mockResolvedValue({
            isValid: true,
            tool: 'qpdf',
            errors: [],
            warnings: [],
        });
    });

    afterEach(async () => {
        await resetOpeningPageGeometryOwnerForTests();
        await setDocumentStoreRootForTests(null);
        await rm(directory, { recursive: true, force: true });
    });

    it('shares one geometry walk across Recent reopen preflight, opening validation, and getPdfNativePageSizes with zero qpdf page-count walks', async () => {
        const sender = createMockSender(7);
        const fileStat = await stat(originalPath, { bigint: true });
        const source = readingViewSourceOf(fileStat);
        mocks.recentFiles = [{ originalPath, fileName: 'book.pdf', timestamp: 1, fileSize: source.sourceSize }];
        mocks.recentReadingView = {
            version: 1,
            originalPath,
            ...source,
            pageCount: 2,
            currentPage: 2,
            zoom: 1,
            zoomMode: 'fit-width',
            continuousScroll: true,
            viewMode: 'single',
            viewRotation: 0,
            anchor: null,
        };

        const context = { senderId: 7, sender: sender as unknown as Electron.WebContents };
        const openingShape = await handlePdfOpeningGeometry(context, originalPath);
        expect(openingShape).toMatchObject({
            pageCount: 2,
            pageNumber: 2,
            readingView: mocks.recentReadingView,
        });
        expect(mocks.readPdfNativePageGeometry).toHaveBeenCalledTimes(1);

        const entry = await openDocumentFromFile(originalPath, { ownerWebContentsId: 7 });
        expect(await adoptPreflightOpeningGeometry(entry, originalPath, 7)).toBe(true);

        const validation = await handleValidatePdfPath(context, entry.ref, { purpose: 'opening' });
        expect(validation).toEqual({ isValid: true, tool: 'qpdf', errors: [], warnings: [] });
        expect(mocks.validatePdfFileForOpening).not.toHaveBeenCalled();

        const exact = await handlePdfNativePageSizes(context, entry.ref, {
            mode: 'exact',
            expectedDocumentRevisionToken: documentRevisionToken(entry),
        });
        expect(exact.pageCount).toBe(2);
        expect(exact.pages[1]?.rotation).toBe(90);
        // Only the initial preflight read ran; validation and getPdfNativePageSizes both reused it.
        expect(mocks.readPdfNativePageGeometry).toHaveBeenCalledTimes(1);
        expect(mainJobBroker.getSnapshot()).toMatchObject({ active: 0, queued: 0 });
    });

    it('shares one in-flight job and one covering broker lease across non-blocking >512 MiB start, opening validation, and getPdfNativePageSizes', async () => {
        const sender = createMockSender(9);
        const context = { senderId: 9, sender: sender as unknown as Electron.WebContents };
        const entry = await openDocumentFromFile(originalPath, { ownerWebContentsId: 9 });
        const pending = Promise.withResolvers<typeof SAMPLE_PAGES>();
        let observedActiveLeases = 0;
        let observedBrokerRun: unknown;
        mocks.readPdfNativePageGeometry.mockImplementationOnce((_path: string, opts: { brokerRun?: unknown }) => {
            observedActiveLeases = mainJobBroker.getSnapshot().active;
            observedBrokerRun = opts.brokerRun;
            return pending.promise;
        });

        startOpeningPageGeometry(entry, { sender: context.sender, senderId: 9 });
        await vi.waitFor(() => expect(mocks.readPdfNativePageGeometry).toHaveBeenCalledTimes(1));
        expect(observedActiveLeases).toBe(1);
        expect(observedBrokerRun).toBeDefined();

        const validationPromise = handleValidatePdfPath(context, entry.ref, { purpose: 'opening' });
        const sizesPromise = handlePdfNativePageSizes(context, entry.ref, {
            mode: 'exact',
            expectedDocumentRevisionToken: documentRevisionToken(entry),
        });

        // All three callers share the exact same in-flight native read.
        expect(mocks.readPdfNativePageGeometry).toHaveBeenCalledTimes(1);
        pending.resolve(SAMPLE_PAGES);

        const [validation, sizes] = await Promise.all([validationPromise, sizesPromise]);
        expect(validation).toEqual({ isValid: true, tool: 'qpdf', errors: [], warnings: [] });
        expect(sizes.pageCount).toBe(2);
        expect(mocks.readPdfNativePageGeometry).toHaveBeenCalledTimes(1);
        expect(mocks.validatePdfFileForOpening).not.toHaveBeenCalled();
        expect(entry.openingPageGeometry).toBeUndefined();
        expect(mainJobBroker.getSnapshot()).toMatchObject({ active: 0, queued: 0 });
    });

    it('invalidates cached and in-flight geometry on mutation, repair rewrite, working-copy close, and sender navigation', async () => {
        const sender = createMockSender(12);
        const context = { senderId: 12, sender: sender as unknown as Electron.WebContents };
        const entry = await openDocumentFromFile(originalPath, { ownerWebContentsId: 12 });

        // 1) In-flight job is canceled when a mutation bumps the document revision.
        let mutationAborted = false;
        mocks.readPdfNativePageGeometry.mockImplementationOnce(
            (_path: string, opts: { signal?: AbortSignal }) =>
                new Promise((_resolve, reject) => {
                    opts.signal?.addEventListener(
                        'abort',
                        () => {
                            mutationAborted = true;
                            reject(opts.signal?.reason ?? new Error('aborted'));
                        },
                        { once: true },
                    );
                }),
        );
        startOpeningPageGeometry(entry, { sender: context.sender, senderId: 12 });
        await vi.waitFor(() => expect(mocks.readPdfNativePageGeometry).toHaveBeenCalledTimes(1));

        await commitDocumentMutation(entry, null, { kind: 'rewrite', source: originalPath }, 'native-mutation');
        await waitForOpeningPageGeometrySettledForTests(entry);
        expect(mutationAborted).toBe(true);

        // 2) Preflight geometry is never adopted onto a repaired/decrypted working copy (current !== null).
        const repairedEntry = await openDocumentFromFile(originalPath, { ownerWebContentsId: 12 });
        await rewriteOpenDocument(repairedEntry, async () => undefined, 'open');
        expect(await adoptPreflightOpeningGeometry(repairedEntry, originalPath, 12)).toBe(false);

        // 3) Sender main-frame navigation cancels an in-flight opening geometry job cleanly.
        let navigationAborted = false;
        mocks.readPdfNativePageGeometry.mockImplementationOnce(
            (_path: string, opts: { signal?: AbortSignal }) =>
                new Promise((_resolve, reject) => {
                    opts.signal?.addEventListener(
                        'abort',
                        () => {
                            navigationAborted = true;
                            reject(opts.signal?.reason ?? new Error('aborted'));
                        },
                        { once: true },
                    );
                }),
        );
        startOpeningPageGeometry(repairedEntry, { sender: context.sender, senderId: 12 });
        await vi.waitFor(() => expect(mocks.readPdfNativePageGeometry).toHaveBeenCalledTimes(2));
        sender.navigateMainFrame();
        await waitForOpeningPageGeometrySettledForTests(repairedEntry);
        expect(navigationAborted).toBe(true);

        // 4) Closing a working copy cancels its in-flight opening geometry job before cleanup finishes.
        let closeAborted = false;
        mocks.readPdfNativePageGeometry.mockImplementationOnce(
            (_path: string, opts: { signal?: AbortSignal }) =>
                new Promise((_resolve, reject) => {
                    opts.signal?.addEventListener(
                        'abort',
                        () => {
                            closeAborted = true;
                            reject(opts.signal?.reason ?? new Error('aborted'));
                        },
                        { once: true },
                    );
                }),
        );
        const closingEntry = await openDocumentFromFile(originalPath, { ownerWebContentsId: 12 });
        startOpeningPageGeometry(closingEntry, { senderId: 12 });
        await vi.waitFor(() => expect(mocks.readPdfNativePageGeometry).toHaveBeenCalledTimes(3));
        await expect(cleanupWorkingCopy(closingEntry.ref, 12)).resolves.toBe(true);
        expect(closeAborted).toBe(true);
        expect(mainJobBroker.getSnapshot()).toMatchObject({ active: 0, queued: 0 });
    });

    it('preserves typed no-pages refusal and falls back to qpdf when native opening geometry reports corrupt-xref', async () => {
        const context = { senderId: 15 };
        const entry = await openDocumentFromFile(originalPath, { ownerWebContentsId: 15 });

        mocks.readPdfNativePageGeometry.mockRejectedValueOnce(new PdfPageOpsNativeError('no-pages', 'PDF has no pages'));
        await expect(handleValidatePdfPath(context, entry.ref, { purpose: 'opening' })).rejects.toMatchObject({
            code: 'no-pages',
        });
        expect(mocks.validatePdfFileForOpening).not.toHaveBeenCalled();

        mocks.readPdfNativePageGeometry.mockRejectedValueOnce(new PdfPageOpsNativeError('corrupt-xref', 'Damaged xref'));
        mocks.validatePdfFileForOpening.mockResolvedValueOnce({
            isValid: false,
            tool: 'qpdf',
            errors: ['damaged xref'],
            warnings: [],
        });
        await expect(handleValidatePdfPath(context, entry.ref, { purpose: 'opening' })).resolves.toMatchObject({
            isValid: false,
            errors: ['damaged xref'],
        });
        expect(mocks.validatePdfFileForOpening).toHaveBeenCalledTimes(1);
    });

    it('prevents a stale consumer backing check from canceling a newer revision job', async () => {
        const context = { senderId: 21 };
        const entry = await openDocumentFromFile(originalPath, { ownerWebContentsId: 21 });
        const firstToken = documentRevisionToken(entry);

        // Prime and resolve revision 1 geometry without consuming it.
        await expect(handleValidatePdfPath(context, entry.ref, { purpose: 'opening' })).resolves.toMatchObject({ isValid: true });

        // Start a stale consumer whose backing check pauses before revision advances.
        const backingGate = Promise.withResolvers<void>();
        const backingStarted = Promise.withResolvers<void>();
        const staleConsumer = getOrStartOpeningPageGeometry(entry, {
            resolvedPath: entry.ref,
            expectedRevisionToken: firstToken,
            senderId: 21,
            consume: false,
            originalBackedRead: {
                identity: { size: 0, modifiedAt: 0 },
                read: async () => {
                    backingStarted.resolve();
                    await backingGate.promise;
                    return undefined as never;
                },
            } as never,
        });
        await backingStarted.promise;

        // Advance revision and start a fresh geometry read for revision 2.
        await rewriteOpenDocument(entry, async (staged) => writeFile(staged, Buffer.from('%PDF-1.7\n% rev2\n%%EOF\n')), 'page-ops');
        const secondToken = documentRevisionToken(entry);
        const secondGate = Promise.withResolvers<typeof SAMPLE_PAGES>();
        mocks.readPdfNativePageGeometry.mockImplementationOnce(() => secondGate.promise);
        const newConsumer = getOrStartOpeningPageGeometry(entry, {
            resolvedPath: entry.ref,
            expectedRevisionToken: secondToken,
            senderId: 21,
            consume: true,
        });
        await vi.waitFor(() => expect(mocks.readPdfNativePageGeometry).toHaveBeenCalledTimes(2));

        // Resuming the stale consumer throws STALE_REVISION without aborting the revision-2 job.
        try {
            backingGate.resolve();
            await expect(staleConsumer).rejects.toMatchObject({ code: 'STALE_REVISION' });
        } finally {
            secondGate.resolve(SAMPLE_PAGES);
        }
        await expect(newConsumer).resolves.toMatchObject({ documentRevisionToken: secondToken, pageCount: 2 });
    });

    it('does not let a retained unproven worker exit permanently block a later same-window opening geometry job', async () => {
        const { markUnprovenNativeTermination } = await import('@electron/utils/nativeTerminationProof');
        const entryA = await openDocumentFromFile(originalPath, { ownerWebContentsId: 31 });
        const entryB = await openDocumentFromFile(originalPath, { ownerWebContentsId: 31 });
        const delayedProof = Promise.withResolvers<boolean>();
        const previousCapacity = mainJobBroker.getSnapshot().capacity;
        mainJobBroker.reconfigureCapacity({
            cpuTokens: Math.max(2, previousCapacity.cpuTokens),
            estimatedResidentBytes: Math.max(1024 * 1024 * 1024, previousCapacity.estimatedResidentBytes),
            nativeProcesses: Math.max(2, previousCapacity.nativeProcesses),
            ioWeight: Math.max(4, previousCapacity.ioWeight),
        });

        try {
            // Simulate an unproven native exit retaining the first lease on sender 31.
            mocks.readPdfNativePageGeometry.mockImplementationOnce(async (_path, options) => {
                options.brokerRun?.onTerminationProof(delayedProof.promise);
                throw markUnprovenNativeTermination(new Error('worker hung'), 'unproven exit');
            });
            await expect(
                getOrStartOpeningPageGeometry(entryA, {
                    resolvedPath: entryA.ref,
                    expectedRevisionToken: documentRevisionToken(entryA),
                    senderId: 31,
                    consume: true,
                }),
            ).rejects.toThrow('worker hung');
            expect(mainJobBroker.getSnapshot().active).toBe(1);

            // A second request for the same window still runs when global broker capacity remains.
            await expect(
                getOrStartOpeningPageGeometry(entryB, {
                    resolvedPath: entryB.ref,
                    expectedRevisionToken: documentRevisionToken(entryB),
                    senderId: 31,
                    consume: true,
                }),
            ).resolves.toMatchObject({ pageCount: 2 });
        } finally {
            delayedProof.resolve(true);
            await vi.waitFor(() => expect(mainJobBroker.getSnapshot()).toMatchObject({ active: 0, queued: 0 }));
            mainJobBroker.reconfigureCapacity(previousCapacity);
        }
    });

    it('rejects Recent preflight geometry when the file is replaced with same size and mtime, and emits no unhandled rejection on preflight failure', async () => {
        const { rename, utimes } = await import('node:fs/promises');
        const targetPath = join(directory, 'recent-replaced.pdf');
        const replacementPath = join(directory, 'recent-replacement.pdf');
        const originalBytes = Buffer.from('%PDF-1.7\n% AAA\n%%EOF\n');
        const replacementBytes = Buffer.from('%PDF-1.7\n% BBB\n%%EOF\n');
        const fixedTime = new Date(1_700_000_000_000);
        await writeFile(targetPath, originalBytes);
        await writeFile(replacementPath, replacementBytes);
        await utimes(targetPath, fixedTime, fixedTime);
        await utimes(replacementPath, fixedTime, fixedTime);
        mocks.recentFiles = [
            { originalPath: targetPath, fileName: 'recent-replaced.pdf', timestamp: 1, fileSize: originalBytes.byteLength },
        ];
        mocks.recentReadingView = {
            pageCount: 2,
            currentPage: 2,
            zoom: 1,
            zoomMode: 'fit-width',
            continuousScroll: true,
            viewMode: 'single',
            viewRotation: 0,
            anchor: null,
        };

        // Replace targetPath (new inode, identical size & mtime) while preflight read is in flight.
        mocks.readPdfNativePageGeometry.mockImplementationOnce(async () => {
            await rename(replacementPath, targetPath);
            return SAMPLE_PAGES;
        });
        const sender41 = createMockSender(41) as unknown as Electron.WebContents;
        await expect(handlePdfOpeningGeometry({ senderId: 41, sender: sender41 }, targetPath)).resolves.toBeNull();

        // Failed preflight must not emit an unhandledRejection from shared preflight cleanup.
        const unhandled: unknown[] = [];
        const onUnhandled = (reason: unknown) => {
            unhandled.push(reason);
        };
        process.on('unhandledRejection', onUnhandled);
        try {
            mocks.readPdfNativePageGeometry.mockRejectedValueOnce(new Error('preflight timeout'));
            await expect(handlePdfOpeningGeometry({ senderId: 41, sender: sender41 }, targetPath)).rejects.toThrow('preflight timeout');
            await new Promise((resolve) => setImmediate(resolve));
            expect(unhandled).toEqual([]);
        } finally {
            process.off('unhandledRejection', onUnhandled);
        }

        // In-place edit preserving size and restoring mtime after preflight must NOT be adopted by the later open.
        const inPlacePath = join(directory, 'recent-inplace-edit.pdf');
        const v1Bytes = Buffer.from('%PDF-1.7\n% BOX-V1\n%%EOF\n');
        const v2Bytes = Buffer.from('%PDF-1.7\n% BOX-V2\n%%EOF\n');
        await writeFile(inPlacePath, v1Bytes);
        await utimes(inPlacePath, fixedTime, fixedTime);
        mocks.recentFiles = [
            { originalPath: inPlacePath, fileName: 'recent-inplace-edit.pdf', timestamp: 1, fileSize: v1Bytes.byteLength },
        ];
        mocks.readPdfNativePageGeometry.mockResolvedValueOnce(SAMPLE_PAGES);
        const preflight = await handlePdfOpeningGeometry({ senderId: 41, sender: sender41 }, inPlacePath);
        expect(preflight).not.toBeNull();

        const preflightTime = (await stat(inPlacePath, { bigint: true })).ctimeNs;
        await writeFile(inPlacePath, v2Bytes);
        await utimes(inPlacePath, fixedTime, fixedTime);
        const editedEntry = await openDocumentFromFile(inPlacePath, { ownerWebContentsId: 41 });
        // Model a rewrite in the same filesystem tick, independently of host clock granularity.
        editedEntry.admission!.ctimeNs = preflightTime;
        expect(await adoptPreflightOpeningGeometry(editedEntry, inPlacePath, 41)).toBe(false);

        // In-place edit preserving size and restoring mtime after adoption must still invalidate cached geometry.
        const postAdoptPath = join(directory, 'recent-inplace-after-adopt.pdf');
        await writeFile(postAdoptPath, v1Bytes);
        await utimes(postAdoptPath, fixedTime, fixedTime);
        mocks.recentFiles = [
            { originalPath: postAdoptPath, fileName: 'recent-inplace-after-adopt.pdf', timestamp: 1, fileSize: v1Bytes.byteLength },
        ];
        mocks.readPdfNativePageGeometry.mockResolvedValueOnce(SAMPLE_PAGES);
        expect(await handlePdfOpeningGeometry({ senderId: 41, sender: sender41 }, postAdoptPath)).not.toBeNull();
        const postAdoptEntry = await openDocumentFromFile(postAdoptPath, { ownerWebContentsId: 41 });
        expect(await adoptPreflightOpeningGeometry(postAdoptEntry, postAdoptPath, 41)).toBe(true);

        await writeFile(postAdoptPath, v2Bytes);
        await utimes(postAdoptPath, fixedTime, fixedTime);
        postAdoptEntry.admission!.ctimeNs = (await stat(postAdoptPath, { bigint: true })).ctimeNs;
        await expect(
            getOrStartOpeningPageGeometry(postAdoptEntry, {
                resolvedPath: postAdoptEntry.ref,
                expectedRevisionToken: documentRevisionToken(postAdoptEntry),
                senderId: 41,
                consume: false,
            }),
        ).rejects.toMatchObject({ code: 'SOURCE_BACKING_CHANGED' });
    });
});
