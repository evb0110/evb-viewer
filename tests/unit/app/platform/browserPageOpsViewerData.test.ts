import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import {
    BYTES_HEADER,
    FILE_REQUEST_HEADER,
    OPERATION_CODES,
    REQUEST_MAGIC,
    REQUEST_VERSION_FILES,
    RESPONSE_JSON,
    RESPONSE_WRITTEN,
} from '@contracts/browserPageOpsWasm.generated';
import { requireDocumentRevisionToken } from '@contracts/documentRevision';
import { requireDocumentRef } from '@contracts/documentRef';
import * as v from 'valibot';
import {
    PDF_VIEWER_DATA_MAX_JSON_BYTES,
    PDF_VIEWER_DATA_SCHEMA,
    type TPdfViewerData,
    type TPdfViewerQuery,
} from '@contracts/pdfViewerData';
import { stubFileReaderSync } from '@tests/helpers/browserStoreFakes';

const NativeWebAssembly = WebAssembly;

interface IHostImports {
    evb_host: {
        evb_host_source_len(source: number): number;
        evb_host_source_read(source: number, at: number, ptr: number, len: number): number;
        evb_host_source_copy(source: number, from: number, length: number, at: number): number;
        evb_host_sink_write(at: number, ptr: number, len: number): number;
        evb_host_sink_read(at: number, ptr: number, len: number): number;
    };
}

class RangeTrackingBlob extends Blob {
    private readonly sourceBytes: Uint8Array;
    public readonly log: { slices: Array<{ start: number; end: number }>; wholeReads: number };
    private readonly offset: number;
    private readonly length: number;

    public constructor(
        sourceBytes: Uint8Array,
        log: { slices: Array<{ start: number; end: number }>; wholeReads: number } = { slices: [], wholeReads: 0 },
        offset = 0,
        length = sourceBytes.byteLength,
    ) {
        super([]);
        this.sourceBytes = sourceBytes;
        this.log = log;
        this.offset = offset;
        this.length = length;
    }

    public override get size() {
        return this.length;
    }

    public override slice(start = 0, end = this.length) {
        const from = Math.max(0, Math.min(this.length, start));
        const to = Math.max(from, Math.min(this.length, end));
        this.log.slices.push({ start: this.offset + from, end: this.offset + to });
        return new RangeTrackingBlob(this.sourceBytes, this.log, this.offset + from, to - from);
    }

    public read() {
        return this.sourceBytes.slice(this.offset, this.offset + this.length);
    }

    public override arrayBuffer(): Promise<ArrayBuffer> {
        this.log.wholeReads += 1;
        return Promise.reject(new Error('readViewerData must not read its source Blob whole'));
    }
}

function encodeBytesFrame(kind: number, payload: Uint8Array, declaredLength = payload.byteLength) {
    const frame = new Uint8Array(BYTES_HEADER.bytes + payload.byteLength);
    const view = new DataView(frame.buffer);
    view.setUint32(BYTES_HEADER.kind, kind, true);
    view.setUint32(BYTES_HEADER.dataLength, declaredLength, true);
    frame.set(payload, BYTES_HEADER.bytes);
    return frame;
}

function encodeJsonResponse(jsonText: string) {
    return encodeBytesFrame(RESPONSE_JSON, new TextEncoder().encode(jsonText));
}

interface IFakeWasmResponder {
    (context: {
        request: Uint8Array;
        host: IHostImports['evb_host'];
        memory: WebAssembly.Memory;
    }): { status: 'ok'; output: Uint8Array } | { status: 'error'; code: number; envelope: { code: string; message: string } };
}

