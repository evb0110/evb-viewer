import { EventEmitter } from 'node:events';
import { appendFileSync, existsSync, lstatSync, readdirSync, writeFileSync } from 'node:fs';
import { mkdtemp, rm, writeFile } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join, resolve } from 'node:path';
import { afterAll, afterEach, beforeAll, beforeEach, describe, expect, it, vi } from 'vitest';
import {
    BYTES_HEADER,
    FILE_REQUEST_HEADER,
    OPERATION_CODES,
    REQUEST_MAGIC,
    REQUEST_VERSION_FILES,
    RESPONSE_JSON,
    RESPONSE_VIEWER_SLICE,
    RESPONSE_WRITTEN,
    U32_BYTES,
    WRITTEN_HEADER,
} from '@contracts/browserPageOpsWasm.generated';
import { getDesktopPageOpsSessionAffinity, type TDesktopPageOpsRequest } from '@contracts/desktopPdfPageOps';
import {
    PDF_PAGE_IMAGE_MAX_PIXELS,
    PDF_VIEWER_SLICE_MAX_BYTES,
    type TPdfPageImageReport,
    type TPdfPageImageRequest,
    type TPdfPageTileRequest,
} from '@contracts/pdfPageImage';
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
    type IDesktopEngineLaneStartDescriptor,
} from '@electron/utils/desktopEngineHostProtocol';
import {
    getDesktopPageOpsWriteTarget,
    PDF_TILE_WASM_FILE_NAME,
    PdfPageOpsNativeError,
    resolvePdfTileWasmPath,
    type IDesktopPageOpsHostOptions,
} from '@node-runtime/pdfPageOpsHost';
import {
    executeDesktopPageOpsDecodePageImageStaged,
    executeDesktopPageOpsRequest,
    loadPdfTileWasmModule,
    PDF_VIEWER_SLICE_MAX_RESPONSE_BYTES,
    type IHostIoContext,
    type IPdfPageOpsWasmRunner,
} from '@node-runtime/pdfPageOpsWasmRunner';
import { WasmIntegrityError } from '@node-runtime/verifiedWasmLoader';
import type * as TAppTempDir from '@electron/utils/appTempDir';
import type * as TPdfPageTileModule from '@wasm-runtime/pdfPageTile';
import type * as TRunnerModule from '@node-runtime/pdfPageOpsWasmRunner';
import type * as TVerifiedWasmLoaderModule from '@node-runtime/verifiedWasmLoader';

const FAKE_TILE_MODULE = { brand: 'fake-pdf-tile-module' } as unknown as WebAssembly.Module;
const FAKE_TILE_SHA256 = 'a'.repeat(64);

const mocks = vi.hoisted(() => ({
    workerPageOpsWasmPath: '/tools/wasm/evb-pdf-page-ops.wasm',
    appTempDir: '',
    workerPort: null as EventEmitter | null,
    workerPostMessage: vi.fn<(reply: Record<string, unknown>, transfer?: readonly unknown[]) => void>(),
    workerRunFileRequest: null as
        | ((request: Uint8Array, io: IHostIoContext, options?: { wipeInput?: boolean; maxOutputBytes?: number }) => Uint8Array<ArrayBuffer>)
        | null,
    closeTile: vi.fn(),
    tileMemoryBytes: 0,
    renderPdfPageTile: vi.fn<(module: WebAssembly.Module, slice: Uint8Array, request: TPdfPageTileRequest) => Uint8Array<ArrayBuffer>>(),
    readExpectedDesktopWasmSha256: vi.fn<typeof TVerifiedWasmLoaderModule.readExpectedDesktopWasmSha256>(),
    loadVerifiedWasmModule: vi.fn<typeof TVerifiedWasmLoaderModule.loadVerifiedWasmModule>(),
    loadVerifiedWasmModuleSync: vi.fn<typeof TVerifiedWasmLoaderModule.loadVerifiedWasmModuleSync>(),
    readWasmFileIdentitySync: vi.fn<(filePath: string) => string | null>(),
}));

vi.mock('node:worker_threads', async (importOriginal) => {
    const actual = await importOriginal<typeof import('node:worker_threads')>();
    const { EventEmitter: Port } = await import('node:events');
    mocks.workerPort = new Port();
    return {
        ...actual,
        parentPort: Object.assign(mocks.workerPort, { postMessage: mocks.workerPostMessage }),
        workerData: { kind: 'page-ops', wasmModule: {} as WebAssembly.Module, wasmPath: mocks.workerPageOpsWasmPath },
    };
});

vi.mock('@wasm-runtime/pdfPageTile', async (importOriginal) => {
    const actual = await importOriginal<typeof TPdfPageTileModule>();
    const openFakeSession = (module: WebAssembly.Module, slice: Uint8Array) => ({
        render: (request: TPdfPageTileRequest) => mocks.renderPdfPageTile(module, slice, request),
        close: mocks.closeTile,
        get memory() {
            return { buffer: { byteLength: mocks.tileMemoryBytes } } as WebAssembly.Memory;
        },
        get closed() {
            return false;
        },
    });
    return {
        ...actual,
        openPdfPageTileSession: openFakeSession,
        createPdfPageTileRunner: (module: WebAssembly.Module) => ({
            openSlice: (slice: Uint8Array) => openFakeSession(module, slice),
            dispose: mocks.closeTile,
            get memory() {
                return { buffer: { byteLength: mocks.tileMemoryBytes } } as WebAssembly.Memory;
            },
        }),
    };
});

