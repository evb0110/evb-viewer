import {beforeEach, describe, expect, it, vi} from 'vitest';
import {BrowserDocumentStore} from '@app/platform/browser/browserDocumentRepository';
import {createFileSystemFileHandle, MemoryStorage} from '@tests/unit/app/platform/browserPlatformTestDoubles';

const pdfjsModule = vi.hoisted(() => {
    class MockPdfDataRangeTransport {
        public onDataRange = vi.fn();
        public abort = vi.fn();
        public requestDataRange: ((begin: number, end: number) => void) | null = null;

        constructor(
            public readonly length: number,
            public readonly initialData: Uint8Array,
        ) {}
    }

    return {
        version: '6.3.311',
        GlobalWorkerOptions: {workerSrc: undefined as string | undefined},
        VerbosityLevel: {ERRORS: 3},
        getDocument: vi.fn(),
        PDFDataRangeTransport: MockPdfDataRangeTransport,
    };
});

const browserDocumentStoreMock = vi.hoisted(() => ({
    getContentSnapshot: vi.fn(),
    readRange: vi.fn(),
}));

vi.mock('pdfjs-dist', () => pdfjsModule);
vi.mock('@app/platform/browserDocumentStore', () => ({
    BROWSER_DOCUMENT_CHUNK_SIZE: 1024 * 1024,
    browserDocumentStore: browserDocumentStoreMock,
}));

