import { EventEmitter } from 'node:events';
import { readdirSync } from 'node:fs';
import { mkdtemp, rm, writeFile } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import * as v from 'valibot';
import { afterAll, afterEach, beforeAll, beforeEach, describe, expect, it, vi } from 'vitest';
import {
    BYTES_HEADER,
    FILE_REQUEST_HEADER,
    OPERATION_CODES,
    REQUEST_MAGIC,
    REQUEST_VERSION_FILES,
    RESPONSE_JSON,
    RESPONSE_WRITTEN,
    WRITTEN_HEADER,
} from '@contracts/browserPageOpsWasm.generated';
import { getDesktopPageOpsSessionAffinity, type TDesktopPageOpsRequest } from '@contracts/desktopPdfPageOps';
import {
    PDF_OCR_TEXT_VISIBILITY_FORMAT,
    PDF_OCR_TEXT_VISIBILITY_REPORT_MAX_BYTES,
    PDF_OCR_TEXT_VISIBILITY_REPORT_SCHEMA,
    PDF_OCR_TEXT_VISIBILITY_SCHEMA_VERSION,
} from '@contracts/pdfOcrTextVisibility';
import {
    PDF_VIEWER_DATA_MAX_JSON_BYTES,
    PDF_VIEWER_DATA_SCHEMA,
    type TPdfViewerData,
    type TPdfViewerQuery,
} from '@contracts/pdfViewerData';
import { openCommandCancellationScope } from '@electron/native-tools/commandCancellationScope';
import {
    setDesktopWasmOpenLaneForTests,
    type IDesktopWasmLaneHandle,
    type TDesktopWasmEngineFamily,
} from '@electron/native-tools/desktopWasmWorkerPool';
import {
    PAGE_OPS_WASM_RESOURCES,
    resolvePageOpsWasmResources,
    runDesktopPageOpsWasm,
    shutdownPdfPageOpsWorkers,
} from '@electron/native-tools/pdfPageOpsWorkerClient';
import {
    decodeDesktopEngineHostEvent,
    decodeDesktopEngineHostRequest,
    isBoundedDesktopEnginePlainData,
    type IDesktopEngineLaneStartDescriptor,
} from '@electron/utils/desktopEngineHostProtocol';
import { getDesktopPageOpsWriteTarget, PdfPageOpsNativeError, type IDesktopPageOpsHostOptions } from '@node-runtime/pdfPageOpsHost';
import {
    executeDesktopPageOpsRequest,
    PDF_VIEWER_DATA_MAX_RESPONSE_BYTES,
    type IHostIoContext,
    type IPdfPageOpsWasmRunner,
} from '@node-runtime/pdfPageOpsWasmRunner';
import type * as TAppTempDir from '@electron/utils/appTempDir';
import type * as TJobBrokerModule from '@electron/resources/jobBroker';
import type * as TRunnerModule from '@node-runtime/pdfPageOpsWasmRunner';

const mocks = vi.hoisted(() => ({
    appTempDir: '',
    configuredBroker: null as TJobBrokerModule.JobBroker | null,
    workerPort: null as EventEmitter | null,
    workerPostMessage: vi.fn<(reply: Record<string, unknown>) => void>(),
    workerRunFileRequest: null as
        | ((request: Uint8Array, io: IHostIoContext, options?: { wipeInput?: boolean; maxOutputBytes?: number }) => Uint8Array<ArrayBuffer>)
        | null,
}));

vi.mock('node:worker_threads', async (importOriginal) => {
    const actual = await importOriginal<typeof import('node:worker_threads')>();
    const { EventEmitter: Port } = await import('node:events');
    mocks.workerPort = new Port();
    return {
        ...actual,
        parentPort: Object.assign(mocks.workerPort, { postMessage: mocks.workerPostMessage }),
        workerData: { kind: 'page-ops', wasmModule: {} as WebAssembly.Module },
    };
});

vi.mock('@node-runtime/pdfPageOpsWasmRunner', async (importOriginal) => {
    const actual = await importOriginal<typeof TRunnerModule>();
    return {
        ...actual,
        createPdfPageOpsWasmRunner: () => ({
            runFileRequest(
                request: Uint8Array,
                io: IHostIoContext,
                options?: { wipeInput?: boolean; maxOutputBytes?: number },
            ): Uint8Array<ArrayBuffer> {
                if (!mocks.workerRunFileRequest) {
                    throw new Error('Unexpected worker runFileRequest call');
                }
                return mocks.workerRunFileRequest(request, io, options);
            },
            viewerSessionId: () => 0,
            runRawRequest() {
                throw new Error('Unexpected raw request');
            },
            maybeRecycle: () => undefined,
            dispose: () => undefined,
            memoryBytes: () => 64 * 1024,
            beginRequestMemorySample: () => undefined,
            readRequestMemorySample: () => ({
                peakLinearBytes: 64 * 1024,
                retainedLinearBytes: 64 * 1024,
                generation: 1,
                scope: 'page-ops' as const,
            }),
            readWorkerMemoryDisposition: () => ({
                peakLinearBytes: 64 * 1024,
                retainedLinearBytes: 64 * 1024,
                generation: 1,
                scope: 'page-ops' as const,
                retirementLimitBytes: 128 * 1024 * 1024,
                retireWorker: false,
            }),
        }),
    };
});