vi.mock('@node-runtime/verifiedWasmLoader', async (importOriginal) => {
    const actual = await importOriginal<typeof TVerifiedWasmLoaderModule>();
    return {
        ...actual,
        readExpectedDesktopWasmSha256: (...args: Parameters<typeof actual.readExpectedDesktopWasmSha256>) =>
            mocks.readExpectedDesktopWasmSha256(...args),
        loadVerifiedWasmModule: (...args: Parameters<typeof actual.loadVerifiedWasmModule>) => mocks.loadVerifiedWasmModule(...args),
        loadVerifiedWasmModuleSync: (...args: Parameters<typeof actual.loadVerifiedWasmModuleSync>) =>
            mocks.loadVerifiedWasmModuleSync(...args),
        readWasmFileIdentitySync: (...args: Parameters<typeof actual.readWasmFileIdentitySync>) => mocks.readWasmFileIdentitySync(...args),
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

const WORKER_PAGE_OPS_WASM_PATH = mocks.workerPageOpsWasmPath;

const textEncoder = new TextEncoder();
const textDecoder = new TextDecoder();

const SAMPLE_TILE_REQUEST: TPdfPageTileRequest = {
    pageNumber: 3,
    width: 2,
    height: 3,
    matrix: [2, 0, 0, -2, 0, 600],
    opaque: true,
    intent: 'display',
    box: 'view',
    hiddenAnnotationIds: ['annot-1'],
    annotationId: 'annot-2',
};

const SAMPLE_IMAGE_REQUEST: TPdfPageImageRequest = {
    pageNumber: 2,
    resource: 'Im0',
    width: 2,
    height: 3,
};

const SAMPLE_SLICE_BYTES = textEncoder.encode('%PDF-1.7\n% synthetic viewer slice\n%%EOF\n');

const SAMPLE_RGBA_BYTES = new Uint8Array(
    new Uint8Array([11, 22, 33, 255, 44, 55, 66, 255, 77, 88, 99, 255, 110, 120, 130, 255, 140, 150, 160, 200, 170, 180, 190, 255]).buffer,
);

function encodeViewerSliceReply(
    slice: Uint8Array,
    kind = RESPONSE_VIEWER_SLICE,
    declaredLength = slice.byteLength,
): Uint8Array<ArrayBuffer> {
    const buffer = new Uint8Array(new ArrayBuffer(BYTES_HEADER.bytes + slice.byteLength));
    const view = new DataView(buffer.buffer);
    view.setUint32(BYTES_HEADER.kind, kind, true);
    view.setUint32(BYTES_HEADER.dataLength, declaredLength, true);
    buffer.set(slice, BYTES_HEADER.bytes);
    return buffer;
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

function makeDecodedReport(): Extract<TPdfPageImageReport, { status: 'decoded' }> {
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
    };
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
    kind?: TDesktopPageOpsRequest['kind'];
    request?: TDesktopPageOpsRequest;
    requestJsonPath?: string;
    requestJsonByteLength?: number;
    host: IDesktopPageOpsHostOptions & Record<string, unknown>;
}

function createFakeWorkerLane(
    onMessage: (message: ICapturedWireMessage, emit: (reply: Record<string, unknown>) => void, crash: (code?: number) => void) => void,
): {
    openLane: (family: TDesktopWasmEngineFamily, start: IDesktopEngineLaneStartDescriptor) => IDesktopWasmLaneHandle;
    starts: IDesktopEngineLaneStartDescriptor[];
    messages: ICapturedWireMessage[];
    terminateCount: () => number;
} {
    const starts: IDesktopEngineLaneStartDescriptor[] = [];
    const messages: ICapturedWireMessage[] = [];
    let terminates = 0;

    const openLane = (_family: TDesktopWasmEngineFamily, start: IDesktopEngineLaneStartDescriptor): IDesktopWasmLaneHandle => {
        starts.push(start);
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
        starts,
        messages,
        terminateCount: () => terminates,
    };
}

function resetTileMocks() {
    mocks.tileMemoryBytes = 1024;
    mocks.closeTile.mockReset();
    mocks.readExpectedDesktopWasmSha256.mockReset().mockReturnValue(FAKE_TILE_SHA256);
    mocks.loadVerifiedWasmModule.mockReset().mockResolvedValue({ module: FAKE_TILE_MODULE, sha256: FAKE_TILE_SHA256 });
    mocks.loadVerifiedWasmModuleSync.mockReset().mockReturnValue({ module: FAKE_TILE_MODULE, sha256: FAKE_TILE_SHA256 });
    mocks.readWasmFileIdentitySync.mockReset().mockReturnValue('1:2:3:4:5');
    mocks.renderPdfPageTile.mockReset().mockImplementation((_module, _slice, req) => {
        const out = new Uint8Array(new ArrayBuffer(req.width * req.height * 4));
        if (out.byteLength === SAMPLE_RGBA_BYTES.byteLength) {
            out.set(SAMPLE_RGBA_BYTES);
        } else {
            out.fill(0x7f);
        }
        return out;
    });
}

describe('desktop PageOps tile runner transport', () => {
    let dir = '';
    let inputPath = '';

    beforeEach(async () => {
        resetTileMocks();
        dir = await mkdtemp(join(tmpdir(), 'evb-page-tile-runner-'));
        inputPath = join(dir, 'sample.pdf');
        await writeFile(inputPath, '%PDF-1.7\n%%EOF\n');
    });

    afterEach(async () => {
        await rm(dir, { recursive: true, force: true });
    });

    it('encodes op 55 with no sink, sourceCount=1, afterPage=0, pages=[pageNumber], options JSON tail, and renders staged & non-staged tiles', () => {
        const frames: Array<{
            magic: string;
            version: number;
            operation: number;
            sourceCount: number;
            afterPage: number;
            pages: number[];
            tailJson: unknown;
            hasSink: boolean;
            sourceCountInIo: number;
            source0HasFd: boolean;
            maxOutputBytes: number | undefined;
        }> = [];

        const runner = createMockRunner((frame, io, options) => {
            const view = new DataView(frame.buffer, frame.byteOffset, frame.byteLength);
            const pageCount = view.getUint32(FILE_REQUEST_HEADER.pageCount, true);
            const pages: number[] = [];
            for (let i = 0; i < pageCount; i += 1) {
                pages.push(view.getUint32(FILE_REQUEST_HEADER.bytes + i * U32_BYTES, true));
            }
            const tailBytes = frame.subarray(FILE_REQUEST_HEADER.bytes + pageCount * U32_BYTES);
            frames.push({
                magic: textDecoder.decode(frame.subarray(FILE_REQUEST_HEADER.magic, FILE_REQUEST_HEADER.version)),
                version: view.getUint32(FILE_REQUEST_HEADER.version, true),
                operation: view.getUint32(FILE_REQUEST_HEADER.operation, true),
                sourceCount: view.getUint32(FILE_REQUEST_HEADER.sourceCount, true),
                afterPage: view.getUint32(FILE_REQUEST_HEADER.afterPage, true),
                pages,
                tailJson: JSON.parse(textDecoder.decode(tailBytes)) as unknown,
                hasSink: io.sink !== null,
                sourceCountInIo: io.sources.length,
                source0HasFd: io.sources[0]?.fd !== null,
                maxOutputBytes: options?.maxOutputBytes,
            });
            return encodeViewerSliceReply(SAMPLE_SLICE_BYTES);
        });

        const request: TDesktopPageOpsRequest<'decodePageImage'> = {
            kind: 'decodePageImage',
            inputPath,
            request: SAMPLE_TILE_REQUEST,
        };
        expect(getDesktopPageOpsWriteTarget(request)).toBeNull();
        expect(getDesktopPageOpsSessionAffinity(request)).toBeNull();
        expect(OPERATION_CODES.readViewerSlice).toBe(55);
        expect(PDF_VIEWER_SLICE_MAX_RESPONSE_BYTES).toBe(PDF_VIEWER_SLICE_MAX_BYTES + BYTES_HEADER.bytes);

        // Non-staged dispatch returns RGBA directly without touching disk staging.
        const directResult = executeDesktopPageOpsRequest(runner, request, { tileWasmModule: FAKE_TILE_MODULE });
        expect(directResult.pixels).toEqual(SAMPLE_RGBA_BYTES);
        expect(mocks.renderPdfPageTile).toHaveBeenCalledTimes(1);
        expect(mocks.renderPdfPageTile).toHaveBeenCalledWith(FAKE_TILE_MODULE, SAMPLE_SLICE_BYTES, SAMPLE_TILE_REQUEST);

        // Staged dispatch writes exclusive 0o600 file with exact RGBA bytes.
        const stagedPath = join(dir, 'tile-staged.rgba');
        const stagedOutcome = executeDesktopPageOpsDecodePageImageStaged(runner, request, { tileWasmModule: FAKE_TILE_MODULE }, stagedPath);
        expect(stagedOutcome).toEqual({ written: true, byteLength: SAMPLE_RGBA_BYTES.byteLength });
        const st = lstatSync(stagedPath);
        expect(st.isFile()).toBe(true);
        expect(st.size).toBe(SAMPLE_RGBA_BYTES.byteLength);
        if (process.platform !== 'win32') {
            expect(st.mode & 0o077).toBe(0);
        }

        expect(frames[0]).toEqual({
            magic: REQUEST_MAGIC,
            version: REQUEST_VERSION_FILES,
            operation: OPERATION_CODES.readViewerSlice,
            sourceCount: 1,
            afterPage: 0,
            pages: [SAMPLE_TILE_REQUEST.pageNumber],
            tailJson: {
                intent: SAMPLE_TILE_REQUEST.intent,
                box: SAMPLE_TILE_REQUEST.box,
                hiddenAnnotationIds: SAMPLE_TILE_REQUEST.hiddenAnnotationIds,
                annotationId: SAMPLE_TILE_REQUEST.annotationId,
            },
            hasSink: false,
            sourceCountInIo: 1,
            source0HasFd: true,
            maxOutputBytes: PDF_VIEWER_SLICE_MAX_BYTES + BYTES_HEADER.bytes,
        });
    });

    it('keeps one prepared page within the memory and slice limits and discards it on failure', () => {
        const read = vi.fn(() => encodeViewerSliceReply(SAMPLE_SLICE_BYTES));
        const runner = createMockRunner(read);
        runner.viewerSessionId = () => 1;
        const paint = (request = SAMPLE_TILE_REQUEST, maxResponseBytes = PDF_VIEWER_SLICE_MAX_BYTES) =>
            executeDesktopPageOpsRequest(
                runner,
                { kind: 'decodePageImage', inputPath, request },
                { tileWasmModule: FAKE_TILE_MODULE, maxResponseBytes },
            );

        paint();
        paint({ ...SAMPLE_TILE_REQUEST, width: 4 });
        expect(read).toHaveBeenCalledTimes(1);
        paint({ ...SAMPLE_TILE_REQUEST, hiddenAnnotationIds: [] });
        expect(mocks.closeTile).toHaveBeenCalledTimes(1);
        expect(read).toHaveBeenCalledTimes(2);
        paint();
        expect(() => paint(SAMPLE_TILE_REQUEST, 1)).toThrow(expect.objectContaining({ code: 'too-large' }));
        expect(read).toHaveBeenCalledTimes(4);
        paint();
        mocks.renderPdfPageTile.mockImplementationOnce(() => {
            throw new Error('tile trap');
        });
        expect(() => paint()).toThrow('tile trap');
        paint();
        expect(read).toHaveBeenCalledTimes(6);
        mocks.tileMemoryBytes = 65 * 1024 * 1024;
        paint();
        paint();
        expect(read).toHaveBeenCalledTimes(7);
    });

    it('keeps expensive prepared geometry across zooms only while the combined worker fits', () => {
        const read = vi.fn(() => encodeViewerSliceReply(SAMPLE_SLICE_BYTES));
        const runner = createMockRunner(read);
        runner.viewerSessionId = () => 1;
        const paint = (width: number) =>
            executeDesktopPageOpsRequest(
                runner,
                { kind: 'decodePageImage', inputPath, request: { ...SAMPLE_TILE_REQUEST, width } },
                { tileWasmModule: FAKE_TILE_MODULE },
            );
        const mib = 1024 * 1024;
        const disposition = runner.readWorkerMemoryDisposition;
        runner.readWorkerMemoryDisposition = () => {
            const sample = disposition();
            const retainedLinearBytes = sample.retainedLinearBytes + mocks.tileMemoryBytes;
            return { ...sample, retainedLinearBytes, retireWorker: retainedLinearBytes > sample.retirementLimitBytes };
        };
        mocks.tileMemoryBytes = 75 * mib;
        paint(4);
        mocks.tileMemoryBytes = 96 * mib;
        paint(6);
        expect(read).toHaveBeenCalledTimes(1);
        expect(mocks.closeTile).not.toHaveBeenCalled();
        // 128 MiB budget includes the 64 KiB page-ops instance.
        mocks.tileMemoryBytes = 128 * mib;
        paint(8);
        expect(mocks.closeTile).toHaveBeenCalledTimes(1);
        paint(10);
        expect(read).toHaveBeenCalledTimes(2);
    });

    it('preserves op 53 image requests untouched without calling tile loader or renderer', () => {
        let observedOp = -1;
        let observedHasSink = false;
        const runner = createMockRunner((frame, io) => {
            const view = new DataView(frame.buffer, frame.byteOffset, frame.byteLength);
            observedOp = view.getUint32(FILE_REQUEST_HEADER.operation, true);
            observedHasSink = io.sink !== null;
            if (io.sink!.memoryBuffer !== undefined) {
                io.sink!.memoryBuffer.set(SAMPLE_RGBA_BYTES, 0);
            } else {
                writeFileSync(io.sink!.path, SAMPLE_RGBA_BYTES, { mode: 0o600 });
                io.sink!.createdBySink = true;
            }
            io.sink!.writtenAny = true;
            io.sink!.maxLen = SAMPLE_RGBA_BYTES.byteLength;
            return encodeWrittenReply(1, SAMPLE_RGBA_BYTES.byteLength, JSON.stringify(makeDecodedReport()));
        });

        const result = executeDesktopPageOpsRequest(runner, {
            kind: 'decodePageImage',
            inputPath,
            request: SAMPLE_IMAGE_REQUEST,
        });
        expect(result.pixels).toEqual(SAMPLE_RGBA_BYTES);
        expect(observedOp).toBe(OPERATION_CODES.decodePageImageFile);
        expect(observedHasSink).toBe(true);
        expect(mocks.renderPdfPageTile).not.toHaveBeenCalled();
        expect(mocks.loadVerifiedWasmModule).not.toHaveBeenCalled();
        expect(mocks.loadVerifiedWasmModuleSync).not.toHaveBeenCalled();
    });

    it('resolves evb-pdf-tile.wasm alongside evb-pdf-page-ops.wasm and verifies via verifiedWasmLoader pdf-tile role', async () => {
        const siblingPath = resolvePdfTileWasmPath({ pageOpsWasmPath: WORKER_PAGE_OPS_WASM_PATH });
        expect(siblingPath).toBe(join(resolve('/tools/wasm'), PDF_TILE_WASM_FILE_NAME));

        const loaded = await loadPdfTileWasmModule({ pageOpsWasmPath: WORKER_PAGE_OPS_WASM_PATH });
        expect(loaded).toBe(FAKE_TILE_MODULE);
        expect(mocks.readExpectedDesktopWasmSha256).toHaveBeenCalledWith('pdf-tile', {
            explicit: undefined,
            stagedArtifactId: 'pdf-tile',
        });
        expect(mocks.loadVerifiedWasmModule).toHaveBeenCalledWith({
            role: 'pdf-tile',
            filePath: siblingPath,
            expectedSha256: FAKE_TILE_SHA256,
            expectedFileIdentity: undefined,
        });
    });

    it('enforces slice byte ceilings, frame validation, witness checks, renderer errors, and staged path guards', () => {
        const stagedPath = join(dir, 'tile-failure.rgba');

        // Tighter maxResponseBytes propagates to maxOutputBytes and rejects oversized slice as too-large.
        let observedLimit: number | undefined;
        expect(() =>
            executeDesktopPageOpsDecodePageImageStaged(
                createMockRunner((_frame, _io, options) => {
                    observedLimit = options?.maxOutputBytes;
                    return encodeViewerSliceReply(new Uint8Array(16).fill(1));
                }),
                { kind: 'decodePageImage', inputPath, request: SAMPLE_TILE_REQUEST },
                { maxResponseBytes: 8, tileWasmModule: FAKE_TILE_MODULE },
                stagedPath,
            ),
        ).toThrow(expect.objectContaining({ code: 'too-large' }));
        expect(observedLimit).toBe(8 + BYTES_HEADER.bytes);
        expect(existsSync(stagedPath)).toBe(false);

        // Oversized caller maxResponseBytes clamps to PDF_VIEWER_SLICE_MAX_BYTES + BYTES_HEADER.bytes.
        let clampedLimit: number | undefined;
        executeDesktopPageOpsRequest(
            createMockRunner((_frame, _io, options) => {
                clampedLimit = options?.maxOutputBytes;
                return encodeViewerSliceReply(SAMPLE_SLICE_BYTES);
            }),
            { kind: 'decodePageImage', inputPath, request: SAMPLE_TILE_REQUEST },
            { maxResponseBytes: PDF_VIEWER_SLICE_MAX_BYTES * 2, tileWasmModule: FAKE_TILE_MODULE },
        );
        expect(clampedLimit).toBe(PDF_VIEWER_SLICE_MAX_BYTES + BYTES_HEADER.bytes);

        // Wrong response kind / empty slice / declared length mismatch reject as invalid-request.
        const badFrames: Array<{ name: string; bytes: Uint8Array<ArrayBuffer> }> = [
            { name: 'wrong kind (JSON)', bytes: encodeViewerSliceReply(SAMPLE_SLICE_BYTES, RESPONSE_JSON) },
            { name: 'empty slice', bytes: encodeViewerSliceReply(new Uint8Array(0)) },
            {
                name: 'length mismatch',
                bytes: encodeViewerSliceReply(SAMPLE_SLICE_BYTES, RESPONSE_VIEWER_SLICE, SAMPLE_SLICE_BYTES.byteLength + 4),
            },
            { name: 'truncated header', bytes: new Uint8Array(new ArrayBuffer(4)) },
        ];
        for (const testCase of badFrames) {
            expect(
                () =>
                    executeDesktopPageOpsDecodePageImageStaged(
                        createMockRunner(() => testCase.bytes),
                        { kind: 'decodePageImage', inputPath, request: SAMPLE_TILE_REQUEST },
                        { tileWasmModule: FAKE_TILE_MODULE },
                        stagedPath,
                    ),
                testCase.name,
            ).toThrow(expect.objectContaining({ code: 'invalid-request' }));
            expect(existsSync(stagedPath), testCase.name).toBe(false);
        }

        // Input witness change mid-slice rejects with io and never invokes tile renderer or stages output.
        mocks.renderPdfPageTile.mockClear();
        expect(() =>
            executeDesktopPageOpsDecodePageImageStaged(
                createMockRunner(() => {
                    appendFileSync(inputPath, '\n% modified mid-slice\n');
                    return encodeViewerSliceReply(SAMPLE_SLICE_BYTES);
                }),
                { kind: 'decodePageImage', inputPath, request: SAMPLE_TILE_REQUEST },
                { tileWasmModule: FAKE_TILE_MODULE },
                stagedPath,
            ),
        ).toThrow(/Input PDF.*changed/u);
        expect(mocks.renderPdfPageTile).not.toHaveBeenCalled();
        expect(existsSync(stagedPath)).toBe(false);

        // Tile renderer wrong byte length rejects with native-failure and leaves no staged file.
        mocks.renderPdfPageTile.mockReturnValueOnce(new Uint8Array(new ArrayBuffer(4)));
        expect(() =>
            executeDesktopPageOpsDecodePageImageStaged(
                createMockRunner(() => encodeViewerSliceReply(SAMPLE_SLICE_BYTES)),
                { kind: 'decodePageImage', inputPath, request: SAMPLE_TILE_REQUEST },
                { tileWasmModule: FAKE_TILE_MODULE },
                stagedPath,
            ),
        ).toThrow(expect.objectContaining({ code: 'native-failure' }));
        expect(existsSync(stagedPath)).toBe(false);

        // Tile renderer throw propagates cleanly and leaves no staged file.
        mocks.renderPdfPageTile.mockImplementationOnce(() => {
            throw new Error('tile renderer trapped');
        });
        expect(() =>
            executeDesktopPageOpsDecodePageImageStaged(
                createMockRunner(() => encodeViewerSliceReply(SAMPLE_SLICE_BYTES)),
                { kind: 'decodePageImage', inputPath, request: SAMPLE_TILE_REQUEST },
                { tileWasmModule: FAKE_TILE_MODULE },
                stagedPath,
            ),
        ).toThrow('tile renderer trapped');
        expect(existsSync(stagedPath)).toBe(false);

        // Pre-existing staged path is rejected and NEVER unlinked.
        writeFileSync(stagedPath, 'keep-existing');
        expect(() =>
            executeDesktopPageOpsDecodePageImageStaged(
                createMockRunner(() => encodeViewerSliceReply(SAMPLE_SLICE_BYTES)),
                { kind: 'decodePageImage', inputPath, request: SAMPLE_TILE_REQUEST },
                { tileWasmModule: FAKE_TILE_MODULE },
                stagedPath,
            ),
        ).toThrow(expect.objectContaining({ code: 'invalid-request' }));
        expect(existsSync(stagedPath)).toBe(true);
    });

    it('rejects invalid tile requests before invoking WASM or loading evb-pdf-tile.wasm', () => {
        let called = false;
        const neverCalled = createMockRunner(() => {
            called = true;
            return encodeViewerSliceReply(SAMPLE_SLICE_BYTES);
        });
        const badRequests: unknown[] = [
            { ...SAMPLE_TILE_REQUEST, pageNumber: 0 },
            { ...SAMPLE_TILE_REQUEST, width: 0 },
            { ...SAMPLE_TILE_REQUEST, height: 32_769 },
            { ...SAMPLE_TILE_REQUEST, width: 4097, height: 4097 },
            { ...SAMPLE_TILE_REQUEST, matrix: [1, 2, 2, 4, 0, 0] }, // singular determinant = 0
            { ...SAMPLE_TILE_REQUEST, matrix: [Number.NaN, 0, 0, 1, 0, 0] },
            { ...SAMPLE_TILE_REQUEST, intent: 'invalid' },
            { ...SAMPLE_TILE_REQUEST, box: 'crop' },
            { ...SAMPLE_TILE_REQUEST, extra: true },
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
        expect(mocks.loadVerifiedWasmModuleSync).not.toHaveBeenCalled();
        expect(mocks.renderPdfPageTile).not.toHaveBeenCalled();
    });
});

describe('desktop PageOps worker & client tile transport', () => {
    let tempDir = '';
    let inputPath = '';

    beforeAll(async () => {
        resetTileMocks();
        await import('@electron/native-tools/pdfPageOpsWorker');
    });

    afterAll(() => {
        mocks.workerPort?.removeAllListeners();
    });

    beforeEach(async () => {
        resetTileMocks();
        tempDir = await mkdtemp(join(tmpdir(), 'evb-page-tile-client-'));
        inputPath = join(tempDir, 'sample.pdf');
        await writeFile(inputPath, '%PDF-1.7\n%%EOF\n');
        mocks.appTempDir = tempDir;
        mocks.workerPostMessage.mockReset();
        mocks.workerRunFileRequest = null;
    });

    afterEach(async () => {
        await shutdownPdfPageOpsWorkers();
        setDesktopWasmOpenLaneForTests(null);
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

    it('routes successive zooms back to the idle worker that prepared the page', async () => {
        const held = Promise.withResolvers<() => void>();
        const reply = (message: ICapturedWireMessage, emit: (value: Record<string, unknown>) => void) => {
            emit({ id: message.id, kind: 'decodePageImage', ok: true, data: { pixels: SAMPLE_RGBA_BYTES } });
        };
        const first = createFakeWorkerLane((message, emit) => {
            if (first.messages.length === 1) {
                held.resolve(() => reply(message, emit));
            } else {
                reply(message, emit);
            }
        });
        const second = createFakeWorkerLane(reply);
        setDesktopWasmOpenLaneForTests((family, start) => (first.starts.length ? second : first).openLane(family, start));
        const render = (pageNumber: number, scale: number) =>
            runDesktopPageOpsWasm(WORKER_PAGE_OPS_WASM_PATH, {
                kind: 'decodePageImage',
                inputPath,
                request: { ...SAMPLE_TILE_REQUEST, pageNumber, matrix: [scale, 0, 0, -scale, 0, 600] },
            });
        const pageOne = render(1, 1);
        const finish = await held.promise;
        await render(2, 1);
        finish();
        await pageOne;
        await render(1, 2);
        await render(2, 2);
        expect(first.messages).toHaveLength(2);
        expect(second.messages).toHaveLength(2);
    });

    it('keeps both drawings prepared when metadata and an earlier image read also match an idle worker', async () => {
        const held = Promise.withResolvers<() => void>();
        const reply = (message: ICapturedWireMessage, emit: (value: Record<string, unknown>) => void) => {
            const kind = message.request?.kind;
            // The worker sends the catalog as JSON text chunks.
            emit({
                id: message.id,
                kind,
                ok: true,
                data: kind === 'decodePageImage' ? { pixels: SAMPLE_RGBA_BYTES } : { catalogJsonChunks: ['{}'] },
            });
        };
        const spare = createFakeWorkerLane((message, emit) => {
            if (spare.messages.length === 1) {
                held.resolve(() => reply(message, emit));
            } else {
                reply(message, emit);
            }
        });
        const drawing = createFakeWorkerLane(reply);
        setDesktopWasmOpenLaneForTests((family, start) => (spare.starts.length ? drawing : spare).openLane(family, start));
        const other = join(tempDir, 'other.pdf');
        const paint = (source: string, request: TPdfPageImageRequest = SAMPLE_TILE_REQUEST) =>
            runDesktopPageOpsWasm(WORKER_PAGE_OPS_WASM_PATH, { kind: 'decodePageImage', inputPath: source, request });
        const catalog = () => runDesktopPageOpsWasm(WORKER_PAGE_OPS_WASM_PATH, { kind: 'readCatalog', inputPath: other });
        const pending = catalog();
        const finish = await held.promise;
        // The first worker is busy. The second has read both files but only
        // prepared the first drawing. It is first in idle order after finish.
        await paint(other, SAMPLE_IMAGE_REQUEST);
        await paint(inputPath);
        finish();
        await pending;
        await catalog();
        await paint(other);
        await paint(inputPath);
        await paint(other);
        const drawingSources = (lane: typeof spare) =>
            lane.messages.flatMap(({ request }) =>
                request?.kind === 'decodePageImage' && 'matrix' in request.request ? [request.inputPath] : [],
            );
        expect(drawingSources(drawing)).toEqual([inputPath, inputPath]);
        expect(drawingSources(spare)).toEqual([other, other]);
        expect(drawing.messages.some(({ request }) => request?.kind === 'readCatalog')).toBe(false);
    });

    it('lazily loads evb-pdf-tile.wasm on first tile request (not on op53), caches it across renders, and returns RGBA in memory without disk staging', async () => {
        // First run an op53 image request through the real worker: tile loader must NOT be called.
        mocks.workerRunFileRequest = (_frame, io) => {
            expect(io.sink?.memoryBuffer).toBeInstanceOf(Uint8Array);
            io.sink!.memoryBuffer!.set(SAMPLE_RGBA_BYTES, 0);
            io.sink!.writtenAny = true;
            io.sink!.maxLen = SAMPLE_RGBA_BYTES.byteLength;
            return encodeWrittenReply(1, SAMPLE_RGBA_BYTES.byteLength, JSON.stringify(makeDecodedReport()));
        };
        const { lane, replies } = createRealWorkerRoundtripLane();
        setDesktopWasmOpenLaneForTests(lane.openLane);

        const imageResult = await runDesktopPageOpsWasm(WORKER_PAGE_OPS_WASM_PATH, {
            kind: 'decodePageImage',
            inputPath,
            request: SAMPLE_IMAGE_REQUEST,
        });
        expect(imageResult.pixels).toEqual(SAMPLE_RGBA_BYTES);
        expect(lane.starts[0]?.workerData).toMatchObject({ kind: 'page-ops', wasmPath: WORKER_PAGE_OPS_WASM_PATH });
        expect(mocks.loadVerifiedWasmModule).not.toHaveBeenCalled();

        // Now run a tile request: worker lazily loads evb-pdf-tile.wasm alongside evb-pdf-page-ops.wasm.
        mocks.workerRunFileRequest = (_frame, io) => {
            expect(io.sink).toBeNull();
            return encodeViewerSliceReply(SAMPLE_SLICE_BYTES);
        };
        const firstTile = await runDesktopPageOpsWasm(WORKER_PAGE_OPS_WASM_PATH, {
            kind: 'decodePageImage',
            inputPath,
            request: SAMPLE_TILE_REQUEST,
        });
        expect(firstTile.pixels).toEqual(SAMPLE_RGBA_BYTES);
        expect(mocks.loadVerifiedWasmModule).toHaveBeenCalledTimes(1);
        expect(mocks.loadVerifiedWasmModule).toHaveBeenCalledWith({
            role: 'pdf-tile',
            filePath: join(resolve('/tools/wasm'), PDF_TILE_WASM_FILE_NAME),
            expectedSha256: FAKE_TILE_SHA256,
            expectedFileIdentity: undefined,
        });
        // IPC reply carries the bounded binary RGBA pixels directly in RAM without disk staging.
        expect(lane.messages[1]!.host.pageImageOutputPath).toBeUndefined();
        expect(replies[1]!.data).toEqual({
            pixels: SAMPLE_RGBA_BYTES,
        });
        expect(readdirSync(tempDir)).toEqual(['sample.pdf']);

        // Second tile request reuses the cached tile module in the worker without reloading.
        const secondTile = await runDesktopPageOpsWasm(WORKER_PAGE_OPS_WASM_PATH, {
            kind: 'decodePageImage',
            inputPath,
            request: { ...SAMPLE_TILE_REQUEST, pageNumber: 4 },
        });
        expect(secondTile.pixels).toEqual(SAMPLE_RGBA_BYTES);
        expect(mocks.loadVerifiedWasmModule).toHaveBeenCalledTimes(1);
        expect(readdirSync(tempDir)).toEqual(['sample.pdf']);
    });

    it('supports non-staged worker dispatch with ArrayBuffer transfer and large spilled tile requests', async () => {
        mocks.workerRunFileRequest = () => encodeViewerSliceReply(SAMPLE_SLICE_BYTES);

        // Non-staged worker dispatch (no pageImageOutputPath) transfers pixels.buffer directly.
        const replyPromise = new Promise<{ reply: Record<string, unknown>; transfer: readonly unknown[] | undefined }>((resolveReply) => {
            mocks.workerPostMessage.mockImplementationOnce((reply, transfer) => {
                resolveReply({ reply, transfer });
            });
        });
        mocks.workerPort!.emit('message', {
            id: 77,
            request: { kind: 'decodePageImage', inputPath, request: SAMPLE_TILE_REQUEST },
            host: {},
        });
        const { reply, transfer } = await replyPromise;
        expect(reply.ok).toBe(true);
        const data = reply.data as { pixels: Uint8Array };
        expect(data.pixels).toEqual(SAMPLE_RGBA_BYTES);
        expect(transfer).toEqual([data.pixels.buffer]);

        // Large tile request (>64 KiB hiddenAnnotationIds) spills to private JSON carrier and cleans up.
        const largeTileRequest: TPdfPageTileRequest = {
            ...SAMPLE_TILE_REQUEST,
            hiddenAnnotationIds: Array.from({ length: 1_500 }, (_, index) => `annotation-hidden-${String(index).padStart(48, '0')}`),
        };
        const { lane } = createRealWorkerRoundtripLane();
        setDesktopWasmOpenLaneForTests(lane.openLane);
        const spilled = await runDesktopPageOpsWasm(WORKER_PAGE_OPS_WASM_PATH, {
            kind: 'decodePageImage',
            inputPath,
            request: largeTileRequest,
        });
        expect(spilled.pixels).toEqual(SAMPLE_RGBA_BYTES);
        expect(lane.messages[0]!.requestJsonPath).toEqual(expect.any(String));
        expect(lane.messages[0]!.request).toBeUndefined();
        expect(readdirSync(tempDir)).toEqual(['sample.pdf']);
    });

    it('sizes JobBroker resident memory by tile pixel budget and rejects unsupported or tampered tile receipts', async () => {
        const small = resolvePageOpsWasmResources({ kind: 'decodePageImage', inputPath, request: SAMPLE_TILE_REQUEST });
        expect(small).toEqual(PAGE_OPS_WASM_RESOURCES);

        const maxTileReq: TPdfPageTileRequest = {
            ...SAMPLE_TILE_REQUEST,
            width: 4096,
            height: 4096,
        };
        const maxRes = resolvePageOpsWasmResources({ kind: 'decodePageImage', inputPath, request: maxTileReq });
        expect(maxRes.estimatedResidentBytes).toBe(64 * 1024 * 1024 + PDF_PAGE_IMAGE_MAX_PIXELS * 8);

        // Tile requests must reject {pixels: null} (unsupported).
        const lane = createFakeWorkerLane((message, emit) => {
            emit({
                id: message.id,
                kind: 'decodePageImage',
                ok: true,
                data: { pixels: null },
            });
        });
        setDesktopWasmOpenLaneForTests(lane.openLane);
        await expect(
            runDesktopPageOpsWasm(WORKER_PAGE_OPS_WASM_PATH, {
                kind: 'decodePageImage',
                inputPath,
                request: SAMPLE_TILE_REQUEST,
            }),
        ).rejects.toMatchObject({ code: 'native-failure' });
        expect(readdirSync(tempDir)).toEqual(['sample.pdf']);
    });

    it('cleans up private scratch on tile renderer error, tile integrity failure, worker exit, and cancelGroup abort', async () => {
        // 1. Tile renderer error cleans up scratch before rejecting.
        mocks.workerRunFileRequest = () => encodeViewerSliceReply(SAMPLE_SLICE_BYTES);
        mocks.renderPdfPageTile.mockImplementationOnce(() => {
            throw new PdfPageOpsNativeError('native-failure', 'Tile render failed');
        });
        const { lane: errorLane } = createRealWorkerRoundtripLane();
        setDesktopWasmOpenLaneForTests(errorLane.openLane);
        await expect(
            runDesktopPageOpsWasm(WORKER_PAGE_OPS_WASM_PATH, {
                kind: 'decodePageImage',
                inputPath,
                request: SAMPLE_TILE_REQUEST,
            }),
        ).rejects.toMatchObject({ code: 'native-failure' });
        expect(readdirSync(tempDir)).toEqual(['sample.pdf']);
        await shutdownPdfPageOpsWorkers();

        // 2. Integrity failure in loadPdfTileWasmModule propagates cleanly without leaving scratch.
        mocks.loadVerifiedWasmModule.mockRejectedValueOnce(new WasmIntegrityError('pdf-tile', 'SHA-256 mismatch'));
        await expect(loadPdfTileWasmModule({ pageOpsWasmPath: WORKER_PAGE_OPS_WASM_PATH })).rejects.toBeInstanceOf(WasmIntegrityError);

        // 3. In-flight cancelGroup abort terminates worker cleanly with no disk scratch.
        const posted = Promise.withResolvers<void>();
        const cancelLane = createFakeWorkerLane((message) => {
            expect(message.host.pageImageOutputPath).toBeUndefined();
            posted.resolve();
        });
        setDesktopWasmOpenLaneForTests(cancelLane.openLane);
        const scope = openCommandCancellationScope({ prefix: 'page-tile-test' });
        try {
            const pending = runDesktopPageOpsWasm(
                WORKER_PAGE_OPS_WASM_PATH,
                { kind: 'decodePageImage', inputPath, request: SAMPLE_TILE_REQUEST },
                { cancelGroup: scope.name },
            );
            await posted.promise;
            scope.cancel();
            await expect(pending).rejects.toThrow(/canceled|aborted/iu);
            expect(cancelLane.terminateCount()).toBe(1);
            expect(readdirSync(tempDir)).toEqual(['sample.pdf']);
        } finally {
            scope.close();
        }
    });
});
