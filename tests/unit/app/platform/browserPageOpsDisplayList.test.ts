import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import * as v from 'valibot';
import {
    BYTES_HEADER,
    FILE_REQUEST_HEADER,
    OPERATION_CODES,
    REQUEST_MAGIC,
    REQUEST_VERSION_FILES,
    RESPONSE_JSON,
    RESPONSE_WRITTEN,
    U32_BYTES,
} from '@contracts/browserPageOpsWasm.generated';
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

interface IRangeLog {
    slices: Array<{ start: number; end: number }>;
    wholeReads: number;
}

class RangeTrackingBlob extends Blob {
    private readonly sourceBytes: Uint8Array;
    public readonly log: IRangeLog;
    private readonly offset: number;
    private readonly length: number;

    public constructor(
        sourceBytes: Uint8Array,
        log: IRangeLog = { slices: [], wholeReads: 0 },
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
        return Promise.reject(new Error('readPageDisplayList must not read its source Blob whole'));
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

function installFakePageOpsWasm(responder: IFakeWasmResponder) {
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
            const memory = new NativeWebAssembly.Memory({ initial: 2 });
            const host = (imports as unknown as IHostImports).evb_host;
            const requestPtr = 1024;
            const outputPtr = 8192;
            const errorPtr = 16384;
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

describe('browserPageOps readPageDisplayList WASM transport', () => {
    beforeEach(() => {
        vi.resetModules();
        vi.unstubAllGlobals();
        stubFileReaderSync();
    });

    afterEach(() => {
        vi.doUnmock('@contracts/pdfPageDisplayList');
        vi.unstubAllGlobals();
    });

    it('frames FileRequest op 52 with source_count=1, after_page=0, pages=[pageNumber], no tail, and reads only by range', async () => {
        const pdfBytes = new TextEncoder().encode('%PDF-1.7\n1 0 obj\n<<>>\nendobj\n%%EOF\n');
        const source = new RangeTrackingBlob(pdfBytes);
        let capturedRequest: Uint8Array | null = null;
        let hostObservations: {
            sourceLen: number;
            firstFourBytes: string;
        } | null = null;

        installFakePageOpsWasm(({ request, host, memory }) => {
            capturedRequest = request;
            const scratchPtr = 32768;
            const sourceLen = host.evb_host_source_len(0);
            expect(host.evb_host_source_read(0, 0, scratchPtr, 4)).toBe(0);
            const firstFourBytes = new TextDecoder().decode(new Uint8Array(memory.buffer, scratchPtr, 4));
            hostObservations = { sourceLen, firstFourBytes };
            return { status: 'ok', output: encodeJsonResponse('[]') };
        });

        const { tryRunBrowserPageOpsWithWasm } = await import('@app/platform/browser-api/tryRunBrowserPageOpsWithWasm');
        const result = await tryRunBrowserPageOpsWithWasm('readPageDisplayList', { source, pageNumber: 7 });

        expect(result).toEqual({ commands: [] });
        expect(source.log.wholeReads).toBe(0);
        expect(source.log.slices.length).toBeGreaterThan(0);

        expect(capturedRequest).not.toBeNull();
        const request = capturedRequest!;
        expect(request.byteLength).toBe(FILE_REQUEST_HEADER.bytes + U32_BYTES);
        expect(new TextDecoder().decode(request.subarray(0, 4))).toBe(REQUEST_MAGIC);
        const view = new DataView(request.buffer, request.byteOffset, request.byteLength);
        expect(view.getUint32(FILE_REQUEST_HEADER.version, true)).toBe(REQUEST_VERSION_FILES);
        expect(view.getUint32(FILE_REQUEST_HEADER.operation, true)).toBe(OPERATION_CODES.readPageDisplayList);
        expect(view.getUint32(FILE_REQUEST_HEADER.sourceCount, true)).toBe(1);
        expect(view.getUint32(FILE_REQUEST_HEADER.afterPage, true)).toBe(0);
        expect(view.getUint32(FILE_REQUEST_HEADER.pageCount, true)).toBe(1);
        expect(view.getUint32(FILE_REQUEST_HEADER.bytes, true)).toBe(7);

        expect(hostObservations).toEqual({
            sourceLen: pdfBytes.byteLength,
            firstFourBytes: '%PDF',
        });
    });

    it('provides no sink to readPageDisplayList', async () => {
        const source = new RangeTrackingBlob(new TextEncoder().encode('%PDF-1.7\n%%EOF\n'));
        let sinkWriteResult = 0;
        let sinkReadResult = 0;

        installFakePageOpsWasm(({ host }) => {
            sinkWriteResult = host.evb_host_sink_write(0, 32768, 4);
            sinkReadResult = host.evb_host_sink_read(0, 32768, 4);
            return { status: 'ok', output: encodeJsonResponse('[]') };
        });

        const { tryRunBrowserPageOpsWithWasm } = await import('@app/platform/browser-api/tryRunBrowserPageOpsWithWasm');
        await expect(tryRunBrowserPageOpsWithWasm('readPageDisplayList', { source, pageNumber: 1 })).rejects.toThrow(
            'A read writes nothing',
        );
        expect(sinkWriteResult).toBe(-1);
        expect(sinkReadResult).toBe(-1);
    });

    it('returns {commands: null} for unsupported JSON null, preserves native failures, and rejects malformed output', async () => {
        const source = new RangeTrackingBlob(new TextEncoder().encode('%PDF-1.7\n%%EOF\n'));
        const queue: Array<ReturnType<IFakeWasmResponder>> = [
            { status: 'ok', output: encodeJsonResponse('null') },
            { status: 'error', code: -3, envelope: { code: 'corrupt-xref', message: 'broken cross-reference' } },
            // Corrupt JSON must NOT be mistaken for JSON null.
            { status: 'ok', output: encodeJsonResponse('{corrupt') },
            { status: 'ok', output: encodeJsonResponse('') },
            { status: 'ok', output: encodeBytesFrame(RESPONSE_JSON, new TextEncoder().encode('null'), 999) },
            { status: 'ok', output: new Uint8Array([RESPONSE_JSON, 0, 0]) },
            { status: 'ok', output: encodeBytesFrame(RESPONSE_WRITTEN, new TextEncoder().encode('null')) },
            { status: 'ok', output: encodeJsonResponse('{"commands":[]}') },
            { status: 'ok', output: encodeJsonResponse('42') },
        ];

        installFakePageOpsWasm(() => queue.shift()!);
        const { tryRunBrowserPageOpsWithWasm } = await import('@app/platform/browser-api/tryRunBrowserPageOpsWithWasm');

        expect(await tryRunBrowserPageOpsWithWasm('readPageDisplayList', { source, pageNumber: 1 })).toEqual({ commands: null });
        expect(await tryRunBrowserPageOpsWithWasm('readPageDisplayList', { source, pageNumber: 1 })).toEqual({
            status: 'failed',
            error: { code: 'corrupt-xref', message: 'broken cross-reference' },
        });

        while (queue.length > 0) {
            expect(await tryRunBrowserPageOpsWithWasm('readPageDisplayList', { source, pageNumber: 1 })).toEqual({
                status: 'failed',
                error: { code: 'invalid-request', message: 'Page operation WASM returned malformed output' },
            });
        }
        expect(source.log.wholeReads).toBe(0);
    });

    it('validates non-empty command arrays through PDF_PAGE_DISPLAY_LIST_SCHEMA across both WASM and worker boundaries', async () => {
        vi.doMock('@contracts/pdfPageDisplayList', () => ({
            PDF_PAGE_DISPLAY_LIST_SCHEMA: v.array(
                v.strictObject({
                    kind: v.literal('rect'),
                    x: v.pipe(v.number(), v.finite()),
                }),
            ),
        }));

        const source = new RangeTrackingBlob(new TextEncoder().encode('%PDF-1.7\n%%EOF\n'));
        const queue: Array<ReturnType<IFakeWasmResponder>> = [
            { status: 'ok', output: encodeJsonResponse('[{"kind":"rect","x":12}]') },
            { status: 'ok', output: encodeJsonResponse('[{"kind":"unknown","x":12}]') },
        ];
        installFakePageOpsWasm(() => queue.shift()!);

        const { tryRunBrowserPageOpsWithWasm } = await import('@app/platform/browser-api/tryRunBrowserPageOpsWithWasm');
        const { BROWSER_PAGE_OPS_WORKER_RESULT_SCHEMAS } = await import('@contracts/browserPageOpsWorker');

        const valid = await tryRunBrowserPageOpsWithWasm('readPageDisplayList', { source, pageNumber: 2 });
        expect(valid).toEqual({ commands: [{ kind: 'rect', x: 12 }] });
        expect(v.safeParse(BROWSER_PAGE_OPS_WORKER_RESULT_SCHEMAS.readPageDisplayList, valid).success).toBe(true);

        const invalid = await tryRunBrowserPageOpsWithWasm('readPageDisplayList', { source, pageNumber: 2 });
        expect(invalid).toEqual({
            status: 'failed',
            error: { code: 'invalid-request', message: 'Page operation WASM returned malformed output' },
        });
        expect(
            v.safeParse(BROWSER_PAGE_OPS_WORKER_RESULT_SCHEMAS.readPageDisplayList, { commands: [{ kind: 'unknown', x: 12 }] }).success,
        ).toBe(false);
    });

    it('routes readPageDisplayList through browserPageOps.worker without transferables and rejects invalid worker requests', async () => {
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
        installFakePageOpsWasm(() => ({ status: 'ok', output: encodeJsonResponse('null') }));

        await import('@app/platform/browser-api/browserPageOps.worker');
        const onMessage = listeners.at(-1)!;

        await onMessage({
            data: {
                id: 41,
                type: 'readPageDisplayList',
                payload: { source, pageNumber: 4 },
            },
        } as MessageEvent<unknown>);

        expect(posted.at(-1)).toMatchObject({
            transfer: [],
            message: {
                id: 41,
                type: 'readPageDisplayList',
                ok: true,
                data: { commands: null },
            },
        });
        expect(source.log.wholeReads).toBe(0);

        await onMessage({
            data: {
                id: 42,
                type: 'readPageDisplayList',
                payload: { source, pageNumber: 0 },
            },
        } as MessageEvent<unknown>);

        expect(posted.at(-1)?.message).toMatchObject({
            id: 42,
            ok: false,
            error: 'Invalid browser page operation worker request',
        });
    });
});