vi.mock('@electron/utils/appTempDir', async (importOriginal) => ({
    ...(await importOriginal<typeof TAppTempDir>()),
    getAppTempDir: () => mocks.appTempDir,
}));

vi.mock('@electron/resources/jobBroker', async (importOriginal) => {
    const actual = await importOriginal<typeof TJobBrokerModule>();
    return {
        ...actual,
        getConfiguredMainJobBroker: () => mocks.configuredBroker,
    };
});

const textEncoder = new TextEncoder();
const textDecoder = new TextDecoder();

const SAMPLE_PAGE_DATA: TPdfViewerData = {
    kind: 'page',
    pageNumber: 3,
    ref: { num: 19, gen: 0 },
    view: [0, 0, 595.28, 841.89],
    rotation: 90,
    userUnit: 1,
    hasAnnotations: true,
    hasStructure: false,
};

const QUERY_REPLY_PAIRS: ReadonlyArray<{ query: TPdfViewerQuery; reply: TPdfViewerData }> = [
    { query: { kind: 'document' }, reply: { kind: 'document', pageCount: 12, hasLabels: true, hasDestinations: true } },
    { query: { kind: 'page', pageNumber: 3 }, reply: SAMPLE_PAGE_DATA },
    { query: { kind: 'labels' }, reply: { kind: 'labels', labels: ['i', 'ii', '1'] } },
    {
        query: { kind: 'labelRanges' },
        reply: {
            kind: 'labelRanges',
            ranges: [
                { pageIndex: 0, style: 'r' },
                { pageIndex: 2, style: 'D', prefix: 'Ch-', start: 1 },
            ],
        },
    },
    {
        query: { kind: 'destination', name: 'chapter-1' },
        reply: { kind: 'destination', destination: [{ num: 7, gen: 0 }, { name: 'XYZ' }, 0, 720, null] },
    },
    { query: { kind: 'pageIndex', ref: { num: 7, gen: 0 } }, reply: { kind: 'pageIndex', pageIndex: 2 } },
    {
        query: { kind: 'text', pageNumber: 1, options: { includeMarkedContent: true, textBox: 'view' } },
        reply: {
            kind: 'text',
            content: {
                items: [
                    { type: 'beginMarkedContent', tag: 'P' },
                    {
                        str: 'Привет 漢字 📄',
                        dir: 'ltr',
                        transform: [12, 0, 0, 12, 72, 700],
                        width: 84,
                        height: 12,
                        fontName: 'F1',
                        hasEOL: true,
                    },
                    { type: 'endMarkedContent' },
                ],
                styles: { F1: { fontFamily: 'sans-serif', ascent: 0.8, descent: -0.2 } },
                lang: 'ru',
            },
        },
    },
];

function encodeJsonReply(payload: Uint8Array | string): Uint8Array<ArrayBuffer> {
    const body = typeof payload === 'string' ? textEncoder.encode(payload) : payload;
    const buffer = new Uint8Array(new ArrayBuffer(BYTES_HEADER.bytes + body.byteLength));
    const view = new DataView(buffer.buffer);
    view.setUint32(BYTES_HEADER.kind, RESPONSE_JSON, true);
    view.setUint32(BYTES_HEADER.dataLength, body.byteLength, true);
    buffer.set(body, BYTES_HEADER.bytes);
    return buffer;
}

function createMockRunner(
    runFileRequest: (
        request: Uint8Array,
        io: IHostIoContext,
        options?: { wipeInput?: boolean; maxOutputBytes?: number },
    ) => Uint8Array<ArrayBuffer>,
): IPdfPageOpsWasmRunner {
    return {
        runFileRequest,
        viewerSessionId: () => 0,
        runRawRequest: () => {
            throw new Error('Unexpected raw request');
        },
        maybeRecycle: () => undefined,
        dispose: () => undefined,
        memoryBytes: () => 64 * 1024,
        beginRequestMemorySample: () => undefined,
        readRequestMemorySample: () => ({
            peakLinearBytes: 64 * 1024,
            retainedLinearBytes: 64 * 1024,
            generation: 1,
            scope: 'page-ops',
        }),
        readWorkerMemoryDisposition: () => ({
            peakLinearBytes: 64 * 1024,
            retainedLinearBytes: 64 * 1024,
            generation: 1,
            scope: 'page-ops',
            retirementLimitBytes: 128 * 1024 * 1024,
            retireWorker: false,
        }),
    };
}

