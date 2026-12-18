import { EventEmitter } from 'node:events';
import { mkdtemp, rm, writeFile } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import type { TDocumentRevisionToken } from '@contracts/documentRevision';
import type { TPdfViewerData, TPdfViewerQuery } from '@contracts/pdfViewerData';
import {
    commitDocumentMutation,
    getWorkingCopyRevision,
    openDocumentFromFile,
    setDocumentStoreRootForTests,
} from '@electron/file-access/documentStore';
import { handlePdfViewerData } from '@electron/features/documents/main/nativePdfMetadata';
import { isAbortError } from '@electron/utils/abort';
import type * as TAppTempDir from '@electron/utils/appTempDir';

const mocks = vi.hoisted(() => ({
    appTempDir: '',
    resolveExistingReadablePdfPath: vi.fn(),
    resolveOriginalBackedReadTransport: vi.fn(),
    actualReadTransport: null as unknown as (...args: unknown[]) => unknown,
    runDesktopEngine: vi.fn(),
}));

vi.mock('electron', () => ({
    app: { getPath: () => mocks.appTempDir },
    webContents: { fromId: () => undefined },
}));

vi.mock('@electron/utils/appTempDir', async (importOriginal) => ({
    ...(await importOriginal<typeof TAppTempDir>()),
    getAppTempDir: () => mocks.appTempDir,
}));

vi.mock('@electron/features/documents/main/documentFilePathResolution', () => ({
    resolveExistingReadablePdfPath: mocks.resolveExistingReadablePdfPath,
}));

vi.mock('@electron/features/documents/main/documentFileReadHandlers', async (importOriginal) => {
    const actual = await importOriginal<Record<string, (...args: unknown[]) => unknown>>();
    mocks.actualReadTransport = actual.resolveDocumentReadTransport!;
    return { ...actual, resolveDocumentReadTransport: (...args: unknown[]) => mocks.resolveOriginalBackedReadTransport(...args) };
});

vi.mock('@electron/engine', () => ({
    runDesktopEngine: mocks.runDesktopEngine,
}));

const SAMPLE_QUERY: TPdfViewerQuery = {
    kind: 'page',
    pageNumber: 2,
};

const SAMPLE_PAGE_DATA: TPdfViewerData = {
    kind: 'page',
    pageNumber: 2,
    ref: { num: 14, gen: 0 },
    view: [0, 0, 612, 792],
    rotation: 0,
    userUnit: 1,
    hasAnnotations: false,
    hasStructure: true,
};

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

