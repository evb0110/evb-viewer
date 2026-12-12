import { readFile } from 'node:fs/promises';
import { join } from 'node:path';
import { PDFDocument } from 'pdf-lib';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { BrowserDocumentStore } from '@app/platform/browser/browserDocumentRepository';
import { createFileSystemFileHandle, MemoryStorage } from '@tests/unit/app/platform/browserPlatformTestDoubles';
import type { TPdfViewerQuery } from '@contracts/pdfViewerData';

const NativeWebAssembly = WebAssembly;

const browserDocumentStoreMock = vi.hoisted(() => ({
    readableRevision: vi.fn(),
    assertDocumentRevisionCurrent: vi.fn(),
}));

const pageOpsWorkerMock = vi.hoisted(() => ({
    run: vi.fn(),
}));

vi.mock('@app/platform/browserDocumentStore', () => ({
    BROWSER_DOCUMENT_CHUNK_SIZE: 1024 * 1024,
    browserDocumentStore: browserDocumentStoreMock,
}));

vi.mock('@app/platform/browser-api/browserPageOpsWorkerClient', () => ({
    runBrowserPageOpsWorkerRequest: pageOpsWorkerMock.run,
}));

function toArrayBuffer(data: Uint8Array): ArrayBuffer {
    const copy = new ArrayBuffer(data.byteLength);
    new Uint8Array(copy).set(data);
    return copy;
}

class RangeBlob extends Blob {
    public readonly log: { slices: Array<{ start: number; end: number }>; wholeReads: number };
    private readonly length: number;
    private readonly readAt: (start: number, end: number) => Uint8Array;
    private readonly offset: number;

    public constructor(
        length: number,
        readAt: (start: number, end: number) => Uint8Array,
        log: { slices: Array<{ start: number; end: number }>; wholeReads: number } = { slices: [], wholeReads: 0 },
        offset = 0,
    ) {
        super([]);
        this.length = length;
        this.readAt = readAt;
        this.log = log;
        this.offset = offset;
    }

    public override get size() {
        return this.length;
    }

    public override slice(start = 0, end = this.length) {
        const from = Math.max(0, Math.min(this.length, start));
        const to = Math.max(from, Math.min(this.length, end));
        this.log.slices.push({ start: this.offset + from, end: this.offset + to });
        return new RangeBlob(to - from, this.readAt, this.log, this.offset + from);
    }

    public read(): ArrayBuffer {
        return toArrayBuffer(this.readAt(this.offset, this.offset + this.length));
    }

    public override arrayBuffer(): Promise<ArrayBuffer> {
        this.log.wholeReads += 1;
        return Promise.reject(new Error('An immutable large Blob must never be read whole'));
    }
}

function createRangeBlob(bytes: Uint8Array) {
    return new RangeBlob(bytes.byteLength, (start, end) => bytes.slice(start, end));
}

async function stubRealPageOpsWasmWorker() {
    vi.stubGlobal('location', { href: 'https://viewer.test/workspace' });
    vi.stubGlobal('WebAssembly', NativeWebAssembly);
    const wasmBytes = await readFile(join(process.cwd(), 'public/wasm/evb-pdf-page-ops.wasm'));
    vi.stubGlobal(
        'fetch',
        vi.fn(async () => new Response(toArrayBuffer(wasmBytes))),
    );
    vi.stubGlobal(
        'FileReaderSync',
        class {
            public readAsArrayBuffer(blob: Blob) {
                if (!(blob instanceof RangeBlob)) {
                    throw new TypeError('Expected a RangeBlob slice');
                }
                return blob.read();
            }
        },
    );
    const { tryRunBrowserPageOpsWithWasm } = await import('@app/platform/browser-api/tryRunBrowserPageOpsWithWasm');
    pageOpsWorkerMock.run.mockImplementation(
        async (type: 'readViewerData' | 'decodePageImage', payload: { source: Blob; query?: TPdfViewerQuery; request?: unknown }) => {
            if (type === 'readViewerData') {
                return tryRunBrowserPageOpsWithWasm('readViewerData', { source: payload.source, query: payload.query! });
            }
            return tryRunBrowserPageOpsWithWasm('decodePageImage', { source: payload.source, request: payload.request as never });
        },
    );
}