function installFakePageOpsWasm(responder: IFakeWasmResponder, initialPages = 24) {
    vi.stubGlobal('location', { href: 'https://viewer.test/workspace' });
    vi.stubGlobal(
        'fetch',
        vi.fn(async () => new Response(new Uint8Array([0x00, 0x61, 0x73, 0x6d, 0x01, 0x00, 0x00, 0x00]))),
    );
    vi.stubGlobal('WebAssembly', {
        Memory: NativeWebAssembly.Memory,
        RuntimeError: NativeWebAssembly.RuntimeError,
        compile: vi.fn(async () => ({}) as WebAssembly.Module),
        instantiate: vi.fn(async (_module: unknown, imports: WebAssembly.Imports) => {
            const memory = new NativeWebAssembly.Memory({ initial: initialPages });
            const host = (imports as unknown as IHostImports).evb_host;
            const requestPtr = 1024;
            const errorPtr = 16384;
            const outputPtr = 65536;
            let outputLen = 0;
            let errorLen = 0;
            return {
                exports: {
                    memory,
                    evb_wasm_request_allocation_abi_version: () => 1,
                    evb_pdf_page_ops_alloc: (_byteLength: number) => requestPtr,
                    evb_pdf_page_ops_free: (_ptr: number, _byteLength: number) => undefined,
                    evb_pdf_page_ops_run: (ptr: number, len: number) => {
                        outputLen = 0;
                        errorLen = 0;
                        const request = new Uint8Array(memory.buffer, ptr, len).slice();
                        const reply = responder({ request, host, memory });
                        if (reply.status === 'ok') {
                            new Uint8Array(memory.buffer, outputPtr, reply.output.byteLength).set(reply.output);
                            outputLen = reply.output.byteLength;
                            return 0;
                        }
                        const encoded = new TextEncoder().encode(JSON.stringify(reply.envelope));
                        new Uint8Array(memory.buffer, errorPtr, encoded.byteLength).set(encoded);
                        errorLen = encoded.byteLength;
                        return reply.code;
                    },
                    evb_pdf_page_ops_output_ptr: () => outputPtr,
                    evb_pdf_page_ops_output_len: () => outputLen,
                    evb_pdf_page_ops_error_ptr: () => errorPtr,
                    evb_pdf_page_ops_error_len: () => errorLen,
                },
            };
        }),
    });
}

const SAMPLE_PAGE_DATA: TPdfViewerData = {
    kind: 'page',
    pageNumber: 2,
    ref: { num: 7, gen: 0 },
    view: [0, 0, 612, 792],
    rotation: 0,
    userUnit: 1,
    hasAnnotations: false,
    hasStructure: true,
};