describe('handlePdfViewerData', () => {
    let directory = '';
    let originalPath = '';

    beforeEach(async () => {
        vi.clearAllMocks();
        directory = await mkdtemp(join(tmpdir(), 'evb-viewer-data-handler-'));
        mocks.appTempDir = directory;
        await setDocumentStoreRootForTests(join(directory, 'store'));
        originalPath = join(directory, 'original.pdf');
        await writeFile(originalPath, '%PDF-1.7\n%%EOF\n');
        mocks.resolveOriginalBackedReadTransport.mockImplementation(mocks.actualReadTransport);
    });

    afterEach(async () => {
        await setDocumentStoreRootForTests(null);
        await rm(directory, { recursive: true, force: true });
    });

    it('reads viewer data and unsupported outcomes through original-backed transport with revision fencing', async () => {
        const entry = await openDocumentFromFile(originalPath, { ownerWebContentsId: 7 });
        const revision = await getWorkingCopyRevision(entry.ref, 7);
        mocks.resolveExistingReadablePdfPath.mockResolvedValue(entry.ref);
        mocks.runDesktopEngine
            .mockResolvedValueOnce({ output: null, report: { pageCount: 1, bytes: 0, appended: false, data: SAMPLE_PAGE_DATA } })
            .mockResolvedValueOnce({ output: null, report: { pageCount: 1, bytes: 0, appended: false, data: { kind: 'unsupported' } } });

        const first = await handlePdfViewerData({ senderId: 7 }, entry.ref, {
            expectedDocumentRevisionToken: revision.token,
            query: SAMPLE_QUERY,
        });
        expect(first).toEqual(SAMPLE_PAGE_DATA);
        expect(mocks.runDesktopEngine).toHaveBeenCalledWith(
            { kind: 'pdf-operation', options: { operation: 'readViewerData', afterPage: 0, payload: SAMPLE_QUERY } },
            [originalPath],
            expect.objectContaining({ signal: expect.any(AbortSignal) }),
        );

        const second = await handlePdfViewerData({ senderId: 7 }, entry.ref, {
            expectedDocumentRevisionToken: revision.token,
            query: { kind: 'text', pageNumber: 2, options: { includeMarkedContent: true } },
        });
        expect(second).toEqual({ kind: 'unsupported' });
    });

    it('rejects missing revision tokens and invalid queries before touching the document', async () => {
        const entry = await openDocumentFromFile(originalPath, { ownerWebContentsId: 7 });
        const revision = await getWorkingCopyRevision(entry.ref, 7);

        await expect(
            handlePdfViewerData({ senderId: 7 }, entry.ref, {
                expectedDocumentRevisionToken: '' as TDocumentRevisionToken,
                query: SAMPLE_QUERY,
            }),
        ).rejects.toThrow('Document revision token is required');

        const badQueries: unknown[] = [
            null,
            { kind: 'unknown' },
            { kind: 'document', extra: true },
            { kind: 'page', pageNumber: 0 },
            { kind: 'page', pageNumber: 0x1_0000_0000 },
            { kind: 'destination', name: 'x'.repeat(65_536) },
            { kind: 'pageIndex', ref: { num: 0, gen: 0 } },
            { kind: 'pageIndex', ref: { num: 1, gen: 65_536 } },
            { kind: 'text', pageNumber: 1 },
            { kind: 'text', pageNumber: 1, options: { textBox: 'crop' } },
        ];
        for (const badQuery of badQueries) {
            await expect(
                handlePdfViewerData({ senderId: 7 }, entry.ref, {
                    expectedDocumentRevisionToken: revision.token,
                    query: badQuery as TPdfViewerQuery,
                }),
            ).rejects.toThrow(RangeError);
        }

        expect(mocks.resolveExistingReadablePdfPath).not.toHaveBeenCalled();
        expect(mocks.runDesktopEngine).not.toHaveBeenCalled();
    });

    it('fences stale revisions both before and during an in-flight read', async () => {
        const entry = await openDocumentFromFile(originalPath, { ownerWebContentsId: 7 });
        const initialRevision = await getWorkingCopyRevision(entry.ref, 7);
        mocks.resolveExistingReadablePdfPath.mockResolvedValue(entry.ref);

        const updatedRevision = await commitDocumentMutation(entry, null, { kind: 'rewrite', source: originalPath }, 'native-mutation');
        await expect(
            handlePdfViewerData({ senderId: 7 }, entry.ref, {
                expectedDocumentRevisionToken: initialRevision.token,
                query: SAMPLE_QUERY,
            }),
        ).rejects.toMatchObject({ code: 'STALE_REVISION' });
        expect(mocks.runDesktopEngine).not.toHaveBeenCalled();

        const started = Promise.withResolvers<void>();
        const release = Promise.withResolvers<void>();
        mocks.runDesktopEngine.mockImplementationOnce(async () => {
            started.resolve();
            await release.promise;
            return { output: null, report: { pageCount: 1, bytes: 0, appended: false, data: SAMPLE_PAGE_DATA } };
        });

        const pending = handlePdfViewerData({ senderId: 7 }, entry.ref, {
            expectedDocumentRevisionToken: updatedRevision.token,
            query: SAMPLE_QUERY,
        });
        await started.promise;
        await commitDocumentMutation(entry, null, { kind: 'rewrite', source: originalPath }, 'native-mutation');
        release.resolve();

        await expect(pending).rejects.toMatchObject({ code: 'STALE_REVISION' });
    });

    it('propagates original-backed drift errors from the read transport', async () => {
        const entry = await openDocumentFromFile(originalPath, { ownerWebContentsId: 7 });
        const revision = await getWorkingCopyRevision(entry.ref, 7);
        mocks.resolveExistingReadablePdfPath.mockResolvedValue(entry.ref);
        mocks.resolveOriginalBackedReadTransport.mockReturnValue({
            identity: { size: 15, modifiedAt: Date.now() },
            read: async () => {
                throw Object.assign(new Error('The original document changed after it was opened'), { code: 'SOURCE_BACKING_CHANGED' });
            },
        });

        await expect(
            handlePdfViewerData({ senderId: 7 }, entry.ref, {
                expectedDocumentRevisionToken: revision.token,
                query: SAMPLE_QUERY,
            }),
        ).rejects.toMatchObject({ code: 'SOURCE_BACKING_CHANGED' });
        expect(mocks.runDesktopEngine).not.toHaveBeenCalled();
    });

    it('cancels an in-flight read on sender navigation or destruction and rejects immediately for a destroyed sender', async () => {
        const entry = await openDocumentFromFile(originalPath, { ownerWebContentsId: 7 });
        const revision = await getWorkingCopyRevision(entry.ref, 7);
        mocks.resolveExistingReadablePdfPath.mockResolvedValue(entry.ref);

        const sender = createMockSender(7);
        const started = Promise.withResolvers<AbortSignal>();
        mocks.runDesktopEngine.mockImplementationOnce(
            (_job: unknown, _inputs: readonly string[], options: { signal: AbortSignal }) =>
                new Promise((_resolve, reject) => {
                    started.resolve(options.signal);
                    options.signal.addEventListener(
                        'abort',
                        () => reject(options.signal.reason instanceof Error ? options.signal.reason : new Error('aborted')),
                        { once: true },
                    );
                }),
        );

        const pending = handlePdfViewerData({ senderId: 7, sender: sender as unknown as Electron.WebContents }, entry.ref, {
            expectedDocumentRevisionToken: revision.token,
            query: SAMPLE_QUERY,
        });
        const signal = await started.promise;
        expect(signal.aborted).toBe(false);
        sender.navigateMainFrame();
        expect(signal.aborted).toBe(true);

        const error = await pending.catch((caught: unknown) => caught);
        expect(isAbortError(error)).toBe(true);

        sender.destroy();
        mocks.runDesktopEngine.mockClear();
        const destroyedError = await handlePdfViewerData({ senderId: 7, sender: sender as unknown as Electron.WebContents }, entry.ref, {
            expectedDocumentRevisionToken: revision.token,
            query: SAMPLE_QUERY,
        }).catch((caught: unknown) => caught);
        expect(isAbortError(destroyedError)).toBe(true);
        expect(mocks.runDesktopEngine).not.toHaveBeenCalled();
    });
});
