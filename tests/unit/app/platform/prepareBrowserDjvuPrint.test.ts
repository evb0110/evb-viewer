import {readFile} from 'node:fs/promises';
import {join} from 'node:path';
import {PDFDocument, PDFName, PDFString} from 'pdf-lib';
import {afterEach, beforeEach, describe, expect, it, vi} from 'vitest';
import * as v from 'valibot';
import {requireDocumentRef, type TDocumentRef} from '@contracts/documentRef';
import {
    BROWSER_PAGE_OPS_WORKER_RESULT_SCHEMAS,
    type IBrowserPageOpsWorkerRequestMap,
    type TBrowserPageOpsWorkerRequestType,
} from '@contracts/browserPageOpsWorker';
import type {TJobId} from '@contracts/shared';
import type {TPrintLayoutFileRequest} from '@app/platform/browser/pdfPageEngine';

const NativeWebAssembly = WebAssembly;

/** A Blob a test reads synchronously by slice, as `FileReaderSync` reads a Blob in a worker; it is never read whole. */
const {SyncReadableBlob} = vi.hoisted(() => {
    class SyncReadableBlob extends Blob {
        public constructor(public readonly content: Uint8Array) {
            super([content as BlobPart]);
        }

        public override slice(start = 0, end = this.size) {
            return new SyncReadableBlob(this.content.subarray(start, end));
        }

        public override arrayBuffer(): Promise<ArrayBuffer> {
            throw new Error('Print layout must read its source by range');
        }
    }
    return {SyncReadableBlob};
});
type SyncReadableBlob = InstanceType<typeof SyncReadableBlob>;

/** A store file behind a sync access handle, as the origin private file system gives a worker. */
class StoreFile {
    public bytes = new Uint8Array(0);
    public writes = 0;

    public write(data: Uint8Array, {at}: {at: number}) {
        if (at + data.byteLength > this.bytes.byteLength) {
            const grown = new Uint8Array(at + data.byteLength);
            grown.set(this.bytes);
            this.bytes = grown;
        }
        this.bytes.set(data, at);
        this.writes += 1;
        return data.byteLength;
    }

    public read(into: Uint8Array, {at}: {at: number}) {
        const part = this.bytes.subarray(at, at + into.byteLength);
        into.set(part);
        return part.byteLength;
    }

    public truncate(size: number) {
        this.bytes = this.bytes.slice(0, size);
    }

    public flush() {}
    public close() {}
}

const state = vi.hoisted(() => ({
    opfs: true,
    documents: new Map<string, Uint8Array>(),
    storeFiles: new Map<string, unknown>(),
    nextDocument: 0,
    workerRequests: [] as {type: string; payload: Record<string, unknown>}[],
    post: null as ((request: unknown) => Promise<unknown>) | null,
    convert: vi.fn(),
    create: vi.fn(),
}));

vi.mock('@app/platform/browserDocumentStore', () => {
    const contentOf = (ref: string) => {
        const bytes = state.documents.get(ref);
        if (!bytes) {
            throw new Error(`No document ${ref}`);
        }
        return bytes;
    };
    return {
        browserDocumentStore: {
            async createStoredDocument(fileName: string, data: Uint8Array) {
                await state.create();
                const ref = `browser://documents/${String(state.nextDocument++)}-${fileName}`;
                state.documents.set(ref, data.slice());
                return ref;
            },
            // As the store does: a worker writes the new revision into a store file, or returns its bytes without one.
            async rewrite(ref: string, _token: unknown, write: (source: Blob, output: string | null) => Promise<Uint8Array | undefined>) {
                const source = new SyncReadableBlob(contentOf(ref));
                if (!state.opfs) {
                    const bytes = await write(source, null);
                    if (!bytes) {
                        throw new Error('The rewrite returned no bytes');
                    }
                    state.documents.set(ref, bytes.slice());
                    return;
                }
                const output = `documents/${String(state.nextDocument++)}`;
                await write(source, output);
                const file = state.storeFiles.get(output) as {bytes: Uint8Array} | undefined;
                state.documents.set(ref, file ? file.bytes.slice() : new Uint8Array());
            },
            async readableBlob(ref: string) {
                return new SyncReadableBlob(contentOf(ref));
            },
            async remove(ref: string) {
                state.documents.delete(ref);
                return true;
            },
        },
    };
});

vi.mock('@app/platform/browser-api/browserDjvuConversionPipeline', () => ({
    runBrowserDjvuConversion: state.convert,
}));