interface ICapturedWireMessage {
    id: number;
    request?: TDesktopPageOpsRequest;
    host: IDesktopPageOpsHostOptions & Record<string, unknown>;
}

function createFakeWorkerLane(onMessage: (message: ICapturedWireMessage, emit: (reply: Record<string, unknown>) => void) => void): {
    openLane: (family: TDesktopWasmEngineFamily, start: IDesktopEngineLaneStartDescriptor) => IDesktopWasmLaneHandle;
    messages: ICapturedWireMessage[];
    terminateCount: () => number;
} {
    const messages: ICapturedWireMessage[] = [];
    let terminates = 0;

    const openLane = (): IDesktopWasmLaneHandle => {
        const emitter = new EventEmitter();
        const exitDeferred = Promise.withResolvers<number>();
        let exited = false;

        const finish = (code: number) => {
            if (exited) {
                return;
            }
            exited = true;
            exitDeferred.resolve(code);
            emitter.emit('exit', code);
        };

        return {
            ready: Promise.resolve(),
            failure: undefined,
            get exited() {
                return exited;
            },
            exitProof: exitDeferred.promise,
            postMessage(raw: unknown) {
                const message = raw as ICapturedWireMessage;
                messages.push(message);
                queueMicrotask(() => {
                    if (exited) {
                        return;
                    }
                    onMessage(message, (reply) => {
                        if (exited) {
                            return;
                        }
                        emitter.emit('message', {
                            peakLinearBytes: 64 * 1024,
                            retainedLinearBytes: 64 * 1024,
                            generation: 1,
                            scope: 'page-ops',
                            retirementLimitBytes: 128 * 1024 * 1024,
                            retireWorker: false,
                            ...reply,
                        });
                    });
                });
            },
            terminate() {
                terminates += 1;
                finish(0);
                return exitDeferred.promise;
            },
            on(event, listener) {
                emitter.on(event, listener as (...args: unknown[]) => void);
                return this;
            },
            off(event, listener) {
                emitter.off(event, listener as (...args: unknown[]) => void);
                return this;
            },
            once(event, listener) {
                emitter.once(event, listener as (...args: unknown[]) => void);
                return this;
            },
            removeAllListeners(event) {
                emitter.removeAllListeners(event);
                return this;
            },
        };
    };

    return {
        openLane,
        messages,
        terminateCount: () => terminates,
    };
}

