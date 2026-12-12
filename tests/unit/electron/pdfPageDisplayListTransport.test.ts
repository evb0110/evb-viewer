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
    U32_BYTES,
    WRITTEN_HEADER,
} from '@contracts/browserPageOpsWasm.generated';
import {
    getDesktopPageOpsSessionAffinity,
    PDF_PAGE_DISPLAY_LIST_MAX_JSON_BYTES,
    type TDesktopPageOpsRequest,
} from '@contracts/desktopPdfPageOps';
import { PDF_PAGE_DISPLAY_LIST_SCHEMA, type TPdfPageDisplayList } from '@contracts/pdfPageDisplayList';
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
    PDF_PAGE_DISPLAY_LIST_MAX_RESPONSE_BYTES,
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

const SAMPLE_DISPLAY_LIST: TPdfPageDisplayList = [
    { op: 'save' },
    { op: 'setFillColor', rgb: [12, 34, 56] },
    {
        op: 'paint',
        path: { ops: [3], coords: [10, 20, 100, 40] },
        fill: 'nonzero',
    },
    { op: 'restore' },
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

describe('desktop PageOps readPageDisplayList runner transport', () => {
    let dir = '';
    let inputPath = '';

    beforeEach(async () => {
        dir = await mkdtemp(join(tmpdir(), 'evb-display-list-runner-'));
        inputPath = join(dir, 'sample.pdf');
        await writeFile(inputPath, '%PDF-1.7\n%%EOF\n');
    });

    afterEach(async () => {
        await rm(dir, { recursive: true, force: true });
    });

    it('encodes op 52 with source_count=1, after_page=0, pages=[pageNumber], no tail or sink, and decodes bare arrays or null', () => {
        const frames: Array<{
            magic: string;
            version: number;
            operation: number;
            sourceCount: number;
            afterPage: number;
            pageCount: number;
            pageNumber: number;
            frameByteLength: number;
            hasSink: boolean;
            sourceLen: number | null;
            maxOutputBytes: number | undefined;
        }> = [];
        let replyBody: string = JSON.stringify(SAMPLE_DISPLAY_LIST);
        const runner = createMockRunner((frame, io, options) => {
            const view = new DataView(frame.buffer, frame.byteOffset, frame.byteLength);
            frames.push({
                magic: textDecoder.decode(frame.subarray(FILE_REQUEST_HEADER.magic, FILE_REQUEST_HEADER.version)),
                version: view.getUint32(FILE_REQUEST_HEADER.version, true),
                operation: view.getUint32(FILE_REQUEST_HEADER.operation, true),
                sourceCount: view.getUint32(FILE_REQUEST_HEADER.sourceCount, true),
                afterPage: view.getUint32(FILE_REQUEST_HEADER.afterPage, true),
                pageCount: view.getUint32(FILE_REQUEST_HEADER.pageCount, true),
                pageNumber: view.getUint32(FILE_REQUEST_HEADER.bytes, true),
                frameByteLength: frame.byteLength,
                hasSink: io.sink !== null,
                sourceLen: io.sources[0]?.len ?? null,
                maxOutputBytes: options?.maxOutputBytes,
            });
            return encodeJsonReply(replyBody);
        });

        const request: TDesktopPageOpsRequest<'readPageDisplayList'> = {
            kind: 'readPageDisplayList',
            inputPath,
            pageNumber: 3,
        };
        expect(getDesktopPageOpsWriteTarget(request)).toBeNull();
        expect(getDesktopPageOpsSessionAffinity(request)).toBeNull();
        expect(resolvePageOpsWasmResources(request)).toEqual(PAGE_OPS_WASM_RESOURCES);

        expect(executeDesktopPageOpsRequest(runner, request)).toEqual({ commands: SAMPLE_DISPLAY_LIST });

        replyBody = 'null';
        expect(executeDesktopPageOpsRequest(runner, { kind: 'readPageDisplayList', inputPath, pageNumber: 4 })).toEqual({
            commands: null,
        });

        replyBody = '[]';
        expect(executeDesktopPageOpsRequest(runner, { kind: 'readPageDisplayList', inputPath, pageNumber: 1 })).toEqual({
            commands: [],
        });

        expect(frames[0]).toEqual({
            magic: REQUEST_MAGIC,
            version: REQUEST_VERSION_FILES,
            operation: OPERATION_CODES.readPageDisplayList,
            sourceCount: 1,
            afterPage: 0,
            pageCount: 1,
            pageNumber: 3,
            frameByteLength: FILE_REQUEST_HEADER.bytes + U32_BYTES,
            hasSink: false,
            sourceLen: 15,
            maxOutputBytes: PDF_PAGE_DISPLAY_LIST_MAX_RESPONSE_BYTES,
        });
        expect(OPERATION_CODES.readPageDisplayList).toBe(52);
    });

    it('enforces the 1 MiB plus header JSON ceiling and honors tighter caller bounds', () => {
        // Exact 1 MiB JSON payload (`[` + spaces + `]`) plus 8-byte header succeeds.
        const exactMaxJson = `[${' '.repeat(PDF_PAGE_DISPLAY_LIST_MAX_JSON_BYTES - 2)}]`;
        expect(Buffer.byteLength(exactMaxJson, 'utf8')).toBe(PDF_PAGE_DISPLAY_LIST_MAX_JSON_BYTES);
        const exactRunner = createMockRunner(() => encodeJsonReply(exactMaxJson));
        expect(executeDesktopPageOpsRequest(exactRunner, { kind: 'readPageDisplayList', inputPath, pageNumber: 1 })).toEqual({
            commands: [],
        });

        // 1 MiB + 1 byte JSON payload fails `too-large` even if the caller passes a larger maxResponseBytes.
        const oversizedBytes = new Uint8Array(PDF_PAGE_DISPLAY_LIST_MAX_JSON_BYTES + 1).fill(0xff);
        const oversizedRunner = createMockRunner(() => encodeJsonReply(oversizedBytes));
        expect(() =>
            executeDesktopPageOpsRequest(
                oversizedRunner,
                { kind: 'readPageDisplayList', inputPath, pageNumber: 1 },
                { maxResponseBytes: PDF_PAGE_DISPLAY_LIST_MAX_JSON_BYTES * 4 },
            ),
        ).toThrow(expect.objectContaining({ code: 'too-large' }));

        // Tighter caller cap rejects before UTF-8 decode.
        let observedLimit: number | undefined;
        const tightRunner = createMockRunner((_frame, _io, options) => {
            observedLimit = options?.maxOutputBytes;
            return encodeJsonReply(Uint8Array.of(0xff, 0xff, 0xff));
        });
        expect(() =>
            executeDesktopPageOpsRequest(tightRunner, { kind: 'readPageDisplayList', inputPath, pageNumber: 1 }, { maxResponseBytes: 2 }),
        ).toThrow(expect.objectContaining({ code: 'too-large' }));
        expect(observedLimit).toBe(2 + BYTES_HEADER.bytes);
    });

    it('rejects invalid page numbers, bad envelopes, invalid UTF-8, wrapped objects, and malformed commands', () => {
        let called = false;
        const neverCalled = createMockRunner(() => {
            called = true;
            return encodeJsonReply('null');
        });
        for (const badPage of [0, -1, 1.5, Number.NaN, 0x1_0000_0000]) {
            expect(() =>
                executeDesktopPageOpsRequest(neverCalled, { kind: 'readPageDisplayList', inputPath, pageNumber: badPage }),
            ).toThrow(expect.objectContaining({ code: 'invalid-request' }));
        }
        expect(called).toBe(false);

        const wrongKind = new Uint8Array(new ArrayBuffer(WRITTEN_HEADER.bytes));
        new DataView(wrongKind.buffer).setUint32(WRITTEN_HEADER.kind, RESPONSE_WRITTEN, true);
        expect(() =>
            executeDesktopPageOpsRequest(
                createMockRunner(() => wrongKind),
                { kind: 'readPageDisplayList', inputPath, pageNumber: 1 },
            ),
        ).toThrow(expect.objectContaining({ code: 'invalid-request' }));

        for (const badPayload of [
            Uint8Array.of(0xff, 0xfe),
            '{not-json',
            '{"commands":[]}',
            '123',
            '[{"op":"unknown"}]',
            '[{"op":"setFillColor","rgb":[0,0,999]}]',
            '[{"op":"setFillAlpha","alpha":1.5}]',
            '[{"op":"setStrokeAlpha","alpha":-0.1}]',
            '[{"op":"setBlendMode","mode":"luminosity"}]',
        ]) {
            expect(() =>
                executeDesktopPageOpsRequest(
                    createMockRunner(() => encodeJsonReply(badPayload)),
                    { kind: 'readPageDisplayList', inputPath, pageNumber: 1 },
                ),
            ).toThrow(expect.objectContaining({ code: 'invalid-request' }));
        }
    });

    it('propagates native WASM errors', () => {
        const failing = createMockRunner(() => {
            throw new PdfPageOpsNativeError('encrypted', 'Encrypted PDF');
        });
        expect(() => executeDesktopPageOpsRequest(failing, { kind: 'readPageDisplayList', inputPath, pageNumber: 1 })).toThrow(
            expect.objectContaining({ code: 'encrypted' }),
        );
    });
});

describe('desktop PageOps worker client readPageDisplayList transport', () => {
    const CHUNK_MAX_CHARS = 256 * 1024;
    const TOTAL_MAX_CHARS = PDF_PAGE_DISPLAY_LIST_MAX_JSON_BYTES * 2;
    let tempDir = '';
    let inputPath = '';

    beforeAll(async () => {
        await import('@electron/native-tools/pdfPageOpsWorker');
    });

    afterAll(() => {
        mocks.workerPort?.removeAllListeners();
    });

    beforeEach(async () => {
        tempDir = await mkdtemp(join(tmpdir(), 'evb-display-list-client-'));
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

    it('roundtrips inline, empty, and null display list replies through the real worker and production protocol without staging files', async () => {
        let replyBody: string = JSON.stringify(SAMPLE_DISPLAY_LIST);
        mocks.workerRunFileRequest = () => encodeJsonReply(replyBody);
        const { lane, replies } = createRealWorkerRoundtripLane();
        setDesktopWasmOpenLaneForTests(lane.openLane);

        const result = await runDesktopPageOpsWasm(
            '/wasm/evb-pdf-page-ops.wasm',
            { kind: 'readPageDisplayList', inputPath, pageNumber: 2 },
            { maxResponseBytes: PDF_PAGE_DISPLAY_LIST_MAX_JSON_BYTES },
        );
        expect(result).toEqual({ commands: SAMPLE_DISPLAY_LIST });
        expect(lane.messages[0]!.host).not.toHaveProperty('displayListOutputPath');
        expect((replies[0]!.data as { displayListJsonChunks: string[] }).displayListJsonChunks).toEqual([
            JSON.stringify(SAMPLE_DISPLAY_LIST),
        ]);

        replyBody = '[]';
        expect(
            await runDesktopPageOpsWasm('/wasm/evb-pdf-page-ops.wasm', { kind: 'readPageDisplayList', inputPath, pageNumber: 3 }),
        ).toEqual({ commands: [] });

        replyBody = 'null';
        expect(
            await runDesktopPageOpsWasm('/wasm/evb-pdf-page-ops.wasm', { kind: 'readPageDisplayList', inputPath, pageNumber: 4 }),
        ).toEqual({ commands: null });

        expect(readdirSync(tempDir)).toEqual(['sample.pdf']);
    });

    it('roundtrips a dense valid >256 KiB display list as <=256 KiB JSON string chunks accepted by desktopEngineHostProtocol', async () => {
        // 7,500 valid setFillColor commands (~285 KiB JSON, >256 KiB single-string limit, >20,000 plain-data nodes).
        const denseCommands: TPdfPageDisplayList = Array.from({ length: 7_500 }, (_, index) => ({
            op: 'setFillColor' as const,
            rgb: [index % 256, (index * 3) % 256, (index * 7) % 256] as [number, number, number],
        }));
        expect(v.safeParse(PDF_PAGE_DISPLAY_LIST_SCHEMA, denseCommands).success).toBe(true);
        const rawJson = JSON.stringify(denseCommands);
        expect(rawJson.length).toBeGreaterThan(CHUNK_MAX_CHARS);
        expect(Buffer.byteLength(rawJson, 'utf8')).toBeLessThan(PDF_PAGE_DISPLAY_LIST_MAX_JSON_BYTES);
        expect(isBoundedDesktopEnginePlainData({ id: 1, kind: 'readPageDisplayList', ok: true, data: { commands: denseCommands } })).toBe(
            false,
        );

        mocks.workerRunFileRequest = () => encodeJsonReply(rawJson);
        const { lane, replies } = createRealWorkerRoundtripLane();
        setDesktopWasmOpenLaneForTests(lane.openLane);

        const result = await runDesktopPageOpsWasm('/wasm/evb-pdf-page-ops.wasm', {
            kind: 'readPageDisplayList',
            inputPath,
            pageNumber: 1,
        });
        expect(result).toEqual({ commands: denseCommands });

        const chunks = (replies[0]!.data as { displayListJsonChunks: string[] }).displayListJsonChunks;
        expect(chunks.length).toBeGreaterThan(1);
        for (const chunk of chunks) {
            expect(chunk.length).toBeGreaterThan(0);
            expect(chunk.length).toBeLessThanOrEqual(CHUNK_MAX_CHARS);
        }
        expect(readdirSync(tempDir)).toEqual(['sample.pdf']);
    });

    it('propagates worker native errors and forwards the guest reply text verbatim within its byte bound', async () => {
        mocks.workerRunFileRequest = () => {
            throw new PdfPageOpsNativeError('encrypted', 'Encrypted PDF');
        };
        const { lane } = createRealWorkerRoundtripLane();
        setDesktopWasmOpenLaneForTests(lane.openLane);

        await expect(
            runDesktopPageOpsWasm('/wasm/evb-pdf-page-ops.wasm', { kind: 'readPageDisplayList', inputPath, pageNumber: 1 }),
        ).rejects.toMatchObject({ code: 'encrypted' });

        // Scientific-notation floats would expand past the character bound if re-serialized; the
        // worker forwards the guest's text, so the reply stays within the bound it was admitted under.
        const verbCount = 50_000;
        const opsJson = Array.from({ length: verbCount }, () => '0').join(',');
        const coordsJson = Array.from({ length: verbCount * 2 }, () => '1e20').join(',');
        const expandingJson = `[{"op":"paint","path":{"ops":[${opsJson}],"coords":[${coordsJson}]},"fill":"nonzero"}]`;
        expect(Buffer.byteLength(expandingJson, 'utf8')).toBeLessThan(PDF_PAGE_DISPLAY_LIST_MAX_JSON_BYTES);
        expect(JSON.stringify(JSON.parse(expandingJson)).length).toBeGreaterThan(TOTAL_MAX_CHARS);
        mocks.workerRunFileRequest = () => encodeJsonReply(expandingJson);
        const reply = await runDesktopPageOpsWasm('/wasm/evb-pdf-page-ops.wasm', {
            kind: 'readPageDisplayList',
            inputPath,
            pageNumber: 1,
        });
        expect(reply.commands).toHaveLength(1);

        // A guest reply over its byte bound is refused before it is forwarded.
        const oversizedJson = `[{"op":"paint","path":{"ops":[${'0,'.repeat(PDF_PAGE_DISPLAY_LIST_MAX_JSON_BYTES / 2)}0],"coords":[]},"fill":"nonzero"}]`;
        mocks.workerRunFileRequest = () => encodeJsonReply(oversizedJson);
        await expect(
            runDesktopPageOpsWasm('/wasm/evb-pdf-page-ops.wasm', { kind: 'readPageDisplayList', inputPath, pageNumber: 1 }),
        ).rejects.toMatchObject({ code: 'too-large' });
    });

    it('rejects malformed, oversized, invalid JSON, and schema-invalid display list replies at the client trust boundary', async () => {
        const cases: Array<{ data: unknown; expectedCode: 'native-failure' | 'too-large' | 'invalid-request' }> = [
            { data: null, expectedCode: 'native-failure' },
            { data: { commands: SAMPLE_DISPLAY_LIST }, expectedCode: 'native-failure' },
            { data: { displayListJsonChunks: [] }, expectedCode: 'native-failure' },
            { data: { displayListJsonChunks: [''] }, expectedCode: 'native-failure' },
            { data: { displayListJsonChunks: [123] }, expectedCode: 'native-failure' },
            { data: { displayListJsonChunks: ['[' + ' '.repeat(CHUNK_MAX_CHARS) + ']'] }, expectedCode: 'too-large' },
            { data: { displayListJsonChunks: Array.from({ length: 9 }, () => ' ') }, expectedCode: 'too-large' },
            { data: { displayListJsonChunks: ['{not-json'] }, expectedCode: 'invalid-request' },
            { data: { displayListJsonChunks: ['{"commands":[]}'] }, expectedCode: 'invalid-request' },
            { data: { displayListJsonChunks: ['[{"op":"not-a-valid-command"}]'] }, expectedCode: 'invalid-request' },
            { data: { displayListJsonChunks: ['[{"op":"save"}]'] }, expectedCode: 'invalid-request' },
        ];

        for (const testCase of cases) {
            const lane = createFakeWorkerLane((message, emit) => {
                emit({
                    id: message.id,
                    kind: 'readPageDisplayList',
                    ok: true,
                    data: testCase.data,
                });
            });
            setDesktopWasmOpenLaneForTests(lane.openLane);

            await expect(
                runDesktopPageOpsWasm('/wasm/evb-pdf-page-ops.wasm', { kind: 'readPageDisplayList', inputPath, pageNumber: 1 }),
            ).rejects.toMatchObject({ code: testCase.expectedCode });
            await shutdownPdfPageOpsWorkers();
        }
        expect(readdirSync(tempDir)).toEqual(['sample.pdf']);
    });

    it('cancels in-flight readPageDisplayList via cancelGroup without creating temp files', async () => {
        const posted = Promise.withResolvers<void>();
        const lane = createFakeWorkerLane(() => {
            posted.resolve();
        });
        setDesktopWasmOpenLaneForTests(lane.openLane);

        const scope = openCommandCancellationScope({ prefix: 'display-list-test' });
        try {
            const pending = runDesktopPageOpsWasm(
                '/wasm/evb-pdf-page-ops.wasm',
                { kind: 'readPageDisplayList', inputPath, pageNumber: 1 },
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