// Requests reach the real page-ops worker module, as the client posts them.
vi.mock('@app/platform/browser-api/browserPageOpsWorkerClient', () => ({
    runBrowserPageOpsWorkerRequest: async (type: string, payload: Record<string, unknown>) => {
        state.workerRequests.push({type, payload});
        return state.post!({id: state.workerRequests.length, type, payload});
    },
}));

async function createPdf(pageWidths: number[], options: {choiceWidgetOnPage?: number} = {}) {
    const document = await PDFDocument.create();
    for (const [index, width] of pageWidths.entries()) {
        const page = document.addPage([width, 100 + index * 20]);
        if (options.choiceWidgetOnPage === index + 1) {
            const widget = document.context.register(
                document.context.obj({
                    Type: 'Annot',
                    Subtype: 'Widget',
                    FT: 'Ch',
                    T: PDFString.of('combo'),
                    Rect: [20, 20, 120, 40],
                    F: 4,
                }),
            );
            page.node.set(PDFName.of('Annots'), document.context.obj([widget]));
        }
    }
    return new Uint8Array(await document.save());
}

async function sheetSizes(bytes: Uint8Array) {
    const document = await PDFDocument.load(bytes);
    return document.getPages().map((page) => [Math.round(page.getWidth()), Math.round(page.getHeight())]);
}

async function startPageOpsWorker() {
    const wasmBytes = await readFile(join(process.cwd(), 'public/wasm/evb-pdf-page-ops.wasm'));
    let listener: ((event: {data: unknown}) => Promise<void>) | undefined;
    const pending = new Map<number, (message: Record<string, unknown>) => void>();
    vi.stubGlobal('WebAssembly', NativeWebAssembly);
    vi.stubGlobal('location', {href: 'https://viewer.test/workspace'});
    vi.stubGlobal('self', {
        location: {href: 'https://viewer.test/workspace'},
        addEventListener: (_type: string, handler: typeof listener) => {
            listener = handler;
        },
        postMessage: (message: Record<string, unknown>) => pending.get(message.id as number)?.(message),
    });
    vi.stubGlobal('fetch', async () => new Response(wasmBytes.slice(), {headers: {'content-type': 'application/wasm'}}));
    vi.stubGlobal(
        'FileReaderSync',
        class {
            public readAsArrayBuffer(blob: Blob) {
                if (!(blob instanceof SyncReadableBlob)) {
                    throw new TypeError('The engine read a Blob it was not given');
                }
                return blob.content.slice().buffer;
            }
        },
    );
    const directory = {
        getDirectoryHandle: async () => directory,
        getFileHandle: async (name: string) => ({
            createSyncAccessHandle: async () => {
                const path = `documents/${name}`;
                const file = new StoreFile();
                state.storeFiles.set(path, file);
                return file;
            },
        }),
    };
    vi.stubGlobal('navigator', {storage: {getDirectory: async () => directory}});
    await import('@app/platform/browser-api/browserPageOps.worker');
    state.post = async (request) => {
        const {id, type} = request as {id: number; type: TBrowserPageOpsWorkerRequestType};
        const response = new Promise<Record<string, unknown>>((resolve) => pending.set(id, resolve));
        await listener!({data: request});
        const message = await response;
        if (!message.ok) {
            throw new Error(String(message.error));
        }
        return v.parse(BROWSER_PAGE_OPS_WORKER_RESULT_SCHEMAS[type], message.data);
    };
}

const JOB_ID = 'djvu-print-test' as TJobId;
const DJVU_REF = requireDocumentRef('browser://documents/book.djvu');

