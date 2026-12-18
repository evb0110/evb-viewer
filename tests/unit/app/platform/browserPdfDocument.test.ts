import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { BrowserDocumentStore } from '@app/platform/browser/browserDocumentRepository';
import { createFileSystemFileHandle, MemoryStorage } from '@tests/unit/app/platform/browserPlatformTestDoubles';
import type { TPdfViewerQuery } from '@contracts/pdfViewerData';

const browserDocumentStoreMock = vi.hoisted(() => ({
    readableRevision: vi.fn(),
    assertDocumentRevisionCurrent: vi.fn(),
}));

const engineRun = vi.hoisted(() => vi.fn());

vi.mock('@app/platform/browserDocumentStore', () => ({
    BROWSER_DOCUMENT_CHUNK_SIZE: 1024 * 1024,
    browserDocumentStore: browserDocumentStoreMock,
}));

vi.mock('@app/platform/browser-api/runBrowserEngine', () => ({
    runBrowserEngine: engineRun,
}));

function viewerResult(data: unknown) {
    return {
        output: null,
        report: { pageCount: 0, bytes: 0, data, appended: false },
    };
}

class NoWholeReadBlob extends Blob {
    public wholeReads = 0;

    public override arrayBuffer(): Promise<ArrayBuffer> {
        this.wholeReads += 1;
        return Promise.reject(new Error('An immutable large Blob must never be read whole'));
    }
}