describe('browserPdfjsDocumentInit', () => {
    beforeEach(() => {
        vi.resetModules();
        pdfjsModule.getDocument.mockReset();
        pdfjsModule.GlobalWorkerOptions.workerSrc = undefined;
        browserDocumentStoreMock.getContentSnapshot.mockReset();
        browserDocumentStoreMock.readRange.mockReset();
        browserDocumentStoreMock.getContentSnapshot.mockResolvedValue({
            size: 3 * 1024 * 1024,
            contentSignature: 'content-token-1',
        });
        browserDocumentStoreMock.readRange.mockImplementation(
            async (_path: string, _offset: number, length: number) => new Uint8Array(length),
        );
    });

    it('aborts browser range transport when the source signature changes', async () => {
        const onRangeReadFailure = vi.fn();
        const {createPdfjsDocumentInitFromBrowserDocument, getPdfjsLib} =
            await import('@app/platform/browser-api/browserPdfjsDocumentInit');

        const pdfjsLib = await getPdfjsLib();
        const init = await createPdfjsDocumentInitFromBrowserDocument(pdfjsLib, 'browser://documents/test.pdf', {onRangeReadFailure});
        const range = 'range' in init ? init.range : undefined;
        if (!range) {
            throw new Error('Expected a PDF.js range transport for the large browser document');
        }

        browserDocumentStoreMock.getContentSnapshot.mockResolvedValue({
            size: 3 * 1024 * 1024,
            contentSignature: 'content-token-2',
        });
        range.requestDataRange?.(1024 * 1024, 1024 * 1024 + 12);

        await vi.waitFor(() => {
            expect(onRangeReadFailure).toHaveBeenCalledTimes(1);
        });
        expect(range.onDataRange).not.toHaveBeenCalled();
    });

    // A working copy reads the file it opened as one snapshot, so a same-size, same-time replacement of the
    // file never mixes into the bytes the viewer reads; Save finds the change.
    it('keeps reading the bytes it opened after a same-size, same-time replacement of the file', async () => {
        vi.stubGlobal('window', {localStorage: new MemoryStorage()});
        vi.stubGlobal('document', {cookie: ''});
        try {
            const bytes = new Uint8Array(3 * 1024 * 1024);
            let currentFile = new File([bytes], 'physical.pdf', {lastModified: 11});
            const handle = createFileSystemFileHandle({
                name: currentFile.name,
                getFile: async () => currentFile,
            });
            const store = new BrowserDocumentStore();
            const source = await store.registerFile(currentFile, {saveHandle: handle});
            const ref = await store.cloneAsWorkingCopy(source);
            browserDocumentStoreMock.getContentSnapshot.mockImplementation((path: string) => store.getContentSnapshot(path));
            browserDocumentStoreMock.readRange.mockImplementation((path: string, offset: number, length: number) =>
                store.readRange(path, offset, length),
            );
            const {createPdfjsDocumentInitFromBrowserDocument, getPdfjsLib} =
                await import('@app/platform/browser-api/browserPdfjsDocumentInit');
            const init = await createPdfjsDocumentInitFromBrowserDocument(await getPdfjsLib(), ref, {onRangeReadFailure: vi.fn()});
            const range = 'range' in init ? init.range : undefined;
            if (!range) {
                throw new Error('Expected a PDF.js range transport');
            }
            bytes[bytes.length - 1] = 9;
            currentFile = new File([bytes], currentFile.name, {lastModified: 11});
            range.requestDataRange?.(2 * 1024 * 1024, 3 * 1024 * 1024);
            await vi.waitFor(() => expect(range.onDataRange).toHaveBeenCalled());
            const delivered = vi.mocked(range.onDataRange).mock.calls.map(([, chunk]) => chunk as Uint8Array);
            expect(delivered.at(-1)?.at(-1)).toBe(0);
        } finally {
            vi.unstubAllGlobals();
        }
    });

    it('destroys the loading task without unhandled rejection when a post-open range read fails', async () => {
        let capturedRange: {requestDataRange?: (begin: number, end: number) => void} | undefined;
        const destroy = vi.fn(async () => {});
        pdfjsModule.getDocument.mockImplementation((init: {range?: {requestDataRange?: (begin: number, end: number) => void}}) => {
            capturedRange = init.range;
            return {
                promise: Promise.resolve({loadingTask: {destroy}}),
                destroy,
            };
        });
        const unhandled: unknown[] = [];
        const onUnhandled = (reason: unknown) => {
            unhandled.push(reason);
        };
        process.on('unhandledRejection', onUnhandled);
        try {
            const {loadBrowserPdfjsDocument} = await import('@app/platform/browser-api/loadBrowserPdfjsDocument');
            await loadBrowserPdfjsDocument('browser://documents/post-open-failure.pdf');
            expect(capturedRange).toBeDefined();

            browserDocumentStoreMock.getContentSnapshot.mockResolvedValue({
                size: 3 * 1024 * 1024,
                contentSignature: 'content-token-changed',
            });
            capturedRange!.requestDataRange?.(1024 * 1024, 1024 * 1024 + 16);
            await vi.waitFor(() => expect(destroy).toHaveBeenCalledTimes(1));
            await new Promise<void>((resolve) => setImmediate(resolve));
            expect(unhandled).toEqual([]);
        } finally {
            process.off('unhandledRejection', onUnhandled);
        }
    });

    it('handles a 0-byte document consistently on the snapshot fallback path', async () => {
        browserDocumentStoreMock.getContentSnapshot.mockResolvedValue({
            size: 0,
            contentSignature: 'empty-token',
        });
        const {createPdfjsDocumentInitFromBrowserDocument, getPdfjsLib} =
            await import('@app/platform/browser-api/browserPdfjsDocumentInit');

        const init = await createPdfjsDocumentInitFromBrowserDocument(await getPdfjsLib(), 'browser://documents/empty.pdf');
        expect('data' in init && init.data).toEqual(new Uint8Array(0));
        expect(browserDocumentStoreMock.readRange).not.toHaveBeenCalled();
    });

    it('refreshes a stale revision-pinned Blob once on NotReadableError while keeping strict revision checks', async () => {
        const size = 3 * 1024 * 1024;
        const freshBytes = new Uint8Array(size).fill(42);
        const instance = Symbol('rev-instance');
        const token = 'drt1:browser:refresh-range:1';
        let expireMiddleRange = false;
        const staleBlob = {
            size,
            slice: (begin?: number, end?: number) => ({
                arrayBuffer: async () => {
                    if (expireMiddleRange && begin === 1024 * 1024) {
                        throw new DOMException('The requested file could not be read.', 'NotReadableError');
                    }
                    return freshBytes.slice(begin ?? 0, end ?? size).buffer;
                },
            }),
        } as unknown as Blob;
        const freshBlob = new Blob([freshBytes]);

        const readableRevision = vi
            .fn()
            .mockResolvedValueOnce({blob: staleBlob, token, byteRevision: 1, instance})
            .mockResolvedValueOnce({blob: freshBlob, token, byteRevision: 1, instance});
        const assertDocumentRevisionCurrent = vi.fn(async () => undefined);
        Object.assign(browserDocumentStoreMock, {
            readableRevision,
            assertDocumentRevisionCurrent,
        });
        try {
            const {createPdfjsDocumentInitFromBrowserDocument, getPdfjsLib} =
                await import('@app/platform/browser-api/browserPdfjsDocumentInit');
            const init = await createPdfjsDocumentInitFromBrowserDocument(await getPdfjsLib(), 'browser://documents/refresh-range.pdf');
            const range = 'range' in init ? init.range : undefined;
            if (!range) {
                throw new Error('Expected a PDF.js range transport');
            }

            expireMiddleRange = true;
            range.requestDataRange?.(1024 * 1024, 1024 * 1024 + 32);
            await vi.waitFor(() => expect(range.onDataRange).toHaveBeenCalledTimes(1));

            expect(readableRevision).toHaveBeenCalledTimes(2);
            expect(readableRevision).toHaveBeenLastCalledWith('browser://documents/refresh-range.pdf', {token});
            const [, delivered] = vi.mocked(range.onDataRange).mock.calls[0] as [number, Uint8Array, boolean];
            expect(delivered.byteLength).toBe(32);
            expect(delivered[0]).toBe(42);
        } finally {
            delete (browserDocumentStoreMock as Record<string, unknown>).readableRevision;
            delete (browserDocumentStoreMock as Record<string, unknown>).assertDocumentRevisionCurrent;
        }
    });

    it('aborts pending loadBrowserPdfjsDocument and destroys the loading task when canceled', async () => {
        const destroy = vi.fn(async () => undefined);
        const neverSettling = new Promise<never>(() => undefined);
        pdfjsModule.getDocument.mockReturnValueOnce({
            promise: neverSettling,
            destroy,
        });
        const {loadBrowserPdfjsDocument} = await import('@app/platform/browser-api/loadBrowserPdfjsDocument');
        const controller = new AbortController();
        const pending = loadBrowserPdfjsDocument(new Blob(['%PDF-1.7']), {signal: controller.signal});

        await vi.waitFor(() => expect(pdfjsModule.getDocument).toHaveBeenCalledTimes(1));
        controller.abort(new DOMException('OCR was canceled', 'AbortError'));

        await expect(pending).rejects.toThrow('OCR was canceled');
        expect(destroy).toHaveBeenCalledTimes(1);
    });
});