describe('desktop PageOps readViewerData runner transport', () => {
    let dir = '';
    let inputPath = '';

    beforeEach(async () => {
        dir = await mkdtemp(join(tmpdir(), 'evb-viewer-data-runner-'));
        inputPath = join(dir, 'sample.pdf');
        await writeFile(inputPath, '%PDF-1.7\n%%EOF\n');
    });

    afterEach(async () => {
        await rm(dir, { recursive: true, force: true });
    });

    it('encodes op 54 with sourceCount=1, afterPage=0, pages=[], UTF-8 JSON tail, no sink, and decodes all variants plus unsupported', () => {
        const frames: Array<{
            magic: string;
            version: number;
            operation: number;
            sourceCount: number;
            afterPage: number;
            pageCount: number;
            tailText: string;
            hasSink: boolean;
            sourceLen: number | null;
            maxOutputBytes: number | undefined;
        }> = [];
        let replyBody = '';
        const runner = createMockRunner((frame, io, options) => {
            const view = new DataView(frame.buffer, frame.byteOffset, frame.byteLength);
            frames.push({
                magic: textDecoder.decode(frame.subarray(FILE_REQUEST_HEADER.magic, FILE_REQUEST_HEADER.version)),
                version: view.getUint32(FILE_REQUEST_HEADER.version, true),
                operation: view.getUint32(FILE_REQUEST_HEADER.operation, true),
                sourceCount: view.getUint32(FILE_REQUEST_HEADER.sourceCount, true),
                afterPage: view.getUint32(FILE_REQUEST_HEADER.afterPage, true),
                pageCount: view.getUint32(FILE_REQUEST_HEADER.pageCount, true),
                tailText: textDecoder.decode(frame.subarray(FILE_REQUEST_HEADER.bytes)),
                hasSink: io.sink !== null,
                sourceLen: io.sources[0]?.len ?? null,
                maxOutputBytes: options?.maxOutputBytes,
            });
            return encodeJsonReply(replyBody);
        });

        for (const { query, reply } of QUERY_REPLY_PAIRS) {
            const request: TDesktopPageOpsRequest<'readViewerData'> = { kind: 'readViewerData', inputPath, query };
            expect(getDesktopPageOpsWriteTarget(request)).toBeNull();
            expect(getDesktopPageOpsSessionAffinity(request)).toBeNull();
            expect(resolvePageOpsWasmResources(request)).toEqual(PAGE_OPS_WASM_RESOURCES);

            replyBody = JSON.stringify(reply);
            expect(executeDesktopPageOpsRequest(runner, request)).toEqual(reply);
        }

        replyBody = JSON.stringify({ kind: 'unsupported' });
        expect(executeDesktopPageOpsRequest(runner, { kind: 'readViewerData', inputPath, query: { kind: 'page', pageNumber: 9 } })).toEqual(
            {
                kind: 'unsupported',
            },
        );

        expect(frames[1]).toEqual({
            magic: REQUEST_MAGIC,
            version: REQUEST_VERSION_FILES,
            operation: OPERATION_CODES.readViewerData,
            sourceCount: 1,
            afterPage: 0,
            pageCount: 0,
            tailText: JSON.stringify({ kind: 'page', pageNumber: 3 }),
            hasSink: false,
            sourceLen: 15,
            maxOutputBytes: PDF_VIEWER_DATA_MAX_RESPONSE_BYTES,
        });
        expect(OPERATION_CODES.readViewerData).toBe(54);
    });

    it('enforces the 1 MiB + header JSON ceiling and honors tighter caller bounds', () => {
        const prefix = '{"kind":"unsupported"';
        const exactMaxJson = `${prefix}${' '.repeat(PDF_VIEWER_DATA_MAX_JSON_BYTES - prefix.length - 1)}}`;
        expect(Buffer.byteLength(exactMaxJson, 'utf8')).toBe(PDF_VIEWER_DATA_MAX_JSON_BYTES);
        expect(
            executeDesktopPageOpsRequest(
                createMockRunner(() => encodeJsonReply(exactMaxJson)),
                { kind: 'readViewerData', inputPath, query: { kind: 'document' } },
            ),
        ).toEqual({ kind: 'unsupported' });

        const oversizedBytes = new Uint8Array(PDF_VIEWER_DATA_MAX_JSON_BYTES + 1).fill(0xff);
        expect(() =>
            executeDesktopPageOpsRequest(
                createMockRunner(() => encodeJsonReply(oversizedBytes)),
                { kind: 'readViewerData', inputPath, query: { kind: 'document' } },
                { maxResponseBytes: PDF_VIEWER_DATA_MAX_JSON_BYTES * 4 },
            ),
        ).toThrow(expect.objectContaining({ code: 'too-large' }));

        let observedLimit: number | undefined;
        const tightRunner = createMockRunner((_frame, _io, options) => {
            observedLimit = options?.maxOutputBytes;
            return encodeJsonReply(Uint8Array.of(0xff, 0xff, 0xff));
        });
        expect(() =>
            executeDesktopPageOpsRequest(
                tightRunner,
                { kind: 'readViewerData', inputPath, query: { kind: 'document' } },
                { maxResponseBytes: 2 },
            ),
        ).toThrow(expect.objectContaining({ code: 'too-large' }));
        expect(observedLimit).toBe(2 + BYTES_HEADER.bytes);
    });

    it('rejects invalid queries, bad envelopes, invalid UTF-8, schema-invalid payloads, and mismatched kind or pageNumber', () => {
        let called = false;
        const neverCalled = createMockRunner(() => {
            called = true;
            return encodeJsonReply('{"kind":"unsupported"}');
        });
        for (const badQuery of [
            { kind: 'page', pageNumber: 0 },
            { kind: 'page', pageNumber: 0x1_0000_0000 },
            { kind: 'document', extra: 1 },
            { kind: 'destination', name: 'a'.repeat(65_536) },
        ]) {
            expect(() =>
                executeDesktopPageOpsRequest(neverCalled, { kind: 'readViewerData', inputPath, query: badQuery as TPdfViewerQuery }),
            ).toThrow(expect.objectContaining({ code: 'invalid-request' }));
        }
        expect(called).toBe(false);

        const wrongEnvelope = new Uint8Array(new ArrayBuffer(WRITTEN_HEADER.bytes));
        new DataView(wrongEnvelope.buffer).setUint32(WRITTEN_HEADER.kind, RESPONSE_WRITTEN, true);
        expect(() =>
            executeDesktopPageOpsRequest(
                createMockRunner(() => wrongEnvelope),
                { kind: 'readViewerData', inputPath, query: { kind: 'document' } },
            ),
        ).toThrow(expect.objectContaining({ code: 'invalid-request' }));

        for (const badPayload of [
            Uint8Array.of(0xff, 0xfe),
            '{not-json',
            'null',
            '{"kind":"document","pageCount":0,"hasLabels":false,"hasDestinations":false}',
            JSON.stringify({ ...SAMPLE_PAGE_DATA, rotation: 45 }),
            JSON.stringify({ ...SAMPLE_PAGE_DATA, extra: true }),
        ]) {
            expect(() =>
                executeDesktopPageOpsRequest(
                    createMockRunner(() => encodeJsonReply(badPayload)),
                    { kind: 'readViewerData', inputPath, query: { kind: 'page', pageNumber: 3 } },
                ),
            ).toThrow(expect.objectContaining({ code: 'invalid-request' }));
        }

        // Wrong response variant for query kind.
        expect(() =>
            executeDesktopPageOpsRequest(
                createMockRunner(() => encodeJsonReply(JSON.stringify({ kind: 'labels', labels: null }))),
                { kind: 'readViewerData', inputPath, query: { kind: 'document' } },
            ),
        ).toThrow(expect.objectContaining({ code: 'invalid-request' }));

        // Mismatched pageNumber for page query.
        expect(() =>
            executeDesktopPageOpsRequest(
                createMockRunner(() => encodeJsonReply(JSON.stringify({ ...SAMPLE_PAGE_DATA, pageNumber: 4 }))),
                { kind: 'readViewerData', inputPath, query: { kind: 'page', pageNumber: 3 } },
            ),
        ).toThrow(expect.objectContaining({ code: 'invalid-request' }));

        // Propagates native WASM errors.
        expect(() =>
            executeDesktopPageOpsRequest(
                createMockRunner(() => {
                    throw new PdfPageOpsNativeError('encrypted', 'Encrypted PDF');
                }),
                { kind: 'readViewerData', inputPath, query: { kind: 'document' } },
            ),
        ).toThrow(expect.objectContaining({ code: 'encrypted' }));
    });
});