describe('browserPdfDocument (loadBrowserPdfDocument)', () => {
    beforeEach(() => {
        vi.resetModules();
        browserDocumentStoreMock.readableRevision.mockReset();
        browserDocumentStoreMock.assertDocumentRevisionCurrent.mockReset();
        pageOpsWorkerMock.run.mockReset();

        browserDocumentStoreMock.readableRevision.mockResolvedValue({
            blob: new Blob([new Uint8Array(3 * 1024 * 1024)]),
            token: 'drt1:browser:test:1',
            byteRevision: 1,
            instance: Symbol('default-instance'),
        });
        browserDocumentStoreMock.assertDocumentRevisionCurrent.mockResolvedValue(undefined);
        pageOpsWorkerMock.run.mockImplementation(async (_type: string, payload: { query?: TPdfViewerQuery }) => {
            if (payload.query?.kind === 'document') {
                return { kind: 'document', pageCount: 2, hasLabels: false, hasDestinations: false };
            }
            if (payload.query?.kind === 'page') {
                return {
                    kind: 'page',
                    pageNumber: payload.query.pageNumber,
                    ref: { num: payload.query.pageNumber, gen: 0 },
                    view: [0, 0, 612, 792],
                    rotation: 0,
                    userUnit: 1,
                    hasAnnotations: false,
                    hasStructure: false,
                };
            }
            throw new Error(`Unexpected worker query: ${JSON.stringify(payload)}`);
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
        expect(pageOpsWorkerMock.run).toHaveBeenCalledTimes(1);

        const staleError = Object.assign(new Error('Document revision changed'), { code: 'stale-revision' });
        browserDocumentStoreMock.assertDocumentRevisionCurrent.mockRejectedValueOnce(staleError);

        await expect(document.getPage(1)).rejects.toBe(staleError);
        expect(onRangeReadFailure).toHaveBeenCalledTimes(1);
        expect(onRangeReadFailure).toHaveBeenCalledWith(staleError);
        expect(document.destroyed).toBe(true);
        expect(pageOpsWorkerMock.run).toHaveBeenCalledTimes(1);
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
        pageOpsWorkerMock.run.mockImplementation(async (_type: string, payload: { source: Blob; query?: TPdfViewerQuery }) => {
            if (payload.query?.kind === 'document') {
                return { kind: 'document', pageCount: 1, hasLabels: false, hasDestinations: false };
            }
            const tail = new Uint8Array(await payload.source.slice(2 * 1024 * 1024, 3 * 1024 * 1024).arrayBuffer());
            deliveredTailByte = tail.at(-1);
            return {
                kind: 'page',
                pageNumber: 1,
                ref: { num: 1, gen: 0 },
                view: [0, 0, 200, 300],
                rotation: 0,
                userUnit: 1,
                hasAnnotations: false,
                hasStructure: false,
            };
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

    it('rejects a 0-byte document cleanly without whole reads through real WASM', async () => {
        await stubRealPageOpsWasmWorker();
        const emptyBlob = createRangeBlob(new Uint8Array(0));
        const { loadBrowserPdfDocument } = await import('@app/platform/browser-api/loadBrowserPdfDocument');

        await expect(loadBrowserPdfDocument(emptyBlob)).rejects.toThrow();
        expect(emptyBlob.log.wholeReads).toBe(0);
    });

    it('reads an immutable large Blob by range without whole reads through real WASM', async () => {
        await stubRealPageOpsWasmWorker();
        const pdf = await PDFDocument.create();
        pdf.addPage([200, 300]);
        pdf.addPage([400, 500]);
        const source = createRangeBlob(new Uint8Array(await pdf.save()));
        const { loadBrowserPdfDocument } = await import('@app/platform/browser-api/loadBrowserPdfDocument');

        const document = await loadBrowserPdfDocument(source);
        try {
            expect(document.numPages).toBe(2);
            const page = await document.getPage(2);
            expect(page.getViewport({ scale: 1 })).toMatchObject({ width: 400, height: 500 });
            expect(source.log.wholeReads).toBe(0);
            expect(source.log.slices.length).toBeGreaterThan(0);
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
        pageOpsWorkerMock.run.mockImplementation(async (_type: string, payload: { source: Blob; query?: TPdfViewerQuery }) => {
            if (payload.query?.kind === 'document') {
                return { kind: 'document', pageCount: 1, hasLabels: false, hasDestinations: false };
            }
            if (payload.source === staleBlob) {
                throw new DOMException('The requested file could not be read.', 'NotReadableError');
            }
            const chunk = new Uint8Array(await payload.source.slice(1024 * 1024, 1024 * 1024 + 32).arrayBuffer());
            deliveredFromRefresh = chunk[0];
            return {
                kind: 'page',
                pageNumber: 1,
                ref: { num: 1, gen: 0 },
                view: [0, 0, 300, 400],
                rotation: 0,
                userUnit: 1,
                hasAnnotations: false,
                hasStructure: false,
            };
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
        pageOpsWorkerMock.run.mockRejectedValueOnce(new Error('Corrupt page stream'));
        await expect(document.getPage(1).then((p) => p.getTextContent())).rejects.toThrow('Corrupt page stream');
        expect(browserDocumentStoreMock.readableRevision).toHaveBeenCalledTimes(2);
    });

    it('aborts pending loadBrowserPdfDocument and propagates cancellation to the worker request', async () => {
        let workerSignal: AbortSignal | undefined;
        pageOpsWorkerMock.run.mockImplementationOnce(
            (_type: string, _payload: unknown, options?: { requireWorker?: boolean; signal?: AbortSignal }) => {
                workerSignal = options?.signal;
                return new Promise<never>(() => undefined);
            },
        );
        const { loadBrowserPdfDocument } = await import('@app/platform/browser-api/loadBrowserPdfDocument');
        const controller = new AbortController();
        const pending = loadBrowserPdfDocument(new Blob(['%PDF-1.7']), { signal: controller.signal });

        await vi.waitFor(() => expect(pageOpsWorkerMock.run).toHaveBeenCalledTimes(1));
        expect(workerSignal?.aborted).toBe(false);

        controller.abort(new DOMException('OCR was canceled', 'AbortError'));

        await expect(pending).rejects.toThrow('OCR was canceled');
        expect(workerSignal?.aborted).toBe(true);
    });
});