describe('browser composed print through host-file operation 40', () => {
    beforeEach(async () => {
        vi.resetModules();
        state.opfs = true;
        state.documents.clear();
        state.storeFiles.clear();
        state.workerRequests = [];
        state.convert.mockReset();
        state.create.mockReset();
        await startPageOpsWorker();
    });

    afterEach(() => {
        vi.unstubAllGlobals();
    });

    /** Conversion writes only the selected DjVu pages, as the real pipeline does. */
    function convertSelectedPages(widthsByPage: Record<number, number>) {
        state.convert.mockImplementation(
            async (_djvu: TDocumentRef, output: TDocumentRef, _options: unknown, pageNumbers?: readonly number[]) => {
                const pages = pageNumbers ?? Object.keys(widthsByPage).map(Number);
                state.documents.set(output, await createPdf(pages.map((page) => widthsByPage[page]!)));
                return {success: true};
            },
        );
    }

    it.each([
        ['an OPFS store file', true],
        ['bounded worker memory without OPFS', false],
    ])('lays out the converted DjVu pages once, writing %s', async (_label, opfs) => {
        state.opfs = opfs;
        convertSelectedPages({1: 200, 2: 300, 3: 400});
        const {prepareBrowserDjvuPrint} = await import('@app/platform/browser-api/prepareBrowserDjvuPrint');

        const result = await prepareBrowserDjvuPrint(
            DJVU_REF,
            {pageNumbers: [3, 1], viewMode: 'single', orientation: 'portrait'} as never,
            JOB_ID,
        );

        expect(result).toMatchObject({success: true, jobId: JOB_ID});
        const printable = (result as {printablePdfPath: string}).printablePdfPath;
        // Conversion selected pages 3 and 1; layout takes the converted document whole, never filtering again.
        expect(state.convert.mock.calls[0]?.[3]).toEqual([3, 1]);
        expect(state.workerRequests).toHaveLength(1);
        expect(state.workerRequests[0]).toMatchObject({
            type: 'printLayoutFile',
            payload: {pageNumbers: [], viewMode: 'single', orientation: 'portrait'},
        });
        expect(state.workerRequests[0]!.payload.source).toBeInstanceOf(SyncReadableBlob);
        expect(state.workerRequests[0]!.payload.output === null).toBe(!opfs);
        expect(await sheetSizes(state.documents.get(printable)!)).toEqual([
            [595, 842],
            [595, 842],
        ]);
        // Only the laid-out document outlives preparation.
        expect([...state.documents.keys()]).toEqual([printable]);
        if (opfs) {
            expect([...state.storeFiles.values()].every((file) => (file as StoreFile).writes > 0)).toBe(true);
        }
    });

    it('prints original-size single DjVu pages from the converted document without a layout pass', async () => {
        convertSelectedPages({1: 200, 2: 300});
        const {prepareBrowserDjvuPrint} = await import('@app/platform/browser-api/prepareBrowserDjvuPrint');

        const result = await prepareBrowserDjvuPrint(
            DJVU_REF,
            {pageNumbers: [2], viewMode: 'single', orientation: 'auto'} as never,
            JOB_ID,
        );

        const printable = (result as {printablePdfPath: string}).printablePdfPath;
        expect(state.workerRequests).toHaveLength(0);
        expect(await sheetSizes(state.documents.get(printable)!)).toEqual([[300, 100]]);
    });

    it('unregisters print cancellation when creating the conversion output fails', async () => {
        const {cancelBrowserDjvuPrint, prepareBrowserDjvuPrint} = await import('@app/platform/browser-api/prepareBrowserDjvuPrint');
        const failure = new Error('Cannot create print output');
        state.create.mockRejectedValueOnce(failure);

        await expect(prepareBrowserDjvuPrint(DJVU_REF, {viewMode: 'single', orientation: 'auto'} as never, JOB_ID)).rejects.toBe(failure);
        expect(cancelBrowserDjvuPrint(JOB_ID)).toBe(false);
        expect(state.convert).not.toHaveBeenCalled();
        expect(state.documents.size).toBe(0);
    });

    it('removes a partially written conversion output that fails before publication', async () => {
        const {cancelBrowserDjvuPrint, prepareBrowserDjvuPrint} = await import('@app/platform/browser-api/prepareBrowserDjvuPrint');
        state.convert.mockImplementationOnce(async (_source, output: string) => {
            state.documents.set(output, new Uint8Array(10));
            return {success: false, error: 'Conversion stopped'};
        });

        await expect(prepareBrowserDjvuPrint(DJVU_REF, {viewMode: 'single', orientation: 'auto'} as never, JOB_ID)).resolves.toEqual({
            success: false,
            jobId: JOB_ID,
            error: 'Conversion stopped',
        });
        expect(cancelBrowserDjvuPrint(JOB_ID)).toBe(false);
        expect(state.documents.size).toBe(0);
    });

    it('removes every print document when layout fails', async () => {
        state.convert.mockImplementation(async (_djvu: TDocumentRef, output: TDocumentRef) => {
            state.documents.set(output, new TextEncoder().encode('not a pdf'));
            return {success: true};
        });
        const {prepareBrowserDjvuPrint} = await import('@app/platform/browser-api/prepareBrowserDjvuPrint');

        await expect(prepareBrowserDjvuPrint(DJVU_REF, {viewMode: 'facing', orientation: 'auto'} as never, JOB_ID)).rejects.toThrow();
        expect(state.documents.size).toBe(0);
    });

    it('composes noncontiguous PDF pages with the same sheets and omitted-annotation report as the buffered layout', async () => {
        const pdf = await createPdf([200, 300, 400], {choiceWidgetOnPage: 3});
        const {prepareBrowserPdfForPrint} = await import('@app/platform/browser-api/browserPrintLayout');
        const request = {
            mode: 'composed',
            source: new SyncReadableBlob(pdf),
            pageNumbers: [1, 3],
            viewMode: 'single',
            orientation: 'auto',
        } as const;

        const prepared = await prepareBrowserPdfForPrint(request);
        if (prepared.kind !== 'composed') {
            throw new Error('Expected a composed print');
        }
        const laidOut = (prepared.blob as SyncReadableBlob).content;
        // Both selected pages are wider than tall, so each takes a landscape sheet.
        expect(await sheetSizes(laidOut)).toEqual([
            [842, 595],
            [842, 595],
        ]);
        // The warning names the source page, not the sheet it landed on.
        expect(prepared.report).toEqual({
            omittedAnnotationCount: 1,
            warnings: [
                {
                    code: 'annotation-appearance-omitted',
                    pageNumber: 3,
                    annotationIndex: 1,
                    reason: 'unsupported-widget',
                },
            ],
        });

        // The buffered operation lays out the same pages into the same report.
        const {tryRunBrowserPageOpsWithWasm} = await import('@app/platform/browser-api/tryRunBrowserPageOpsWithWasm');
        const buffered = (await tryRunBrowserPageOpsWithWasm('printLayout', {
            data: pdf,
            pageNumbers: [1, 3],
            viewMode: 'single',
            orientation: 'auto',
        } satisfies IBrowserPageOpsWorkerRequestMap['printLayout'])) as {data: Uint8Array; report: unknown; pageCount: number};
        expect(prepared.pageCount).toBe(buffered.pageCount);
        expect(prepared.report).toEqual(buffered.report);
        expect(await sheetSizes(laidOut)).toEqual(await sheetSizes(buffered.data));

        expect(state.documents.size).toBe(1);
        await prepared.release();
        expect(state.documents.size).toBe(0);
    });

    it('lays out single automatic sheets of every named page as the buffered layout of every page does', async () => {
        const pdf = await createPdf([200, 300, 400]);
        const {prepareBrowserPdfForPrint} = await import('@app/platform/browser-api/browserPrintLayout');

        const prepared = await prepareBrowserPdfForPrint({
            mode: 'composed',
            source: new SyncReadableBlob(pdf),
            pageNumbers: [1, 2, 3],
            viewMode: 'single',
            orientation: 'auto',
        });
        if (prepared.kind !== 'composed') {
            throw new Error('Expected a composed print');
        }

        const {tryRunBrowserPageOpsWithWasm} = await import('@app/platform/browser-api/tryRunBrowserPageOpsWithWasm');
        const buffered = (await tryRunBrowserPageOpsWithWasm('printLayout', {
            data: pdf,
            pageNumbers: [],
            viewMode: 'single',
            orientation: 'auto',
        })) as {data: Uint8Array; pageCount: number};
        expect(prepared.pageCount).toBe(3);
        expect(await sheetSizes((prepared.blob as SyncReadableBlob).content)).toEqual(await sheetSizes(buffered.data));
        await prepared.release();
    });

    it('refuses an in-memory layout that outgrows its ceiling, and layout outside a worker', async () => {
        const engine = await import('@app/platform/browser/pdfPageEngine');
        const source = new SyncReadableBlob(await createPdf([200, 300]));
        const request: TPrintLayoutFileRequest = {source, pageNumbers: [], viewMode: 'facing', orientation: 'auto'};

        const tooLarge = await engine.runPrintLayoutFile(request, engine.createBoundedMemorySink(64));
        expect(tooLarge).toMatchObject({status: 'failed', error: {code: 'too-large'}});

        const allOriginal = await engine.runPrintLayoutFile({...request, viewMode: 'single'}, engine.createBoundedMemorySink(1 << 20));
        expect(allOriginal).toMatchObject({status: 'failed', error: {code: 'invalid-request'}});

        vi.stubGlobal('FileReaderSync', undefined);
        const noWorker = await engine.runPrintLayoutFile(request, engine.createBoundedMemorySink(1 << 20));
        expect(noWorker).toMatchObject({status: 'failed', error: {code: 'invalid-request'}});
    });
});