describe('desktop PageOps worker client readViewerData transport', () => {
    const CHUNK_MAX_CHARS = 256 * 1024;
    const TOTAL_MAX_CHARS = PDF_VIEWER_DATA_MAX_JSON_BYTES * 2;
    let tempDir = '';
    let inputPath = '';

    beforeAll(async () => {
        await import('@electron/native-tools/pdfPageOpsWorker');
    });

    afterAll(() => {
        mocks.workerPort?.removeAllListeners();
    });

    beforeEach(async () => {
        tempDir = await mkdtemp(join(tmpdir(), 'evb-viewer-data-client-'));
        inputPath = join(tempDir, 'sample.pdf');
        await writeFile(inputPath, '%PDF-1.7\n%%EOF\n');
        mocks.appTempDir = tempDir;
        mocks.configuredBroker = null;
        mocks.workerPostMessage.mockReset();
        mocks.workerRunFileRequest = null;
    });

    afterEach(async () => {
        await shutdownPdfPageOpsWorkers();
        setDesktopWasmOpenLaneForTests(null);
        mocks.configuredBroker = null;
        mocks.workerRunFileRequest = null;
        await rm(tempDir, { recursive: true, force: true });
    });

    function createRealWorkerRoundtripLane() {
        const replies: Array<Record<string, unknown>> = [];
        const lane = createFakeWorkerLane((message, emit) => {
            expect(decodeDesktopEngineHostRequest({ type: 'run', lane: 1, requestId: message.id, message })).not.toBeNull();
            mocks.workerPostMessage.mockImplementationOnce((workerReply) => {
                replies.push(workerReply);
                expect(
                    decodeDesktopEngineHostEvent({ type: 'reply', lane: 1, requestId: message.id, message: workerReply }),
                ).not.toBeNull();
                emit(workerReply);
            });
            mocks.workerPort!.emit('message', message);
        });
        return { lane, replies };
    }

    it('roundtrips inline and unsupported viewer data through the real worker and production protocol without staging files', async () => {
        let replyBody = JSON.stringify(SAMPLE_PAGE_DATA);
        mocks.workerRunFileRequest = () => encodeJsonReply(replyBody);
        const { lane, replies } = createRealWorkerRoundtripLane();
        setDesktopWasmOpenLaneForTests(lane.openLane);

        const result = await runDesktopPageOpsWasm(
            '/wasm/evb-pdf-page-ops.wasm',
            { kind: 'readViewerData', inputPath, query: { kind: 'page', pageNumber: 3 } },
            { maxResponseBytes: PDF_VIEWER_DATA_MAX_JSON_BYTES },
        );
        expect(result).toEqual(SAMPLE_PAGE_DATA);
        expect((replies[0]!.data as { viewerDataJsonChunks: string[] }).viewerDataJsonChunks).toEqual([JSON.stringify(SAMPLE_PAGE_DATA)]);

        replyBody = JSON.stringify({ kind: 'unsupported' });
        expect(
            await runDesktopPageOpsWasm('/wasm/evb-pdf-page-ops.wasm', {
                kind: 'readViewerData',
                inputPath,
                query: { kind: 'document' },
            }),
        ).toEqual({ kind: 'unsupported' });

        expect(readdirSync(tempDir)).toEqual(['sample.pdf']);
    });

    it('roundtrips large >256 KiB Unicode text content as <=256 KiB JSON chunks accepted by desktopEngineHostProtocol', async () => {
        const unicodeSnippets = [
            'Кириллица и типографика — строка ',
            '日本語のテキストと漢字テスト ',
            'العربية والنص المختلط ',
            'Emoji surrogate pair boundary 📄🔥🚀𝄞 ',
        ] as const;
        const largeTextData: TPdfViewerData = {
            kind: 'text',
            content: {
                items: Array.from({ length: 2_600 }, (_, index) => ({
                    str: `${unicodeSnippets[index % unicodeSnippets.length]}${index}`,
                    dir: index % 4 === 2 ? ('rtl' as const) : ('ltr' as const),
                    transform: [11, 0, 0, 11, 72, 700 - (index % 600)] as [number, number, number, number, number, number],
                    width: 120.5,
                    height: 11,
                    fontName: 'F0',
                    hasEOL: index % 5 === 0,
                })),
                styles: { F0: { fontFamily: 'sans-serif', ascent: 0.85, descent: -0.15 } },
                lang: 'mul',
            },
        };
        expect(v.safeParse(PDF_VIEWER_DATA_SCHEMA, largeTextData).success).toBe(true);
        const rawJson = JSON.stringify(largeTextData);
        expect(rawJson.length).toBeGreaterThan(CHUNK_MAX_CHARS);
        expect(Buffer.byteLength(rawJson, 'utf8')).toBeLessThan(PDF_VIEWER_DATA_MAX_JSON_BYTES);
        expect(isBoundedDesktopEnginePlainData({ id: 1, kind: 'readViewerData', ok: true, data: largeTextData })).toBe(false);

        mocks.workerRunFileRequest = () => encodeJsonReply(rawJson);
        const { lane, replies } = createRealWorkerRoundtripLane();
        setDesktopWasmOpenLaneForTests(lane.openLane);

        const result = await runDesktopPageOpsWasm('/wasm/evb-pdf-page-ops.wasm', {
            kind: 'readViewerData',
            inputPath,
            query: { kind: 'text', pageNumber: 1, options: {} },
        });
        expect(result).toEqual(largeTextData);

        const chunks = (replies[0]!.data as { viewerDataJsonChunks: string[] }).viewerDataJsonChunks;
        expect(chunks.length).toBeGreaterThan(1);
        for (const chunk of chunks) {
            expect(chunk.length).toBeGreaterThan(0);
            expect(chunk.length).toBeLessThanOrEqual(CHUNK_MAX_CHARS);
        }
        expect(readdirSync(tempDir)).toEqual(['sample.pdf']);
    });

    it('roundtrips a 256-page OCR text visibility window with its layer lines through the production host protocol', async () => {
        // A dictionary's OCR layer: 256 pages of 40 lines each, past the host frame's plain-data node bound.
        const report = {
            format: PDF_OCR_TEXT_VISIBILITY_FORMAT,
            schemaVersion: PDF_OCR_TEXT_VISIBILITY_SCHEMA_VERSION,
            pages: Array.from({ length: 256 }, (_, pageIndex) => ({
                pageNumber: pageIndex + 1,
                evbOcrLayer: true,
                paintedText: false,
                hiddenText: false,
                uncertain: null,
                unsupported: null,
                evbOcrLines: Array.from({ length: 40 }, (__, lineIndex) => ({
                    block: Math.floor(lineIndex / 10),
                    text: `Строка ${lineIndex} страницы ${pageIndex + 1}`,
                    left: 72.5,
                    right: 523.25,
                    baseline: 780 - lineIndex * 18,
                    size: 11,
                })),
                imageCoverage: 1,
                bitonalImageCoverage: 1,
                rotation: 0 as const,
            })),
        };
        expect(v.safeParse(PDF_OCR_TEXT_VISIBILITY_REPORT_SCHEMA, report).success).toBe(true);
        expect(isBoundedDesktopEnginePlainData({ id: 1, kind: 'ocrTextVisibility', ok: true, data: report })).toBe(false);

        mocks.workerRunFileRequest = () => encodeJsonReply(JSON.stringify(report));
        const { lane, replies } = createRealWorkerRoundtripLane();
        setDesktopWasmOpenLaneForTests(lane.openLane);

        const result = await runDesktopPageOpsWasm(
            '/wasm/evb-pdf-page-ops.wasm',
            { kind: 'ocrTextVisibility', inputPath, pages: report.pages.map((page) => page.pageNumber), withEvbOcrText: true },
            { maxResponseBytes: PDF_OCR_TEXT_VISIBILITY_REPORT_MAX_BYTES },
        );
        expect(result).toEqual(report);
        expect(replies).toHaveLength(1);
        expect(readdirSync(tempDir)).toEqual(['sample.pdf']);
    });

    it('roundtrips a catalog whose 3,300-entry outline exceeds the host frame node bound', async () => {
        // A book's table of contents: 300 chapters of 10 sections each. The whole
        // catalog crosses in one reply, so its page labels and opening page must
        // arrive with it.
        const catalog = {
            bookmarks: Array.from({ length: 300 }, (_, chapter) => ({
                title: `Chapter ${chapter + 1}`,
                pageIndex: chapter,
                bold: false,
                italic: false,
                color: null,
                expanded: false,
                children: Array.from({ length: 10 }, (__, section) => ({
                    title: `Section ${chapter + 1}.${section + 1}`,
                    pageIndex: chapter,
                    bold: false,
                    italic: false,
                    color: null,
                    expanded: false,
                    children: [],
                })),
            })),
            pageLabels: [{ startPageIndex: 0, style: 'D', prefix: '', firstNumber: 1 }],
            openingPageIndex: 4,
        };
        expect(isBoundedDesktopEnginePlainData({ id: 1, kind: 'readCatalog', ok: true, data: catalog })).toBe(false);

        mocks.workerRunFileRequest = () => encodeJsonReply(JSON.stringify(catalog));
        const { lane, replies } = createRealWorkerRoundtripLane();
        setDesktopWasmOpenLaneForTests(lane.openLane);
        const { readNativePdfCatalogPart, readNativePdfOpeningPageIndex } =
            await import('@electron/features/page-ops/main/readNativePdfCatalog');
        const options = { commandLabel: 'catalog-transport-test' };

        await expect(readNativePdfCatalogPart('/wasm/evb-pdf-page-ops.wasm', inputPath, 'bookmarks', options)).resolves.toEqual(
            catalog.bookmarks,
        );
        await expect(readNativePdfCatalogPart('/wasm/evb-pdf-page-ops.wasm', inputPath, 'pageLabels', options)).resolves.toEqual(
            catalog.pageLabels,
        );
        await expect(readNativePdfOpeningPageIndex('/wasm/evb-pdf-page-ops.wasm', inputPath, options)).resolves.toBe(4);
        expect((replies[0]!.data as { catalogJsonChunks: string[] }).catalogJsonChunks.length).toBeGreaterThan(1);
        expect(readdirSync(tempDir)).toEqual(['sample.pdf']);
    });

    it('propagates worker native errors and forwards the guest reply text verbatim within its byte bound', async () => {
        mocks.workerRunFileRequest = () => {
            throw new PdfPageOpsNativeError('encrypted', 'Encrypted PDF');
        };
        const { lane } = createRealWorkerRoundtripLane();
        setDesktopWasmOpenLaneForTests(lane.openLane);

        await expect(
            runDesktopPageOpsWasm('/wasm/evb-pdf-page-ops.wasm', { kind: 'readViewerData', inputPath, query: { kind: 'document' } }),
        ).rejects.toMatchObject({ code: 'encrypted' });

        // Scientific-notation floats would expand past the character bound if re-serialized; the
        // worker forwards the guest's text, so the reply stays within the bound it was admitted under.
        const argsJson = Array.from({ length: 120_000 }, () => '1e20').join(',');
        const expandingJson = `{"kind":"destination","destination":[0,{"name":"XYZ"},${argsJson}]}`;
        expect(Buffer.byteLength(expandingJson, 'utf8')).toBeLessThan(PDF_VIEWER_DATA_MAX_JSON_BYTES);
        expect(JSON.stringify(JSON.parse(expandingJson)).length).toBeGreaterThan(TOTAL_MAX_CHARS);
        mocks.workerRunFileRequest = () => encodeJsonReply(expandingJson);
        const reply = await runDesktopPageOpsWasm('/wasm/evb-pdf-page-ops.wasm', {
            kind: 'readViewerData',
            inputPath,
            query: { kind: 'destination', name: 'd' },
        });
        expect(reply).toMatchObject({ kind: 'destination' });

        // A guest reply over its byte bound is refused before it is forwarded.
        const oversizedJson = `{"kind":"destination","destination":[0,{"name":"XYZ"},${'0,'.repeat(PDF_VIEWER_DATA_MAX_JSON_BYTES / 2)}0]}`;
        mocks.workerRunFileRequest = () => encodeJsonReply(oversizedJson);
        await expect(
            runDesktopPageOpsWasm('/wasm/evb-pdf-page-ops.wasm', {
                kind: 'readViewerData',
                inputPath,
                query: { kind: 'destination', name: 'd' },
            }),
        ).rejects.toMatchObject({ code: 'too-large' });
    });

    it('rejects malformed, oversized, schema-invalid, and tampered viewer data replies at the client trust boundary', async () => {
        await expect(
            runDesktopPageOpsWasm('/wasm/evb-pdf-page-ops.wasm', {
                kind: 'readViewerData',
                inputPath,
                query: { kind: 'page', pageNumber: 0 } as TPdfViewerQuery,
            }),
        ).rejects.toMatchObject({ code: 'invalid-request' });

        const cases: Array<{ query: TPdfViewerQuery; data: unknown; expectedCode: 'native-failure' | 'too-large' | 'invalid-request' }> = [
            { query: { kind: 'document' }, data: null, expectedCode: 'native-failure' },
            { query: { kind: 'document' }, data: { kind: 'unsupported' }, expectedCode: 'native-failure' },
            { query: { kind: 'document' }, data: { viewerDataJsonChunks: [] }, expectedCode: 'native-failure' },
            { query: { kind: 'document' }, data: { viewerDataJsonChunks: [''] }, expectedCode: 'native-failure' },
            { query: { kind: 'document' }, data: { viewerDataJsonChunks: [123] }, expectedCode: 'native-failure' },
            {
                query: { kind: 'document' },
                data: { viewerDataJsonChunks: [`{${' '.repeat(CHUNK_MAX_CHARS)}}`] },
                expectedCode: 'too-large',
            },
            {
                query: { kind: 'document' },
                data: { viewerDataJsonChunks: Array.from({ length: 9 }, () => ' ') },
                expectedCode: 'too-large',
            },
            { query: { kind: 'document' }, data: { viewerDataJsonChunks: ['{not-json'] }, expectedCode: 'invalid-request' },
            { query: { kind: 'document' }, data: { viewerDataJsonChunks: ['{"kind":"unknown"}'] }, expectedCode: 'invalid-request' },
            {
                query: { kind: 'document' },
                data: { viewerDataJsonChunks: [JSON.stringify({ kind: 'labels', labels: null })] },
                expectedCode: 'invalid-request',
            },
            {
                query: { kind: 'page', pageNumber: 3 },
                data: { viewerDataJsonChunks: [JSON.stringify({ ...SAMPLE_PAGE_DATA, pageNumber: 9 })] },
                expectedCode: 'invalid-request',
            },
        ];

        for (const testCase of cases) {
            const lane = createFakeWorkerLane((message, emit) => {
                emit({
                    id: message.id,
                    kind: 'readViewerData',
                    ok: true,
                    data: testCase.data,
                });
            });
            setDesktopWasmOpenLaneForTests(lane.openLane);

            await expect(
                runDesktopPageOpsWasm('/wasm/evb-pdf-page-ops.wasm', {
                    kind: 'readViewerData',
                    inputPath,
                    query: testCase.query,
                }),
            ).rejects.toMatchObject({ code: testCase.expectedCode });
            await shutdownPdfPageOpsWorkers();
        }
        expect(readdirSync(tempDir)).toEqual(['sample.pdf']);
    });

    it('cancels in-flight readViewerData via cancelGroup without creating temp files', async () => {
        const posted = Promise.withResolvers<void>();
        const lane = createFakeWorkerLane(() => {
            posted.resolve();
        });
        setDesktopWasmOpenLaneForTests(lane.openLane);

        const scope = openCommandCancellationScope({ prefix: 'viewer-data-test' });
        try {
            const pending = runDesktopPageOpsWasm(
                '/wasm/evb-pdf-page-ops.wasm',
                { kind: 'readViewerData', inputPath, query: { kind: 'document' } },
                { cancelGroup: scope.name },
            );
            await posted.promise;
            scope.cancel();
            await expect(pending).rejects.toThrow(/canceled|aborted/iu);
            expect(lane.terminateCount()).toBe(1);
            expect(readdirSync(tempDir)).toEqual(['sample.pdf']);
        } finally {
            scope.close();
        }
    });
});