describe('browserPdfDocument (loadBrowserPdfDocument)', () => {
    beforeEach(() => {
        vi.resetModules();
        browserDocumentStoreMock.readableRevision.mockReset();
        browserDocumentStoreMock.assertDocumentRevisionCurrent.mockReset();
        engineRun.mockReset();

        browserDocumentStoreMock.readableRevision.mockResolvedValue({
            blob: new Blob([new Uint8Array(3 * 1024 * 1024)]),
            token: 'drt1:browser:test:1',
            byteRevision: 1,
            instance: Symbol('default-instance'),
        });
        browserDocumentStoreMock.assertDocumentRevisionCurrent.mockResolvedValue(undefined);
        engineRun.mockImplementation(async (job: { kind: string; options?: { operation?: string; payload?: TPdfViewerQuery } }) => {
            const query = job.options?.payload;
            if (job.kind === 'pdf-operation' && job.options?.operation === 'readViewerData') {
                if (query?.kind === 'document') {
                    return viewerResult({ kind: 'document', pageCount: 2, hasLabels: false, hasDestinations: false });
                }
                if (query?.kind === 'page') {
                    return viewerResult({
                        kind: 'page',
                        pageNumber: query.pageNumber,
                        ref: { num: query.pageNumber, gen: 0 },
                        view: [0, 0, 612, 792],
                        rotation: 0,
                        userUnit: 1,
                        hasAnnotations: false,
                        hasStructure: false,
                    });
                }
            }
            throw new Error(`Unexpected engine job: ${JSON.stringify(job)}`);
        });
    });

    afterEach(() => {
        vi.unstubAllGlobals();
    });

    it('aborts the document and notifies onRangeReadFailure when the stored revision changes', async () => {
        const onRangeReadFailure = vi.fn();
        const { loadBrowserPdfDocument } = await import('@app/platform/browser-api/loadBrowserPdfDocument');
        const document = await loadBrowserPdfDocument('browser://documents/test.pdf', { onRangeReadFailure });

        expect(document.numPages).toBe(2);
        expect(engineRun).toHaveBeenCalledTimes(1);

        const staleError = Object.assign(new Error('Document revision changed'), { code: 'stale-revision' });
        browserDocumentStoreMock.assertDocumentRevisionCurrent.mockRejectedValueOnce(staleError);

        await expect(document.getPage(1)).rejects.toBe(staleError);
        expect(onRangeReadFailure).toHaveBeenCalledTimes(1);
        expect(onRangeReadFailure).toHaveBeenCalledWith(staleError);
        expect(document.destroyed).toBe(true);
        expect(engineRun).toHaveBeenCalledTimes(1);
    });

    // A working copy reads the file it opened as one snapshot, so a same-size, same-time replacement of the
    // file never mixes into the bytes the viewer reads; Save finds the change.
    it('keeps reading the bytes it opened after a same-size, same-time replacement of the file', async () => {
        vi.stubGlobal('window', { localStorage: new MemoryStorage() });
        vi.stubGlobal('document', { cookie: '' });
        const bytes = new Uint8Array(3 * 1024 * 1024);
        let currentFile = new File([bytes], 'physical.pdf', { lastModified: 11 });
        const handle = createFileSystemFileHandle({
            name: currentFile.name,
            getFile: async () => currentFile,
        });
        const store = new BrowserDocumentStore();
        const source = await store.registerFile(currentFile, { saveHandle: handle });
        const ref = await store.cloneAsWorkingCopy(source);

        browserDocumentStoreMock.readableRevision.mockImplementation((path: string, expected?: { token?: string }) =>
            store.readableRevision(path, expected as never),
        );
        browserDocumentStoreMock.assertDocumentRevisionCurrent.mockImplementation(
            (path: string, token: string, options?: Record<string, unknown>) =>
                store.assertDocumentRevisionCurrent(path, token as never, options as never),
        );

        let deliveredTailByte: number | undefined;
        engineRun.mockImplementation(async (job: { options?: { payload?: TPdfViewerQuery } }, inputs: readonly Blob[]) => {
            if (job.options?.payload?.kind === 'document') {
                return viewerResult({ kind: 'document', pageCount: 1, hasLabels: false, hasDestinations: false });
            }
            const tail = new Uint8Array(await inputs[0]!.slice(2 * 1024 * 1024, 3 * 1024 * 1024).arrayBuffer());
            deliveredTailByte = tail.at(-1);
            return viewerResult({
                kind: 'page',
                pageNumber: 1,
                ref: { num: 1, gen: 0 },
                view: [0, 0, 200, 300],
                rotation: 0,
                userUnit: 1,
                hasAnnotations: false,
                hasStructure: false,
            });
        });

        const { loadBrowserPdfDocument } = await import('@app/platform/browser-api/loadBrowserPdfDocument');
        const document = await loadBrowserPdfDocument(ref, { onRangeReadFailure: vi.fn() });
        bytes[bytes.length - 1] = 9;
        currentFile = new File([bytes], currentFile.name, { lastModified: 11 });

        await document.getPage(1);
        expect(deliveredTailByte).toBe(0);
    });

    it('destroys the document without unhandled rejection when a post-open revision check fails', async () => {
        const unhandled: unknown[] = [];
        const onUnhandled = (reason: unknown) => {
            unhandled.push(reason);
        };
        process.on('unhandledRejection', onUnhandled);
        try {
            const onRangeReadFailure = vi.fn();
            const { loadBrowserPdfDocument } = await import('@app/platform/browser-api/loadBrowserPdfDocument');
            const document = await loadBrowserPdfDocument('browser://documents/post-open-failure.pdf', { onRangeReadFailure });

            const staleError = new Error('Revision changed after open');
            browserDocumentStoreMock.assertDocumentRevisionCurrent.mockRejectedValue(staleError);

            await expect(document.getPage(1)).rejects.toThrow('Revision changed after open');
            expect(document.destroyed).toBe(true);
            expect(onRangeReadFailure).toHaveBeenCalledTimes(1);
            await expect(document.getPage(2)).rejects.toThrow('Revision changed after open');
            await new Promise<void>((resolve) => setImmediate(resolve));
            expect(unhandled).toEqual([]);
        } finally {
            process.off('unhandledRejection', onUnhandled);
        }
    });

    it('rejects a 0-byte document cleanly without whole reads', async () => {
        engineRun.mockRejectedValueOnce(Object.assign(new Error('empty PDF'), { code: 'invalid-request' }));
        const emptyBlob = new NoWholeReadBlob([new Uint8Array(0)]);
        const { loadBrowserPdfDocument } = await import('@app/platform/browser-api/loadBrowserPdfDocument');

        await expect(loadBrowserPdfDocument(emptyBlob)).rejects.toThrow('empty PDF');
        expect(emptyBlob.wholeReads).toBe(0);
    });

    it('passes an immutable large Blob by reference without whole reads', async () => {
        const source = new NoWholeReadBlob([new Uint8Array(1024)]);
        engineRun.mockImplementation(async (job: { options?: { payload?: TPdfViewerQuery } }, inputs: readonly Blob[]) => {
            expect(inputs[0]).toBe(source);
            const query = job.options?.payload;
            if (query?.kind === 'document') {
                return viewerResult({ kind: 'document', pageCount: 2, hasLabels: false, hasDestinations: false });
            }
            if (query?.kind === 'page' && query.pageNumber === 2) {
                return viewerResult({
                    kind: 'page',
                    pageNumber: 2,
                    ref: { num: 2, gen: 0 },
                    view: [0, 0, 400, 500],
                    rotation: 0,
                    userUnit: 1,
                    hasAnnotations: false,
                    hasStructure: false,
                });
            }
            throw new Error(`Unexpected query: ${JSON.stringify(query)}`);
        });

        const { loadBrowserPdfDocument } = await import('@app/platform/browser-api/loadBrowserPdfDocument');
        const document = await loadBrowserPdfDocument(source);
        try {
            expect(document.numPages).toBe(2);
            const page = await document.getPage(2);
            expect(page.getViewport({ scale: 1 })).toMatchObject({ width: 400, height: 500 });
            expect(source.wholeReads).toBe(0);
        } finally {
            await document.loadingTask.destroy();
        }
        expect(document.destroyed).toBe(true);
    });

    it('refreshes a stale revision-pinned Blob once on NotReadableError while keeping strict revision checks', async () => {
        const size = 3 * 1024 * 1024;
        const freshBytes = new Uint8Array(size).fill(42);
        const instance = Symbol('rev-instance');
        const token = 'drt1:browser:refresh-range:1';
        const staleBlob = new Blob([new Uint8Array(size)]);
        const freshBlob = new Blob([freshBytes]);

        browserDocumentStoreMock.readableRevision
            .mockResolvedValueOnce({ blob: staleBlob, token, byteRevision: 1, instance })
            .mockResolvedValueOnce({ blob: freshBlob, token, byteRevision: 1, instance });
        browserDocumentStoreMock.assertDocumentRevisionCurrent.mockResolvedValue(undefined);

        let deliveredFromRefresh: number | undefined;
        engineRun.mockImplementation(async (job: { options?: { payload?: TPdfViewerQuery } }, inputs: readonly Blob[]) => {
            if (job.options?.payload?.kind === 'document') {
                return viewerResult({ kind: 'document', pageCount: 1, hasLabels: false, hasDestinations: false });
            }
            if (inputs[0] === staleBlob) {
                throw new DOMException('The requested file could not be read.', 'NotReadableError');
            }
            const chunk = new Uint8Array(await inputs[0]!.slice(1024 * 1024, 1024 * 1024 + 32).arrayBuffer());
            deliveredFromRefresh = chunk[0];
            return viewerResult({
                kind: 'page',
                pageNumber: 1,
                ref: { num: 1, gen: 0 },
                view: [0, 0, 300, 400],
                rotation: 0,
                userUnit: 1,
                hasAnnotations: false,
                hasStructure: false,
            });
        });

        const { loadBrowserPdfDocument } = await import('@app/platform/browser-api/loadBrowserPdfDocument');
        const document = await loadBrowserPdfDocument('browser://documents/refresh-range.pdf');
        const page = await document.getPage(1);

        expect(page.pageNumber).toBe(1);
        expect(deliveredFromRefresh).toBe(42);
        expect(browserDocumentStoreMock.readableRevision).toHaveBeenCalledTimes(2);
        expect(browserDocumentStoreMock.readableRevision).toHaveBeenLastCalledWith('browser://documents/refresh-range.pdf', { token });
        expect(browserDocumentStoreMock.assertDocumentRevisionCurrent).toHaveBeenCalledWith(
            'browser://documents/refresh-range.pdf',
            token,
            {
                strict: true,
                expectedInstance: instance,
                expectedByteRevision: 1,
            },
        );

        // Non-NotReadableError read failures propagate without refreshing the Blob.
        engineRun.mockRejectedValueOnce(new Error('Corrupt page stream'));
        await expect(document.getPage(1).then((p) => p.getTextContent())).rejects.toThrow('Corrupt page stream');
        expect(browserDocumentStoreMock.readableRevision).toHaveBeenCalledTimes(2);
    });

    it('aborts pending loadBrowserPdfDocument and propagates cancellation to the engine request', async () => {
        let engineSignal: AbortSignal | undefined;
        engineRun.mockImplementationOnce((_job: unknown, _inputs: unknown, options?: { signal?: AbortSignal }) => {
            engineSignal = options?.signal;
            return new Promise<never>(() => undefined);
        });
        const { loadBrowserPdfDocument } = await import('@app/platform/browser-api/loadBrowserPdfDocument');
        const controller = new AbortController();
        const pending = loadBrowserPdfDocument(new Blob(['%PDF-1.7']), { signal: controller.signal });

        await vi.waitFor(() => expect(engineRun).toHaveBeenCalledTimes(1));
        expect(engineSignal?.aborted).toBe(false);

        controller.abort(new DOMException('OCR was canceled', 'AbortError'));

        await expect(pending).rejects.toThrow('OCR was canceled');
        expect(engineSignal?.aborted).toBe(true);
    });
});
