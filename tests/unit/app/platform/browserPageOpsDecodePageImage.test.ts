import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import {
    FILE_REQUEST_HEADER,
    OPERATION_CODES,
    REQUEST_MAGIC,
    REQUEST_VERSION_FILES,
    RESPONSE_JSON,
    RESPONSE_WRITTEN,
    WRITTEN_HEADER,
} from '@contracts/browserPageOpsWasm.generated';
import { PDF_PAGE_IMAGE_MAX_PIXELS } from '@contracts/pdfPageImage';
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
        return Promise.reject(new Error('decodePageImage must not read its source Blob whole'));
    }
}

function encodeWrittenFrame(options: { kind?: number; pageCount: number; length: number; reportText: string }) {
    const tail = new TextEncoder().encode(options.reportText);
    const frame = new Uint8Array(WRITTEN_HEADER.bytes + tail.byteLength);
    const view = new DataView(frame.buffer);
    view.setUint32(WRITTEN_HEADER.kind, options.kind ?? RESPONSE_WRITTEN, true);
    view.setUint32(WRITTEN_HEADER.pageCount, options.pageCount, true);
    view.setFloat64(WRITTEN_HEADER.length, options.length, true);
    frame.set(tail, WRITTEN_HEADER.bytes);
    return frame;
}