describe('browserPageOps readViewerData WASM transport', () => {
    beforeEach(() => {
        vi.resetModules();
        vi.unstubAllGlobals();
        stubFileReaderSync();
    });

    afterEach(() => {
        vi.doUnmock('@app/platform/browserDocumentStore');
        vi.doUnmock('@app/platform/browser-api/browserPageOpsWorkerClient');
        vi.unstubAllGlobals();
    });

    it('rejects excessive or malformed structure data and unsafe external link actions at the wire boundary', () => {
        let tree: unknown = { type: 'content', id: 'p4R_mc1' };
        for (let i = 0; i < 150; i++) {
            tree = { role: 'Sect', children: [tree] };
        }
        for (const child of [tree, { role: 'P', children: [{ type: 'content' }] }, { role: 'TH', children: [], rowSpan: 0 }]) {
            expect(v.is(PDF_VIEWER_DATA_SCHEMA, { kind: 'structure', tree: { role: 'Root', children: [child] } })).toBe(false);
        }
        const link = { id: '7R', subtype: 'Link', rect: [0, 0, 10, 10], annotationFlags: 0, hasAppearance: false, hasOwnCanvas: false };
        const annotations = (url: string) => ({ kind: 'annotations', annotations: [{ ...link, url }] });
        expect(v.is(PDF_VIEWER_DATA_SCHEMA, annotations('https://example.org'))).toBe(true);
        expect(v.is(PDF_VIEWER_DATA_SCHEMA, annotations('javascript:alert(1)'))).toBe(false);
        expect(v.is(PDF_VIEWER_DATA_SCHEMA, { kind: 'labelRanges', ranges: null })).toBe(true);
        expect(v.is(PDF_VIEWER_DATA_SCHEMA, { kind: 'labelRanges', ranges: [] })).toBe(true);
        expect(
            v.is(PDF_VIEWER_DATA_SCHEMA, {
                kind: 'labelRanges',
                ranges: [{ pageIndex: 0 }, { pageIndex: 100_000, style: 'D', prefix: 'Appendix ', start: 4_294_967_295 }],
            }),
        ).toBe(true);
        expect(v.is(PDF_VIEWER_DATA_SCHEMA, { kind: 'labelRanges', ranges: [{ pageIndex: -1 }] })).toBe(false);
        expect(v.is(PDF_VIEWER_DATA_SCHEMA, { kind: 'labelRanges', ranges: [{ pageIndex: 0, start: 0 }] })).toBe(false);
        expect(v.is(PDF_VIEWER_DATA_SCHEMA, { kind: 'labelRanges', ranges: [{ pageIndex: 0, style: 'X' }] })).toBe(false);
    });

    it('frames EPPO op 54 with sourceCount=1, afterPage=0, pages=[], UTF-8 JSON tail, and reads only by range', async () => {
        const pdfBytes = new TextEncoder().encode('%PDF-1.7\n1 0 obj\n<<>>\nendobj\n%%EOF\n');
        const source = new RangeTrackingBlob(pdfBytes);
        const query: TPdfViewerQuery = {
            kind: 'text',
            pageNumber: 3,
            options: { includeMarkedContent: true, textBox: 'view' },
        };
        const expectedData: TPdfViewerData = {
            kind: 'text',
            content: {
                items: [
                    {
                        str: 'Hello',
                        dir: 'ltr',
                        transform: [12, 0, 0, 12, 72, 720],
                        width: 30,
                        height: 12,
                        fontName: 'F1',
                        hasEOL: true,
                    },
                ],
                styles: { F1: { fontFamily: 'sans-serif', ascent: 0.8, descent: -0.2 } },
                lang: 'en',
            },
        };
        let capturedRequest: Uint8Array | null = null;

        installFakePageOpsWasm(({ request, host, memory }) => {
            capturedRequest = request;
            const scratchPtr = 32768;
            expect(host.evb_host_source_len(0)).toBe(pdfBytes.byteLength);
            expect(host.evb_host_source_read(0, 0, scratchPtr, 4)).toBe(0);
            expect(new TextDecoder().decode(new Uint8Array(memory.buffer, scratchPtr, 4))).toBe('%PDF');
            return { status: 'ok', output: encodeJsonResponse(JSON.stringify(expectedData)) };
        });

        const { tryRunBrowserPageOpsWithWasm } = await import('@app/platform/browser-api/tryRunBrowserPageOpsWithWasm');
        const result = await tryRunBrowserPageOpsWithWasm('readViewerData', { source, query });

        expect(result).toEqual(expectedData);
        expect(source.log.wholeReads).toBe(0);
        expect(source.log.slices.length).toBeGreaterThan(0);

        const request = capturedRequest!;
        const expectedTail = new TextEncoder().encode(JSON.stringify(query));
        expect(request.byteLength).toBe(FILE_REQUEST_HEADER.bytes + expectedTail.byteLength);
        expect(new TextDecoder().decode(request.subarray(0, 4))).toBe(REQUEST_MAGIC);
        const view = new DataView(request.buffer, request.byteOffset, request.byteLength);
        expect(view.getUint32(FILE_REQUEST_HEADER.version, true)).toBe(REQUEST_VERSION_FILES);
        expect(view.getUint32(FILE_REQUEST_HEADER.operation, true)).toBe(OPERATION_CODES.readViewerData);
        expect(view.getUint32(FILE_REQUEST_HEADER.sourceCount, true)).toBe(1);
        expect(view.getUint32(FILE_REQUEST_HEADER.afterPage, true)).toBe(0);
        expect(view.getUint32(FILE_REQUEST_HEADER.pageCount, true)).toBe(0);
        expect(JSON.parse(new TextDecoder().decode(request.subarray(FILE_REQUEST_HEADER.bytes)))).toEqual(query);
    });

    it('reuses cached range blocks across consecutive viewer reads of the same viewerSourceId and resets on a new source', async () => {
        const pdfBytes = new TextEncoder().encode('%PDF-1.7\n1 0 obj\n<<>>\nendobj\n%%EOF\n');
        const firstHandle = new RangeTrackingBlob(pdfBytes);
        const secondHandle = new RangeTrackingBlob(pdfBytes);
        const thirdHandle = new RangeTrackingBlob(pdfBytes);
        installFakePageOpsWasm(({ host, memory }) => {
            const scratchPtr = 32768;
            expect(host.evb_host_source_read(0, 0, scratchPtr, 4)).toBe(0);
            expect(new TextDecoder().decode(new Uint8Array(memory.buffer, scratchPtr, 4))).toBe('%PDF');
            return {
                status: 'ok',
                output: encodeJsonResponse(JSON.stringify({ kind: 'document', pageCount: 1, hasLabels: false, hasDestinations: false })),
            };
        });

        const { tryRunBrowserPageOpsWithWasm } = await import('@app/platform/browser-api/tryRunBrowserPageOpsWithWasm');
        await tryRunBrowserPageOpsWithWasm(
            'readViewerData',
            { source: firstHandle, query: { kind: 'document' } },
            undefined,
            undefined,
            undefined,
            77,
        );
        expect(firstHandle.log.slices).toHaveLength(1);

        // Same viewerSourceId with a fresh structured-cloned Blob wrapper hits the cached block with zero slice reads.
        await tryRunBrowserPageOpsWithWasm(
            'readViewerData',
            { source: secondHandle, query: { kind: 'document' } },
            undefined,
            undefined,
            undefined,
            77,
        );
        expect(secondHandle.log.slices).toHaveLength(0);

        // A different viewerSourceId resets the cache and reads from the new Blob.
        await tryRunBrowserPageOpsWithWasm(
            'readViewerData',
            { source: thirdHandle, query: { kind: 'document' } },
            undefined,
            undefined,
            undefined,
            78,
        );
        expect(thirdHandle.log.slices).toHaveLength(1);
    });

    it('provides no sink and refuses missing FileReaderSync without reading the Blob whole', async () => {
        const source = new RangeTrackingBlob(new TextEncoder().encode('%PDF-1.7\n%%EOF\n'));
        let sinkWriteResult = 0;
        let sinkReadResult = 0;

        installFakePageOpsWasm(({ host }) => {
            sinkWriteResult = host.evb_host_sink_write(0, 32768, 4);
            sinkReadResult = host.evb_host_sink_read(0, 32768, 4);
            return { status: 'ok', output: encodeJsonResponse(JSON.stringify({ kind: 'unsupported' })) };
        });

        const { tryRunBrowserPageOpsWithWasm } = await import('@app/platform/browser-api/tryRunBrowserPageOpsWithWasm');
        await expect(tryRunBrowserPageOpsWithWasm('readViewerData', { source, query: { kind: 'document' } })).rejects.toThrow(
            'A read writes nothing',
        );
        expect(sinkWriteResult).toBe(-1);
        expect(sinkReadResult).toBe(-1);

        vi.stubGlobal('FileReaderSync', undefined);
        expect(await tryRunBrowserPageOpsWithWasm('readViewerData', { source, query: { kind: 'document' } })).toEqual({
            status: 'failed',
            error: {
                code: 'invalid-request',
                message: 'A range-backed viewer data read requires FileReaderSync inside a worker',
            },
        });
        expect(source.log.wholeReads).toBe(0);
    });

    it('accepts matching and unsupported replies, enforces 1 MiB bound, preserves native failures, and rejects malformed or mismatched replies', async () => {
        const source = new RangeTrackingBlob(new TextEncoder().encode('%PDF-1.7\n%%EOF\n'));
        const maxExactPrefix = '{"kind":"labels","labels":["';
        const maxExactSuffix = '"]}';
        const exactMaxPayload = `${maxExactPrefix}${'a'.repeat(PDF_VIEWER_DATA_MAX_JSON_BYTES - maxExactPrefix.length - maxExactSuffix.length)}${maxExactSuffix}`;
        const overMaxPayload = `${maxExactPrefix}${'a'.repeat(PDF_VIEWER_DATA_MAX_JSON_BYTES - maxExactPrefix.length - maxExactSuffix.length + 1)}${maxExactSuffix}`;

        const queue: Array<ReturnType<IFakeWasmResponder>> = [
            { status: 'ok', output: encodeJsonResponse(JSON.stringify(SAMPLE_PAGE_DATA)) },
            { status: 'ok', output: encodeJsonResponse(JSON.stringify({ kind: 'unsupported' })) },
            { status: 'ok', output: encodeJsonResponse(exactMaxPayload) },
            { status: 'error', code: -3, envelope: { code: 'corrupt-xref', message: 'broken cross-reference' } },
            // Over 1 MiB bound
            { status: 'ok', output: encodeJsonResponse(overMaxPayload) },
            // Mismatched kind (labels for document query)
            { status: 'ok', output: encodeJsonResponse(JSON.stringify({ kind: 'labels', labels: null })) },
            // Mismatched pageNumber (page 3 for page 2 query)
            { status: 'ok', output: encodeJsonResponse(JSON.stringify({ ...SAMPLE_PAGE_DATA, pageNumber: 3 })) },
            // Corrupt JSON, empty, length mismatch, truncated, wrong response kind, schema extra field
            { status: 'ok', output: encodeJsonResponse('{corrupt') },
            { status: 'ok', output: encodeJsonResponse('') },
            { status: 'ok', output: encodeBytesFrame(RESPONSE_JSON, new TextEncoder().encode('{"kind":"unsupported"}'), 999) },
            { status: 'ok', output: new Uint8Array([RESPONSE_JSON, 0, 0]) },
            { status: 'ok', output: encodeBytesFrame(RESPONSE_WRITTEN, new TextEncoder().encode('{"kind":"unsupported"}')) },
            { status: 'ok', output: encodeJsonResponse(JSON.stringify({ kind: 'unsupported', extra: true })) },
        ];

        installFakePageOpsWasm(() => queue.shift()!, 40);
        const { tryRunBrowserPageOpsWithWasm } = await import('@app/platform/browser-api/tryRunBrowserPageOpsWithWasm');

        expect(await tryRunBrowserPageOpsWithWasm('readViewerData', { source, query: { kind: 'page', pageNumber: 2 } })).toEqual(
            SAMPLE_PAGE_DATA,
        );
        expect(await tryRunBrowserPageOpsWithWasm('readViewerData', { source, query: { kind: 'page', pageNumber: 2 } })).toEqual({
            kind: 'unsupported',
        });
        const maxResult = await tryRunBrowserPageOpsWithWasm('readViewerData', { source, query: { kind: 'labels' } });
        expect(maxResult).toMatchObject({ kind: 'labels' });
        expect(await tryRunBrowserPageOpsWithWasm('readViewerData', { source, query: { kind: 'document' } })).toEqual({
            status: 'failed',
            error: { code: 'corrupt-xref', message: 'broken cross-reference' },
        });

        const badQueries: TPdfViewerQuery[] = [
            { kind: 'labels' },
            { kind: 'document' },
            { kind: 'page', pageNumber: 2 },
            { kind: 'document' },
            { kind: 'document' },
            { kind: 'document' },
            { kind: 'document' },
            { kind: 'document' },
            { kind: 'document' },
        ];
        for (const query of badQueries) {
            expect(await tryRunBrowserPageOpsWithWasm('readViewerData', { source, query })).toEqual({
                status: 'failed',
                error: { code: 'invalid-request', message: 'Page operation WASM returned malformed output' },
            });
        }
        expect(queue).toHaveLength(0);
        expect(source.log.wholeReads).toBe(0);
    });

    it('routes readViewerData through browserPageOps.worker without transferables and rejects invalid requests', async () => {
        const source = new RangeTrackingBlob(new TextEncoder().encode('%PDF-1.7\n%%EOF\n'));
        const listeners: Array<(event: MessageEvent<unknown>) => Promise<void>> = [];
        const posted: Array<{ message: unknown; transfer: Transferable[] }> = [];

        vi.stubGlobal('self', {
            addEventListener: (type: string, listener: (event: MessageEvent<unknown>) => Promise<void>) => {
                if (type === 'message') {
                    listeners.push(listener);
                }
            },
            postMessage: (message: unknown, transfer: Transferable[] = []) => {
                posted.push({ message, transfer });
            },
        });
        installFakePageOpsWasm(() => ({
            status: 'ok',
            output: encodeJsonResponse(JSON.stringify({ kind: 'document', pageCount: 5, hasLabels: true, hasDestinations: false })),
        }));

        await import('@app/platform/browser-api/browserPageOps.worker');
        const onMessage = listeners.at(-1)!;

        await onMessage({
            data: {
                id: 61,
                type: 'readViewerData',
                payload: { source, query: { kind: 'document' } },
            },
        } as MessageEvent<unknown>);

        expect(posted.at(-1)).toMatchObject({
            transfer: [],
            message: {
                id: 61,
                type: 'readViewerData',
                ok: true,
                data: { kind: 'document', pageCount: 5, hasLabels: true, hasDestinations: false },
            },
        });

        await onMessage({
            data: {
                id: 62,
                type: 'readViewerData',
                payload: { source, query: { kind: 'page', pageNumber: 0 } },
            },
        } as MessageEvent<unknown>);

        expect(posted.at(-1)?.message).toMatchObject({
            id: 62,
            ok: false,
            error: 'Invalid browser page operation worker request',
        });
        expect(source.log.wholeReads).toBe(0);
    });

    it('fences getPdfViewerData by document revision and honors AbortSignal cancellation', async () => {
        const token = requireDocumentRevisionToken('drt1:viewer-data');
        const staleToken = requireDocumentRevisionToken('drt1:stale-viewer-data');
        const docRef = requireDocumentRef('browser://documents/a/viewer.pdf');
        const blob = new Blob([new TextEncoder().encode('%PDF-1.7\n%%EOF\n')]);
        const readableRevision = vi.fn();
        const assertDocumentRevisionCurrent = vi.fn();
        const runWorker = vi.fn();

        vi.doMock('@app/platform/browserDocumentStore', () => ({
            browserDocumentStore: {
                readableRevision,
                assertDocumentRevisionCurrent,
                onDocumentRecordRemoved: vi.fn(() => () => undefined),
            },
            getBrowserDocumentFileName: () => 'viewer.pdf',
            isBrowserDocumentRef: () => true,
        }));
        vi.doMock('@app/platform/browser-api/browserPageOpsWorkerClient', () => ({
            runBrowserPageOpsWorkerRequest: runWorker,
        }));

        const { createBrowserDocumentsFileCapability } = await import('@app/platform/browser-api/createBrowserDocumentsFileCapability');
        const capability = createBrowserDocumentsFileCapability({ clearSearchCaches: vi.fn() });
        const getPdfViewerData = (
            capability as unknown as {
                getPdfViewerData: (
                    path: typeof docRef,
                    options: { expectedDocumentRevisionToken: typeof token; query: TPdfViewerQuery; signal?: AbortSignal },
                ) => Promise<TPdfViewerData>;
            }
        ).getPdfViewerData;

        readableRevision.mockResolvedValue({ blob, token, byteRevision: 1, instance: 'inst-1' });
        assertDocumentRevisionCurrent.mockResolvedValue(undefined);
        runWorker.mockResolvedValueOnce(SAMPLE_PAGE_DATA);

        await expect(
            getPdfViewerData(docRef, {
                expectedDocumentRevisionToken: token,
                query: { kind: 'page', pageNumber: 2 },
            }),
        ).resolves.toEqual(SAMPLE_PAGE_DATA);
        expect(runWorker).toHaveBeenCalledWith(
            'readViewerData',
            { source: blob, query: { kind: 'page', pageNumber: 2 } },
            { requireWorker: true },
        );
        expect(assertDocumentRevisionCurrent).toHaveBeenCalledWith(docRef, token, {
            strict: true,
            expectedInstance: 'inst-1',
            expectedByteRevision: 1,
        });

        // Invalid query rejected before touching store or worker.
        runWorker.mockClear();
        readableRevision.mockClear();
        await expect(
            getPdfViewerData(docRef, {
                expectedDocumentRevisionToken: token,
                query: { kind: 'page', pageNumber: 0 },
            }),
        ).rejects.toThrow();
        expect(readableRevision).not.toHaveBeenCalled();
        expect(runWorker).not.toHaveBeenCalled();

        // Stale revision rejected before worker call.
        readableRevision.mockRejectedValueOnce(new Error('Document revision is stale'));
        await expect(
            getPdfViewerData(docRef, {
                expectedDocumentRevisionToken: staleToken,
                query: { kind: 'document' },
            }),
        ).rejects.toThrow('Document revision is stale');
        expect(runWorker).not.toHaveBeenCalled();

        // Revision changing while worker read is in flight is rejected after read.
        readableRevision.mockResolvedValueOnce({ blob, token, byteRevision: 2, instance: 'inst-1' });
        runWorker.mockResolvedValueOnce({ kind: 'document', pageCount: 1, hasLabels: false, hasDestinations: false });
        assertDocumentRevisionCurrent.mockRejectedValueOnce(new Error('Document revision changed'));
        await expect(
            getPdfViewerData(docRef, {
                expectedDocumentRevisionToken: token,
                query: { kind: 'document' },
            }),
        ).rejects.toThrow('Document revision changed');

        // Structured WASM failure propagates cleanly.
        runWorker.mockResolvedValueOnce({ status: 'failed', error: { code: 'needs-password', message: 'PDF is encrypted' } });
        await expect(
            getPdfViewerData(docRef, {
                expectedDocumentRevisionToken: token,
                query: { kind: 'document' },
            }),
        ).rejects.toThrow('PDF is encrypted');

        // Pre-aborted signal rejects before store/worker.
        runWorker.mockClear();
        readableRevision.mockClear();
        const preAborted = new AbortController();
        preAborted.abort();
        await expect(
            getPdfViewerData(docRef, {
                expectedDocumentRevisionToken: token,
                query: { kind: 'document' },
                signal: preAborted.signal,
            }),
        ).rejects.toMatchObject({ name: 'AbortError' });
        expect(readableRevision).not.toHaveBeenCalled();
        expect(runWorker).not.toHaveBeenCalled();

        // In-flight signal is forwarded and rejects with AbortError.
        const controller = new AbortController();
        const started = Promise.withResolvers<void>();
        runWorker.mockImplementationOnce((_type: string, _payload: unknown, options: { signal?: AbortSignal }) => {
            expect(options).toEqual({ requireWorker: true, signal: controller.signal });
            started.resolve();
            return new Promise((_resolve, reject) => {
                controller.signal.addEventListener(
                    'abort',
                    () => reject(controller.signal.reason instanceof Error ? controller.signal.reason : new Error('aborted')),
                    { once: true },
                );
            });
        });
        const pending = getPdfViewerData(docRef, {
            expectedDocumentRevisionToken: token,
            query: { kind: 'document' },
            signal: controller.signal,
        });
        await started.promise;
        controller.abort();
        await expect(pending).rejects.toMatchObject({ name: 'AbortError' });
    });
});
