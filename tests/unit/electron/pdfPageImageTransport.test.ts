import { EventEmitter } from 'node:events';
import { appendFileSync, existsSync, lstatSync, readdirSync, writeFileSync } from 'node:fs';
import { mkdtemp, rm, writeFile } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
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
import {
    getDesktopPageOpsSessionAffinity,
    PDF_PAGE_IMAGE_MAX_REPORT_BYTES,
    type TDesktopPageOpsRequest,
} from '@contracts/desktopPdfPageOps';
import { PDF_PAGE_IMAGE_MAX_PIXELS, type TPdfPageImageReport, type TPdfPageImageRequest } from '@contracts/pdfPageImage';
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
import { JobBroker } from '@electron/resources/jobBroker';
import {
    decodeDesktopEngineHostEvent,
    decodeDesktopEngineHostRequest,
    type IDesktopEngineLaneStartDescriptor,
} from '@electron/utils/desktopEngineHostProtocol';
import { getDesktopPageOpsWriteTarget, PdfPageOpsNativeError, type IDesktopPageOpsHostOptions } from '@node-runtime/pdfPageOpsHost';
import {
    executeDesktopPageOpsDecodePageImageStaged,
    executeDesktopPageOpsRequest,
    PDF_PAGE_IMAGE_MAX_RESPONSE_BYTES,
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

const SAMPLE_IMAGE_REQUEST: TPdfPageImageRequest = {
    pageNumber: 2,
    resource: 'Im0',
    width: 2,
    height: 3,
};

const SAMPLE_RGBA_BYTES = new Uint8Array([
    10, 20, 30, 255, 40, 50, 60, 255, 70, 80, 90, 255, 100, 110, 120, 255, 130, 140, 150, 128, 160, 170, 180, 0,
]);

function makeDecodedReport(
    overrides: Partial<Extract<TPdfPageImageReport, { status: 'decoded' }>> = {},
): Extract<TPdfPageImageReport, { status: 'decoded' }> {
    return {
        status: 'decoded',
        format: 'rgba8',
        width: SAMPLE_IMAGE_REQUEST.width,
        height: SAMPLE_IMAGE_REQUEST.height,
        byteLength: SAMPLE_RGBA_BYTES.byteLength,
        isMask: false,
        hasAlpha: true,
        interpolate: false,
        compatibility: 'exact',
        ...overrides,
    };
}

function encodeWrittenReply(pageCount: number, length: number, trailing: Uint8Array | string): Uint8Array<ArrayBuffer> {
    const body = typeof trailing === 'string' ? textEncoder.encode(trailing) : trailing;
    const buffer = new Uint8Array(new ArrayBuffer(WRITTEN_HEADER.bytes + body.byteLength));
    const view = new DataView(buffer.buffer);
    view.setUint32(WRITTEN_HEADER.kind, RESPONSE_WRITTEN, true);
    view.setUint32(WRITTEN_HEADER.pageCount, pageCount, true);
    view.setFloat64(WRITTEN_HEADER.length, length, true);
    buffer.set(body, WRITTEN_HEADER.bytes);
    return buffer;
}

function writeFakeSink(io: IHostIoContext, bytes: Uint8Array): void {
    const sink = io.sink;
    if (!sink) {
        throw new Error('Expected host sink');
    }
    writeFileSync(sink.path, bytes, { mode: 0o600 });
    sink.createdBySink = true;
    sink.writtenAny = true;
    sink.maxLen = bytes.byteLength;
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

function createFakeWorkerLane(
    onMessage: (message: ICapturedWireMessage, emit: (reply: Record<string, unknown>) => void, crash: (code?: number) => void) => void,
): {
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
                    onMessage(
                        message,
                        (reply) => {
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
                        },
                        (code = 1) => finish(code),
                    );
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

describe('desktop PageOps decodePageImage runner transport', () => {
    let dir = '';
    let inputPath = '';

    beforeEach(async () => {
        dir = await mkdtemp(join(tmpdir(), 'evb-page-image-runner-'));
        inputPath = join(dir, 'sample.pdf');
        await writeFile(inputPath, '%PDF-1.7\n%%EOF\n');
    });

    afterEach(async () => {
        await rm(dir, { recursive: true, force: true });
    });

    it('encodes op 53 with afterPage=0, sourceCount=1, pages=[], exact JSON tail, and decodes exact, near, and unsupported', () => {
        const frames: Array<{
            magic: string;
            version: number;
            operation: number;
            sourceCount: number;
            afterPage: number;
            pageCount: number;
            tailJson: unknown;
            hasSink: boolean;
            sinkExclusive: boolean | undefined;
            sinkMaxBytes: number | undefined;
            maxOutputBytes: number | undefined;
        }> = [];
        let mode: 'exact' | 'near' | 'unsupported' = 'exact';
        const runner = createMockRunner((frame, io, options) => {
            const view = new DataView(frame.buffer, frame.byteOffset, frame.byteLength);
            const pageCount = view.getUint32(FILE_REQUEST_HEADER.pageCount, true);
            const tailBytes = frame.subarray(FILE_REQUEST_HEADER.bytes + pageCount * 4);
            frames.push({
                magic: textDecoder.decode(frame.subarray(FILE_REQUEST_HEADER.magic, FILE_REQUEST_HEADER.version)),
                version: view.getUint32(FILE_REQUEST_HEADER.version, true),
                operation: view.getUint32(FILE_REQUEST_HEADER.operation, true),
                sourceCount: view.getUint32(FILE_REQUEST_HEADER.sourceCount, true),
                afterPage: view.getUint32(FILE_REQUEST_HEADER.afterPage, true),
                pageCount,
                tailJson: JSON.parse(textDecoder.decode(tailBytes)) as unknown,
                hasSink: io.sink !== null,
                sinkExclusive: io.sink?.exclusive,
                sinkMaxBytes: io.sink?.maxBytes,
                maxOutputBytes: options?.maxOutputBytes,
            });
            if (mode === 'unsupported') {
                return encodeWrittenReply(0, 0, JSON.stringify({ status: 'unsupported', reason: 'jbig2 symbol dictionary' }));
            }
            writeFakeSink(io, SAMPLE_RGBA_BYTES);
            return encodeWrittenReply(1, SAMPLE_RGBA_BYTES.byteLength, JSON.stringify(makeDecodedReport({ compatibility: mode })));
        });

        const request: TDesktopPageOpsRequest<'decodePageImage'> = {
            kind: 'decodePageImage',
            inputPath,
            request: SAMPLE_IMAGE_REQUEST,
        };
        expect(getDesktopPageOpsWriteTarget(request)).toBeNull();
        expect(getDesktopPageOpsSessionAffinity(request)).toBeNull();

        const exactResult = executeDesktopPageOpsRequest(runner, request);
        expect(exactResult.pixels).toEqual(SAMPLE_RGBA_BYTES);

        mode = 'near';
        const nearResult = executeDesktopPageOpsRequest(runner, request);
        expect(nearResult.pixels).toEqual(SAMPLE_RGBA_BYTES);

        mode = 'unsupported';
        const unsupportedResult = executeDesktopPageOpsRequest(runner, request);
        expect(unsupportedResult).toEqual({ pixels: null });

        expect(frames[0]).toEqual({
            magic: REQUEST_MAGIC,
            version: REQUEST_VERSION_FILES,
            operation: OPERATION_CODES.decodePageImageFile,
            sourceCount: 1,
            afterPage: 0,
            pageCount: 0,
            tailJson: {
                pageNumber: SAMPLE_IMAGE_REQUEST.pageNumber,
                resource: SAMPLE_IMAGE_REQUEST.resource,
                maxPixels: SAMPLE_IMAGE_REQUEST.width * SAMPLE_IMAGE_REQUEST.height,
            },
            hasSink: true,
            sinkExclusive: true,
            sinkMaxBytes: SAMPLE_RGBA_BYTES.byteLength,
            maxOutputBytes: PDF_PAGE_IMAGE_MAX_RESPONSE_BYTES,
        });
        expect(Object.keys(frames[0]!.tailJson as Record<string, unknown>).sort()).toEqual(['maxPixels', 'pageNumber', 'resource']);
        expect(OPERATION_CODES.decodePageImageFile).toBe(53);
    });

    it('rejects invalid image requests before invoking WASM', () => {
        let called = false;
        const neverCalled = createMockRunner(() => {
            called = true;
            return encodeWrittenReply(0, 0, JSON.stringify({ status: 'unsupported', reason: 'unused' }));
        });
        const badRequests: unknown[] = [
            { ...SAMPLE_IMAGE_REQUEST, pageNumber: 0 },
            { ...SAMPLE_IMAGE_REQUEST, pageNumber: -1 },
            { ...SAMPLE_IMAGE_REQUEST, pageNumber: 1.5 },
            { ...SAMPLE_IMAGE_REQUEST, pageNumber: 0x1_0000_0000 },
            { ...SAMPLE_IMAGE_REQUEST, resource: '' },
            { ...SAMPLE_IMAGE_REQUEST, resource: 'x'.repeat(4097) },
            { ...SAMPLE_IMAGE_REQUEST, width: 0 },
            { ...SAMPLE_IMAGE_REQUEST, height: 32_769 },
            { pageNumber: 1, resource: 'Im0', width: 4097, height: 4097 },
            { ...SAMPLE_IMAGE_REQUEST, extra: true },
        ];
        for (const bad of badRequests) {
            expect(() =>
                executeDesktopPageOpsRequest(neverCalled, {
                    kind: 'decodePageImage',
                    inputPath,
                    request: bad as TPdfPageImageRequest,
                }),
            ).toThrow(expect.objectContaining({ code: 'invalid-request' }));
        }
        expect(called).toBe(false);
    });

    it('enforces report byte ceilings, strict cross-checks, witness checks, and cleans up staged files on every failure', () => {
        const stagedPath = join(dir, 'staged.rgba');

        // Report cap enforced before UTF-8 decode.
        const oversizedReport = new Uint8Array(PDF_PAGE_IMAGE_MAX_REPORT_BYTES + 1).fill(0xff);
        expect(() =>
            executeDesktopPageOpsDecodePageImageStaged(
                createMockRunner(() => encodeWrittenReply(0, 0, oversizedReport)),
                { kind: 'decodePageImage', inputPath, request: SAMPLE_IMAGE_REQUEST },
                { maxResponseBytes: PDF_PAGE_IMAGE_MAX_REPORT_BYTES * 4 },
                stagedPath,
            ),
        ).toThrow(expect.objectContaining({ code: 'too-large' }));
        expect(existsSync(stagedPath)).toBe(false);

        // Tighter caller maxResponseBytes propagates to maxOutputBytes.
        let observedLimit: number | undefined;
        expect(() =>
            executeDesktopPageOpsDecodePageImageStaged(
                createMockRunner((_frame, _io, options) => {
                    observedLimit = options?.maxOutputBytes;
                    return encodeWrittenReply(0, 0, Uint8Array.of(0xff, 0xff, 0xff));
                }),
                { kind: 'decodePageImage', inputPath, request: SAMPLE_IMAGE_REQUEST },
                { maxResponseBytes: 2 },
                stagedPath,
            ),
        ).toThrow(expect.objectContaining({ code: 'too-large' }));
        expect(observedLimit).toBe(2 + WRITTEN_HEADER.bytes);

        // Non-WRITTEN header is rejected.
        const jsonReply = new Uint8Array(new ArrayBuffer(BYTES_HEADER.bytes));
        new DataView(jsonReply.buffer).setUint32(BYTES_HEADER.kind, RESPONSE_JSON, true);
        expect(() =>
            executeDesktopPageOpsDecodePageImageStaged(
                createMockRunner(() => jsonReply),
                { kind: 'decodePageImage', inputPath, request: SAMPLE_IMAGE_REQUEST },
                {},
                stagedPath,
            ),
        ).toThrow(expect.objectContaining({ code: 'invalid-request' }));

        // Cross-check mismatches: decoded vs header, request, schema, and sink.
        const badDecodedCases: Array<{
            name: string;
            run: (io: IHostIoContext) => Uint8Array<ArrayBuffer>;
            expectedCode: 'invalid-request' | 'io' | 'too-large';
        }> = [
            {
                name: 'wrong width in report',
                run: (io) => {
                    writeFakeSink(io, SAMPLE_RGBA_BYTES);
                    return encodeWrittenReply(1, SAMPLE_RGBA_BYTES.byteLength, JSON.stringify(makeDecodedReport({ width: 3, height: 2 })));
                },
                expectedCode: 'invalid-request',
            },
            {
                name: 'wrong byteLength in report',
                run: (io) => {
                    writeFakeSink(io, SAMPLE_RGBA_BYTES);
                    return encodeWrittenReply(
                        1,
                        SAMPLE_RGBA_BYTES.byteLength,
                        JSON.stringify(makeDecodedReport({ byteLength: SAMPLE_RGBA_BYTES.byteLength + 4 })),
                    );
                },
                expectedCode: 'invalid-request',
            },
            {
                name: 'wrong format in report',
                run: (io) => {
                    writeFakeSink(io, SAMPLE_RGBA_BYTES);
                    return encodeWrittenReply(1, SAMPLE_RGBA_BYTES.byteLength, JSON.stringify({ ...makeDecodedReport(), format: 'rgb8' }));
                },
                expectedCode: 'invalid-request',
            },
            {
                name: 'wrong compatibility in report',
                run: (io) => {
                    writeFakeSink(io, SAMPLE_RGBA_BYTES);
                    return encodeWrittenReply(
                        1,
                        SAMPLE_RGBA_BYTES.byteLength,
                        JSON.stringify({ ...makeDecodedReport(), compatibility: 'lossy' }),
                    );
                },
                expectedCode: 'invalid-request',
            },
            {
                name: 'decoded with written pageCount 0',
                run: (io) => {
                    writeFakeSink(io, SAMPLE_RGBA_BYTES);
                    return encodeWrittenReply(0, SAMPLE_RGBA_BYTES.byteLength, JSON.stringify(makeDecodedReport()));
                },
                expectedCode: 'invalid-request',
            },
            {
                name: 'decoded with written pageCount 2',
                run: (io) => {
                    writeFakeSink(io, SAMPLE_RGBA_BYTES);
                    return encodeWrittenReply(2, SAMPLE_RGBA_BYTES.byteLength, JSON.stringify(makeDecodedReport()));
                },
                expectedCode: 'invalid-request',
            },
            {
                name: 'decoded with header length mismatch',
                run: (io) => {
                    writeFakeSink(io, SAMPLE_RGBA_BYTES);
                    return encodeWrittenReply(1, SAMPLE_RGBA_BYTES.byteLength - 4, JSON.stringify(makeDecodedReport()));
                },
                expectedCode: 'invalid-request',
            },
            {
                name: 'decoded with no sink writes',
                run: () => encodeWrittenReply(1, SAMPLE_RGBA_BYTES.byteLength, JSON.stringify(makeDecodedReport())),
                expectedCode: 'invalid-request',
            },
            {
                name: 'decoded with truncated file on disk',
                run: (io) => {
                    writeFileSync(io.sink!.path, SAMPLE_RGBA_BYTES.subarray(0, 4));
                    io.sink!.createdBySink = true;
                    io.sink!.writtenAny = true;
                    io.sink!.maxLen = SAMPLE_RGBA_BYTES.byteLength;
                    return encodeWrittenReply(1, SAMPLE_RGBA_BYTES.byteLength, JSON.stringify(makeDecodedReport()));
                },
                expectedCode: 'io',
            },
            {
                name: 'unsupported with written pageCount 1',
                run: () => encodeWrittenReply(1, 0, JSON.stringify({ status: 'unsupported', reason: 'bad' })),
                expectedCode: 'invalid-request',
            },
            {
                name: 'unsupported with non-zero header length',
                run: () => encodeWrittenReply(0, 4, JSON.stringify({ status: 'unsupported', reason: 'bad' })),
                expectedCode: 'invalid-request',
            },
            {
                name: 'unsupported with bytes written to sink',
                run: (io) => {
                    writeFakeSink(io, Uint8Array.of(1, 2, 3, 4));
                    return encodeWrittenReply(0, 0, JSON.stringify({ status: 'unsupported', reason: 'bad' }));
                },
                expectedCode: 'invalid-request',
            },
            {
                name: 'unsupported with stray file left on disk',
                run: (io) => {
                    writeFileSync(io.sink!.path, Uint8Array.of(1, 2, 3, 4));
                    return encodeWrittenReply(0, 0, JSON.stringify({ status: 'unsupported', reason: 'bad' }));
                },
                expectedCode: 'invalid-request',
            },
            {
                name: 'sink limit exceeded fails too-large',
                run: (io) => {
                    writeFakeSink(io, SAMPLE_RGBA_BYTES);
                    io.sink!.limitExceeded = true;
                    return encodeWrittenReply(1, SAMPLE_RGBA_BYTES.byteLength, JSON.stringify(makeDecodedReport()));
                },
                expectedCode: 'too-large',
            },
        ];

        for (const testCase of badDecodedCases) {
            expect(
                () =>
                    executeDesktopPageOpsDecodePageImageStaged(
                        createMockRunner((_frame, io) => testCase.run(io)),
                        { kind: 'decodePageImage', inputPath, request: SAMPLE_IMAGE_REQUEST },
                        {},
                        stagedPath,
                    ),
                testCase.name,
            ).toThrow(expect.objectContaining({ code: testCase.expectedCode }));
            expect(existsSync(stagedPath), testCase.name).toBe(false);
        }

        // Pre-existing staged path is rejected and NEVER unlinked.
        writeFileSync(stagedPath, 'keep-me');
        expect(() =>
            executeDesktopPageOpsDecodePageImageStaged(
                createMockRunner(() => encodeWrittenReply(0, 0, JSON.stringify({ status: 'unsupported', reason: 'unused' }))),
                { kind: 'decodePageImage', inputPath, request: SAMPLE_IMAGE_REQUEST },
                {},
                stagedPath,
            ),
        ).toThrow(expect.objectContaining({ code: 'invalid-request' }));
        expect(existsSync(stagedPath)).toBe(true);

        // Input witness change mid-decode rejects and unlinks staged output.
        const witnessStaged = join(dir, 'witness.rgba');
        expect(() =>
            executeDesktopPageOpsDecodePageImageStaged(
                createMockRunner((_frame, io) => {
                    writeFakeSink(io, SAMPLE_RGBA_BYTES);
                    appendFileSync(inputPath, '\n% modified mid-decode\n');
                    return encodeWrittenReply(1, SAMPLE_RGBA_BYTES.byteLength, JSON.stringify(makeDecodedReport()));
                }),
                { kind: 'decodePageImage', inputPath, request: SAMPLE_IMAGE_REQUEST },
                {},
                witnessStaged,
            ),
        ).toThrow(/Input PDF.*changed/u);
        expect(existsSync(witnessStaged)).toBe(false);
    });
});

describe('desktop PageOps worker client decodePageImage transport', () => {
    let tempDir = '';
    let inputPath = '';

    beforeAll(async () => {
        await import('@electron/native-tools/pdfPageOpsWorker');
    });

    afterAll(() => {
        mocks.workerPort?.removeAllListeners();
    });

    beforeEach(async () => {
        tempDir = await mkdtemp(join(tmpdir(), 'evb-page-image-client-'));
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

    it('roundtrips decoded (exact & near) and unsupported images via exclusive private files without binary utility IPC', async () => {
        let mode: 'exact' | 'near' | 'unsupported' = 'exact';
        let observedStagedPath = '';
        mocks.workerRunFileRequest = (_frame, io) => {
            observedStagedPath = io.sink!.path;
            if (mode === 'unsupported') {
                return encodeWrittenReply(0, 0, JSON.stringify({ status: 'unsupported', reason: 'unsupported filter' }));
            }
            writeFakeSink(io, SAMPLE_RGBA_BYTES);
            return encodeWrittenReply(1, SAMPLE_RGBA_BYTES.byteLength, JSON.stringify(makeDecodedReport({ compatibility: mode })));
        };
        const { lane, replies } = createRealWorkerRoundtripLane();
        setDesktopWasmOpenLaneForTests(lane.openLane);

        const exact = await runDesktopPageOpsWasm(
            '/wasm/evb-pdf-page-ops.wasm',
            { kind: 'decodePageImage', inputPath, request: SAMPLE_IMAGE_REQUEST },
            { maxResponseBytes: PDF_PAGE_IMAGE_MAX_REPORT_BYTES },
        );
        expect(exact.pixels).toEqual(SAMPLE_RGBA_BYTES);
        expect(lane.messages[0]!.host.pageImageOutputPath).toBe(observedStagedPath);
        expect(replies[0]!.data).toEqual({
            pixelsPath: observedStagedPath,
            byteLength: SAMPLE_RGBA_BYTES.byteLength,
        });
        expect(existsSync(observedStagedPath)).toBe(false);
        expect(readdirSync(tempDir)).toEqual(['sample.pdf']);

        mode = 'near';
        const near = await runDesktopPageOpsWasm('/wasm/evb-pdf-page-ops.wasm', {
            kind: 'decodePageImage',
            inputPath,
            request: SAMPLE_IMAGE_REQUEST,
        });
        expect(near.pixels).toEqual(SAMPLE_RGBA_BYTES);
        expect(readdirSync(tempDir)).toEqual(['sample.pdf']);

        mode = 'unsupported';
        const unsupported = await runDesktopPageOpsWasm('/wasm/evb-pdf-page-ops.wasm', {
            kind: 'decodePageImage',
            inputPath,
            request: SAMPLE_IMAGE_REQUEST,
        });
        expect(unsupported).toEqual({ pixels: null });
        expect(replies[2]!.data).toEqual({ pixelsPath: null, byteLength: 0 });
        expect(readdirSync(tempDir)).toEqual(['sample.pdf']);
    });

    it('sizes JobBroker resident memory by pixel budget and enforces enclosing lease bounds', async () => {
        const small = resolvePageOpsWasmResources({ kind: 'decodePageImage', inputPath, request: SAMPLE_IMAGE_REQUEST });
        expect(small).toEqual(PAGE_OPS_WASM_RESOURCES);

        const maxReq: TPdfPageImageRequest = { pageNumber: 1, resource: 'ImMax', width: 4096, height: 4096 };
        const maxRes = resolvePageOpsWasmResources({ kind: 'decodePageImage', inputPath, request: maxReq });
        expect(maxRes.estimatedResidentBytes).toBe(64 * 1024 * 1024 + PDF_PAGE_IMAGE_MAX_PIXELS * 8);

        // Enclosing broker lease with smaller resident budget rejects before opening a worker lane.
        const broker = new JobBroker({
            cpuTokens: 4,
            estimatedResidentBytes: 1024 * 1024 * 1024,
            nativeProcesses: 4,
            ioWeight: 4,
        });
        mocks.configuredBroker = broker;
        const lane = createFakeWorkerLane(() => {
            throw new Error('Should not open lane when enclosing lease is too small');
        });
        setDesktopWasmOpenLaneForTests(lane.openLane);

        await broker.run(
            {
                ownerId: 'test:small-lease',
                kind: 'pdf-page-ops',
                priority: 'user',
                admissionClass: 'leaf',
                memoryAdmissionTimeoutMs: null,
                resources: { cpuTokens: 1, estimatedResidentBytes: 128 * 1024 * 1024, nativeProcesses: 0, ioWeight: 1 },
            },
            async (brokerRun) => {
                await expect(
                    runDesktopPageOpsWasm(
                        '/wasm/evb-pdf-page-ops.wasm',
                        { kind: 'decodePageImage', inputPath, request: maxReq },
                        { brokerRun },
                    ),
                ).rejects.toThrow(RangeError);
            },
        );
        expect(lane.messages).toHaveLength(0);

        // Standalone run acquires a broker lease sized by resolvePageOpsWasmResources and releases it cleanly.
        let activeResidentDuringRun = 0;
        mocks.workerRunFileRequest = (_frame, io) => {
            activeResidentDuringRun = broker.getSnapshot().used.estimatedResidentBytes;
            writeFakeSink(io, SAMPLE_RGBA_BYTES);
            return encodeWrittenReply(1, SAMPLE_RGBA_BYTES.byteLength, JSON.stringify(makeDecodedReport()));
        };
        const { lane: standaloneLane } = createRealWorkerRoundtripLane();
        setDesktopWasmOpenLaneForTests(standaloneLane.openLane);
        const decoded = await runDesktopPageOpsWasm('/wasm/evb-pdf-page-ops.wasm', {
            kind: 'decodePageImage',
            inputPath,
            request: SAMPLE_IMAGE_REQUEST,
        });
        expect(decoded.pixels).toEqual(SAMPLE_RGBA_BYTES);
        expect(activeResidentDuringRun).toBe(PAGE_OPS_WASM_RESOURCES.estimatedResidentBytes);
        await shutdownPdfPageOpsWorkers();
        expect(broker.getSnapshot().used.estimatedResidentBytes).toBe(0);
        expect(readdirSync(tempDir)).toEqual(['sample.pdf']);
    });

    it('rejects invalid requests before opening a lane or creating private scratch', async () => {
        const lane = createFakeWorkerLane(() => {
            throw new Error('Should not open lane for invalid request');
        });
        setDesktopWasmOpenLaneForTests(lane.openLane);

        await expect(
            runDesktopPageOpsWasm('/wasm/evb-pdf-page-ops.wasm', {
                kind: 'decodePageImage',
                inputPath,
                request: { ...SAMPLE_IMAGE_REQUEST, width: 0 },
            }),
        ).rejects.toMatchObject({ code: 'invalid-request' });
        expect(lane.messages).toHaveLength(0);
        expect(readdirSync(tempDir)).toEqual(['sample.pdf']);
    });

    it('rejects malformed or tampered worker receipts at the client boundary and removes private scratch', async () => {
        const cases: Array<{
            name: string;
            expectedCode: 'native-failure' | 'io';
            replyFor: (expectedPath: string) => unknown;
        }> = [
            { name: 'null reply', expectedCode: 'native-failure', replyFor: () => null },
            { name: 'inline pixels object', expectedCode: 'native-failure', replyFor: () => ({ pixels: null }) },
            {
                name: 'wrong pixelsPath',
                expectedCode: 'native-failure',
                replyFor: () => ({ pixelsPath: inputPath, byteLength: SAMPLE_RGBA_BYTES.byteLength }),
            },
            {
                name: 'wrong byteLength',
                expectedCode: 'native-failure',
                replyFor: (expectedPath) => {
                    writeFileSync(expectedPath, SAMPLE_RGBA_BYTES);
                    return { pixelsPath: expectedPath, byteLength: SAMPLE_RGBA_BYTES.byteLength + 4 };
                },
            },
            {
                name: 'unsupported with non-zero byteLength',
                expectedCode: 'native-failure',
                replyFor: () => ({ pixelsPath: null, byteLength: 4 }),
            },
            {
                name: 'unsupported when worker left staged file on disk',
                expectedCode: 'native-failure',
                replyFor: (expectedPath) => {
                    writeFileSync(expectedPath, SAMPLE_RGBA_BYTES);
                    return { pixelsPath: null, byteLength: 0 };
                },
            },
            {
                name: 'file on disk shorter than receipt',
                expectedCode: 'io',
                replyFor: (expectedPath) => {
                    writeFileSync(expectedPath, SAMPLE_RGBA_BYTES.subarray(0, 8));
                    return { pixelsPath: expectedPath, byteLength: SAMPLE_RGBA_BYTES.byteLength };
                },
            },
            {
                name: 'file on disk larger than receipt',
                expectedCode: 'io',
                replyFor: (expectedPath) => {
                    writeFileSync(expectedPath, new Uint8Array(SAMPLE_RGBA_BYTES.byteLength + 4));
                    return { pixelsPath: expectedPath, byteLength: SAMPLE_RGBA_BYTES.byteLength };
                },
            },
        ];

        for (const testCase of cases) {
            const lane = createFakeWorkerLane((message, emit) => {
                const expectedPath = String(message.host.pageImageOutputPath);
                if (process.platform !== 'win32') {
                    const dirStat = lstatSync(join(expectedPath, '..'));
                    expect(dirStat.mode & 0o077).toBe(0);
                }
                emit({
                    id: message.id,
                    kind: 'decodePageImage',
                    ok: true,
                    data: testCase.replyFor(expectedPath),
                });
            });
            setDesktopWasmOpenLaneForTests(lane.openLane);

            await expect(
                runDesktopPageOpsWasm('/wasm/evb-pdf-page-ops.wasm', {
                    kind: 'decodePageImage',
                    inputPath,
                    request: SAMPLE_IMAGE_REQUEST,
                }),
                testCase.name,
            ).rejects.toMatchObject({ code: testCase.expectedCode });
            expect(readdirSync(tempDir), testCase.name).toEqual(['sample.pdf']);
            await shutdownPdfPageOpsWorkers();
        }
    });

    it('cleans up private scratch on worker native error, unexpected worker exit, and cancelGroup abort', async () => {
        // 1. Worker native error cleans up scratch before rejecting.
        mocks.workerRunFileRequest = (_frame, io) => {
            writeFakeSink(io, SAMPLE_RGBA_BYTES);
            throw new PdfPageOpsNativeError('encrypted', 'Encrypted PDF');
        };
        const { lane: errorLane } = createRealWorkerRoundtripLane();
        setDesktopWasmOpenLaneForTests(errorLane.openLane);
        await expect(
            runDesktopPageOpsWasm('/wasm/evb-pdf-page-ops.wasm', {
                kind: 'decodePageImage',
                inputPath,
                request: SAMPLE_IMAGE_REQUEST,
            }),
        ).rejects.toMatchObject({ code: 'encrypted' });
        expect(readdirSync(tempDir)).toEqual(['sample.pdf']);
        await shutdownPdfPageOpsWorkers();

        // 2. Unexpected worker exit after creating a staged file rolls back and deletes scratch.
        let crashedFile = '';
        const crashLane = createFakeWorkerLane((message, _emit, crash) => {
            crashedFile = String(message.host.pageImageOutputPath);
            writeFileSync(crashedFile, SAMPLE_RGBA_BYTES.subarray(0, 8));
            crash(137);
        });
        setDesktopWasmOpenLaneForTests(crashLane.openLane);
        await expect(
            runDesktopPageOpsWasm('/wasm/evb-pdf-page-ops.wasm', {
                kind: 'decodePageImage',
                inputPath,
                request: SAMPLE_IMAGE_REQUEST,
            }),
        ).rejects.toMatchObject({ code: 'DESKTOP_ENGINE_HOST_EXITED' });
        expect(existsSync(crashedFile)).toBe(false);
        expect(readdirSync(tempDir)).toEqual(['sample.pdf']);
        await shutdownPdfPageOpsWorkers();

        // 3. In-flight cancelGroup cancellation terminates worker and removes staged scratch.
        const posted = Promise.withResolvers<string>();
        const cancelLane = createFakeWorkerLane((message) => {
            const staged = String(message.host.pageImageOutputPath);
            writeFileSync(staged, SAMPLE_RGBA_BYTES.subarray(0, 12));
            posted.resolve(staged);
        });
        setDesktopWasmOpenLaneForTests(cancelLane.openLane);
        const scope = openCommandCancellationScope({ prefix: 'page-image-test' });
        try {
            const pending = runDesktopPageOpsWasm(
                '/wasm/evb-pdf-page-ops.wasm',
                { kind: 'decodePageImage', inputPath, request: SAMPLE_IMAGE_REQUEST },
                { cancelGroup: scope.name },
            );
            const staged = await posted.promise;
            expect(existsSync(staged)).toBe(true);
            scope.cancel();
            await expect(pending).rejects.toThrow(/canceled|aborted/iu);
            expect(cancelLane.terminateCount()).toBe(1);
            expect(existsSync(staged)).toBe(false);
            expect(readdirSync(tempDir)).toEqual(['sample.pdf']);
        } finally {
            scope.close();
        }
    });
});