function decodedReport(overrides: Record<string, unknown> = {}) {
    return JSON.stringify({
        status: 'decoded',
        format: 'rgba8',
        width: 2,
        height: 2,
        byteLength: 16,
        isMask: false,
        hasAlpha: false,
        interpolate: false,
        compatibility: 'exact',
        ...overrides,
    });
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

function writeSinkChunk(host: IHostImports['evb_host'], memory: WebAssembly.Memory, bytes: Uint8Array, at: number, scratchPtr = 32768) {
    new Uint8Array(memory.buffer, scratchPtr, bytes.byteLength).set(bytes);
    return host.evb_host_sink_write(at, scratchPtr, bytes.byteLength);
}

describe('browserPageOps decodePageImage WASM transport', () => {
    beforeEach(() => {
        vi.resetModules();
        vi.unstubAllGlobals();
        stubFileReaderSync();
    });

    afterEach(() => {
        vi.unstubAllGlobals();
    });

    it('frames FileRequest op 53 with afterPage=0, sourceCount=1, pages=[], UTF-8 JSON without width/height, and reads by range', async () => {
        const pdfBytes = new TextEncoder().encode('%PDF-1.7\n1 0 obj\n<<>>\nendobj\n%%EOF\n');
        const source = new RangeTrackingBlob(pdfBytes);
        const rgba = Uint8Array.from({ length: 24 }, (_, index) => (index * 11) & 0xff);
        let capturedRequest: Uint8Array | null = null;

        installFakePageOpsWasm(({ request, host, memory }) => {
            capturedRequest = request;
            const scratchPtr = 32768;
            expect(host.evb_host_source_len(0)).toBe(pdfBytes.byteLength);
            expect(host.evb_host_source_read(0, 0, scratchPtr, 4)).toBe(0);
            expect(new TextDecoder().decode(new Uint8Array(memory.buffer, scratchPtr, 4))).toBe('%PDF');
            expect(writeSinkChunk(host, memory, rgba.subarray(0, 12), 0, scratchPtr)).toBe(0);
            expect(writeSinkChunk(host, memory, rgba.subarray(12, 24), 12, scratchPtr)).toBe(0);
            return {
                status: 'ok',
                output: encodeWrittenFrame({
                    pageCount: 1,
                    length: rgba.byteLength,
                    reportText: decodedReport({ width: 3, height: 2, byteLength: 24, compatibility: 'near' }),
                }),
            };
        });

        const { tryRunBrowserPageOpsWithWasm } = await import('@app/platform/browser-api/tryRunBrowserPageOpsWithWasm');
        const result = await tryRunBrowserPageOpsWithWasm('decodePageImage', {
            source,
            request: { pageNumber: 5, resource: 'Im0', width: 3, height: 2 },
        });

        expect(result).toEqual({ pixels: rgba });
        if ('pixels' in result && result.pixels !== null) {
            expect(result.pixels.byteOffset).toBe(0);
            expect(result.pixels.byteLength).toBe(result.pixels.buffer.byteLength);
        }
        expect(source.log.wholeReads).toBe(0);
        expect(source.log.slices.length).toBeGreaterThan(0);

        expect(capturedRequest).not.toBeNull();
        const request = capturedRequest!;
        expect(new TextDecoder().decode(request.subarray(0, 4))).toBe(REQUEST_MAGIC);
        const view = new DataView(request.buffer, request.byteOffset, request.byteLength);
        expect(view.getUint32(FILE_REQUEST_HEADER.version, true)).toBe(REQUEST_VERSION_FILES);
        expect(view.getUint32(FILE_REQUEST_HEADER.operation, true)).toBe(OPERATION_CODES.decodePageImageFile);
        expect(view.getUint32(FILE_REQUEST_HEADER.sourceCount, true)).toBe(1);
        expect(view.getUint32(FILE_REQUEST_HEADER.afterPage, true)).toBe(0);
        expect(view.getUint32(FILE_REQUEST_HEADER.pageCount, true)).toBe(0);

        const tailJson = JSON.parse(new TextDecoder().decode(request.subarray(FILE_REQUEST_HEADER.bytes))) as Record<string, unknown>;
        expect(tailJson).toEqual({ pageNumber: 5, resource: 'Im0', maxPixels: 6 });
        expect('width' in tailJson).toBe(false);
        expect('height' in tailJson).toBe(false);
    });

    it('accepts both exact and near compatibility, explicit unsupported iff 0 bytes and 0 pages, and preserves native failures', async () => {
        const source = new RangeTrackingBlob(new TextEncoder().encode('%PDF-1.7\n%%EOF\n'));
        const exactPixels = Uint8Array.from({ length: 16 }, (_, i) => i + 1);
        const nearPixels = Uint8Array.from({ length: 16 }, (_, i) => 255 - i);
        let step = 0;

        installFakePageOpsWasm(({ host, memory }) => {
            step += 1;
            if (step === 1) {
                expect(writeSinkChunk(host, memory, exactPixels, 0)).toBe(0);
                return {
                    status: 'ok',
                    output: encodeWrittenFrame({
                        pageCount: 1,
                        length: 16,
                        reportText: decodedReport({ compatibility: 'exact' }),
                    }),
                };
            }
            if (step === 2) {
                expect(writeSinkChunk(host, memory, nearPixels, 0)).toBe(0);
                return {
                    status: 'ok',
                    output: encodeWrittenFrame({
                        pageCount: 1,
                        length: 16,
                        reportText: decodedReport({ compatibility: 'near', isMask: true, hasAlpha: true, interpolate: true }),
                    }),
                };
            }
            if (step === 3) {
                return {
                    status: 'ok',
                    output: encodeWrittenFrame({
                        pageCount: 0,
                        length: 0,
                        reportText: JSON.stringify({ status: 'unsupported', reason: 'jbig2 symbol dictionary' }),
                    }),
                };
            }
            return {
                status: 'error',
                code: -4,
                envelope: { code: 'too-large', message: 'viewer image exceeds the requested pixel budget' },
            };
        });

        const { tryRunBrowserPageOpsWithWasm } = await import('@app/platform/browser-api/tryRunBrowserPageOpsWithWasm');
        const request = { pageNumber: 1, resource: 'Im1', width: 2, height: 2 };

        expect(await tryRunBrowserPageOpsWithWasm('decodePageImage', { source, request })).toEqual({ pixels: exactPixels });
        expect(await tryRunBrowserPageOpsWithWasm('decodePageImage', { source, request })).toEqual({ pixels: nearPixels });
        expect(await tryRunBrowserPageOpsWithWasm('decodePageImage', { source, request })).toEqual({ pixels: null });
        expect(await tryRunBrowserPageOpsWithWasm('decodePageImage', { source, request })).toEqual({
            status: 'failed',
            error: { code: 'too-large', message: 'viewer image exceeds the requested pixel budget' },
        });
        expect(source.log.wholeReads).toBe(0);
    });

    it('rejects malformed responses, dimension/byte/pageCount mismatches, bad formats, and non-zero unsupported payloads', async () => {
        const source = new RangeTrackingBlob(new TextEncoder().encode('%PDF-1.7\n%%EOF\n'));
        const fullPixels = new Uint8Array(32).fill(0xaa);
        const partialPixels = new Uint8Array(16).fill(0xbb);

        const cases: Array<IFakeWasmResponder> = [
            // Unsupported with non-zero bytes and pageCount=1
            ({ host, memory }) => {
                expect(writeSinkChunk(host, memory, new Uint8Array([1, 2, 3, 4]), 0)).toBe(0);
                return {
                    status: 'ok',
                    output: encodeWrittenFrame({
                        pageCount: 1,
                        length: 4,
                        reportText: JSON.stringify({ status: 'unsupported', reason: 'wrote stray bytes' }),
                    }),
                };
            },
            // Unsupported with 0 bytes but pageCount=1
            () => ({
                status: 'ok',
                output: encodeWrittenFrame({
                    pageCount: 1,
                    length: 0,
                    reportText: JSON.stringify({ status: 'unsupported', reason: 'bad pageCount' }),
                }),
            }),
            // Unsupported with 0 bytes but non-zero header length
            () => ({
                status: 'ok',
                output: encodeWrittenFrame({
                    pageCount: 0,
                    length: 4,
                    reportText: JSON.stringify({ status: 'unsupported', reason: 'bad header length' }),
                }),
            }),
            // Decoded with pageCount=0
            ({ host, memory }) => {
                expect(writeSinkChunk(host, memory, fullPixels, 0)).toBe(0);
                return {
                    status: 'ok',
                    output: encodeWrittenFrame({
                        pageCount: 0,
                        length: 32,
                        reportText: decodedReport({ width: 4, height: 2, byteLength: 32 }),
                    }),
                };
            },
            // Decoded with pageCount=2
            ({ host, memory }) => {
                expect(writeSinkChunk(host, memory, fullPixels, 0)).toBe(0);
                return {
                    status: 'ok',
                    output: encodeWrittenFrame({
                        pageCount: 2,
                        length: 32,
                        reportText: decodedReport({ width: 4, height: 2, byteLength: 32 }),
                    }),
                };
            },
            // Transposed dimensions (2x4 instead of requested 4x2, same byte count)
            ({ host, memory }) => {
                expect(writeSinkChunk(host, memory, fullPixels, 0)).toBe(0);
                return {
                    status: 'ok',
                    output: encodeWrittenFrame({
                        pageCount: 1,
                        length: 32,
                        reportText: decodedReport({ width: 2, height: 4, byteLength: 32 }),
                    }),
                };
            },
            // Report byteLength mismatch
            ({ host, memory }) => {
                expect(writeSinkChunk(host, memory, fullPixels, 0)).toBe(0);
                return {
                    status: 'ok',
                    output: encodeWrittenFrame({
                        pageCount: 1,
                        length: 32,
                        reportText: decodedReport({ width: 4, height: 2, byteLength: 28 }),
                    }),
                };
            },
            // Sink received fewer bytes than width*height*4
            ({ host, memory }) => {
                expect(writeSinkChunk(host, memory, partialPixels, 0)).toBe(0);
                return {
                    status: 'ok',
                    output: encodeWrittenFrame({
                        pageCount: 1,
                        length: 16,
                        reportText: decodedReport({ width: 4, height: 2, byteLength: 32 }),
                    }),
                };
            },
            // Non-rgba8 format
            ({ host, memory }) => {
                expect(writeSinkChunk(host, memory, fullPixels, 0)).toBe(0);
                return {
                    status: 'ok',
                    output: encodeWrittenFrame({
                        pageCount: 1,
                        length: 32,
                        reportText: decodedReport({ width: 4, height: 2, byteLength: 32, format: 'rgb8' }),
                    }),
                };
            },
            // Unknown compatibility value
            ({ host, memory }) => {
                expect(writeSinkChunk(host, memory, fullPixels, 0)).toBe(0);
                return {
                    status: 'ok',
                    output: encodeWrittenFrame({
                        pageCount: 1,
                        length: 32,
                        reportText: decodedReport({ width: 4, height: 2, byteLength: 32, compatibility: 'approx' }),
                    }),
                };
            },
            // Unexpected extra report field
            ({ host, memory }) => {
                expect(writeSinkChunk(host, memory, fullPixels, 0)).toBe(0);
                return {
                    status: 'ok',
                    output: encodeWrittenFrame({
                        pageCount: 1,
                        length: 32,
                        reportText: decodedReport({ width: 4, height: 2, byteLength: 32, extra: true }),
                    }),
                };
            },
            // Corrupt JSON tail
            () => ({
                status: 'ok',
                output: encodeWrittenFrame({ pageCount: 0, length: 0, reportText: '{corrupt' }),
            }),
            // Empty report tail
            () => ({
                status: 'ok',
                output: encodeWrittenFrame({ pageCount: 0, length: 0, reportText: '' }),
            }),
            // Wrong response kind
            () => ({
                status: 'ok',
                output: encodeWrittenFrame({
                    kind: RESPONSE_JSON,
                    pageCount: 0,
                    length: 0,
                    reportText: JSON.stringify({ status: 'unsupported', reason: 'wrong kind' }),
                }),
            }),
            // Truncated header
            () => ({
                status: 'ok',
                output: new Uint8Array([RESPONSE_WRITTEN, 0, 0, 0]),
            }),
        ];

        installFakePageOpsWasm((context) => cases.shift()!(context));
        const { tryRunBrowserPageOpsWithWasm } = await import('@app/platform/browser-api/tryRunBrowserPageOpsWithWasm');

        const count = cases.length;
        for (let index = 0; index < count; index += 1) {
            expect(
                await tryRunBrowserPageOpsWithWasm('decodePageImage', {
                    source,
                    request: { pageNumber: 1, resource: 'Im0', width: 4, height: 2 },
                }),
            ).toEqual({
                status: 'failed',
                error: { code: 'invalid-request', message: 'Page operation WASM returned malformed output' },
            });
        }
        expect(cases).toHaveLength(0);
        expect(source.log.wholeReads).toBe(0);
    });

    it('enforces the bounded sink ceiling and rejects sink reads or missing FileReaderSync without whole-Blob reads', async () => {
        const source = new RangeTrackingBlob(new TextEncoder().encode('%PDF-1.7\n%%EOF\n'));
        let mode: 'overflow' | 'read' | 'negative-offset' = 'overflow';
        let sinkStatus = 0;

        installFakePageOpsWasm(({ host, memory }) => {
            if (mode === 'overflow') {
                // Request is 2x2 => 16 bytes max; writing 20 bytes exceeds budget.
                sinkStatus = writeSinkChunk(host, memory, new Uint8Array(20), 0);
            } else if (mode === 'read') {
                sinkStatus = host.evb_host_sink_read(0, 32768, 4);
            } else {
                sinkStatus = writeSinkChunk(host, memory, new Uint8Array(4), -1);
            }
            return {
                status: 'ok',
                output: encodeWrittenFrame({
                    pageCount: 0,
                    length: 0,
                    reportText: JSON.stringify({ status: 'unsupported', reason: 'aborted' }),
                }),
            };
        });

        const { tryRunBrowserPageOpsWithWasm } = await import('@app/platform/browser-api/tryRunBrowserPageOpsWithWasm');
        const payload = { source, request: { pageNumber: 1, resource: 'Im0', width: 2, height: 2 } };

        await expect(tryRunBrowserPageOpsWithWasm('decodePageImage', payload)).rejects.toThrow('exceeds its budget');
        expect(sinkStatus).toBe(-1);

        mode = 'read';
        await expect(tryRunBrowserPageOpsWithWasm('decodePageImage', payload)).rejects.toThrow('reads nothing back');
        expect(sinkStatus).toBe(-1);

        mode = 'negative-offset';
        await expect(tryRunBrowserPageOpsWithWasm('decodePageImage', payload)).rejects.toThrow('invalid offset');
        expect(sinkStatus).toBe(-1);

        // Without FileReaderSync (main thread), refuse immediately and never read Blob whole.
        vi.stubGlobal('FileReaderSync', undefined);
        expect(await tryRunBrowserPageOpsWithWasm('decodePageImage', payload)).toEqual({
            status: 'failed',
            error: {
                code: 'invalid-request',
                message: 'A range-backed decoded page image requires FileReaderSync inside a worker',
            },
        });
        expect(source.log.wholeReads).toBe(0);
    });

    it('transfers decoded pixel buffers in browserPageOps.worker, sends no transferables for null, and rejects invalid requests', async () => {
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

        const pixels = Uint8Array.from([255, 0, 0, 255, 0, 255, 0, 128, 0, 0, 255, 255, 10, 20, 30, 40]);
        let callIndex = 0;
        installFakePageOpsWasm(({ host, memory }) => {
            callIndex += 1;
            if (callIndex === 1) {
                expect(writeSinkChunk(host, memory, pixels, 0)).toBe(0);
                return {
                    status: 'ok',
                    output: encodeWrittenFrame({
                        pageCount: 1,
                        length: pixels.byteLength,
                        reportText: decodedReport(),
                    }),
                };
            }
            return {
                status: 'ok',
                output: encodeWrittenFrame({
                    pageCount: 0,
                    length: 0,
                    reportText: JSON.stringify({ status: 'unsupported', reason: 'cmyk' }),
                }),
            };
        });

        await import('@app/platform/browser-api/browserPageOps.worker');
        const onMessage = listeners.at(-1)!;

        // Decoded image transfers its exact pixels.buffer
        await onMessage({
            data: {
                id: 51,
                type: 'decodePageImage',
                payload: {
                    source,
                    request: { pageNumber: 2, resource: 'Im0', width: 2, height: 2 },
                },
            },
        } as MessageEvent<unknown>);

        const decodedPost = posted.at(-1)!;
        const decodedMessage = decodedPost.message as {
            id: number;
            type: string;
            ok: boolean;
            data: { pixels: Uint8Array };
        };
        expect(decodedMessage).toMatchObject({
            id: 51,
            type: 'decodePageImage',
            ok: true,
        });
        expect(decodedMessage.data.pixels).toEqual(pixels);
        expect(decodedPost.transfer).toEqual([decodedMessage.data.pixels.buffer]);
        expect(decodedMessage.data.pixels.byteOffset).toBe(0);
        expect(decodedMessage.data.pixels.byteLength).toBe(decodedMessage.data.pixels.buffer.byteLength);

        // Unsupported image posts {pixels: null} with no transferables
        await onMessage({
            data: {
                id: 52,
                type: 'decodePageImage',
                payload: {
                    source,
                    request: { pageNumber: 2, resource: 'Im1', width: 2, height: 2 },
                },
            },
        } as MessageEvent<unknown>);

        expect(posted.at(-1)).toMatchObject({
            transfer: [],
            message: {
                id: 52,
                type: 'decodePageImage',
                ok: true,
                data: { pixels: null },
            },
        });

        // Invalid worker requests (pixel budget overflow, zero page, empty resource) are rejected
        for (const badRequest of [
            { pageNumber: 0, resource: 'Im0', width: 2, height: 2 },
            { pageNumber: 1, resource: '', width: 2, height: 2 },
            { pageNumber: 1, resource: 'Im0', width: 4097, height: 4097 },
            {
                pageNumber: 1,
                resource: 'Im0',
                width: Math.sqrt(PDF_PAGE_IMAGE_MAX_PIXELS) + 1,
                height: Math.sqrt(PDF_PAGE_IMAGE_MAX_PIXELS),
            },
        ]) {
            await onMessage({
                data: {
                    id: 53,
                    type: 'decodePageImage',
                    payload: { source, request: badRequest },
                },
            } as MessageEvent<unknown>);

            expect(posted.at(-1)?.message).toMatchObject({
                id: 53,
                ok: false,
                error: 'Invalid browser page operation worker request',
            });
        }

        expect(source.log.wholeReads).toBe(0);
    });
});
