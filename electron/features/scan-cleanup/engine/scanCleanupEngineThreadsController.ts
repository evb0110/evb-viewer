import {createHash} from 'node:crypto';
import {closeSync, fstatSync, lstatSync, openSync, readFileSync, readSync, realpathSync, statSync, unlinkSync, writeSync} from 'node:fs';
import {basename, dirname, join, resolve} from 'node:path';
import {parentPort, workerData} from 'worker_threads';
import {NATIVE_ERROR_CODES, type TNativeErrorCode} from '@contracts/nativeErrors';
import {
    createNativeWasmLineWriter,
    createNativeWasmThreadImports,
    createNativeWasmThreadMemory,
    NATIVE_WASM_THREADS_INITIAL_MEMORY_PAGES,
    NATIVE_WASM_THREADS_MAXIMUM_MEMORY_PAGES,
} from '@contracts/nativeWasmThreadHost';
import {isRecord} from '@contracts/runtimeGuards';
import {
    decodeScanCleanupWasmSubPageStage,
    type TScanCleanupWasmPlaneEncoding,
    type TScanCleanupWasmPlaneKind,
    type TScanCleanupWasmPlaneRole,
} from '@contracts/scan-cleanup/browserScanCleanupWasm';
import {
    SCAN_CLEANUP_WASM_ATTACHMENT_HEADER_BYTES,
    SCAN_CLEANUP_WASM_MAX_OUTPUT_BYTES,
    SCAN_CLEANUP_WASM_MAX_REQUEST_BYTES,
    SCAN_CLEANUP_WASM_MAX_REQUEST_JSON_BYTES,
    SCAN_CLEANUP_WASM_OUTPUT_HEADER_BYTES,
    SCAN_CLEANUP_WASM_PLANE_ENCODING_PBM,
    SCAN_CLEANUP_WASM_PLANE_ENCODING_PGM,
    SCAN_CLEANUP_WASM_PLANE_ENCODING_PNG,
    SCAN_CLEANUP_WASM_PLANE_ENCODING_PPM,
    SCAN_CLEANUP_WASM_PLANE_ENCODING_RAW,
    SCAN_CLEANUP_WASM_PLANE_HEADER_BYTES,
    SCAN_CLEANUP_WASM_PLANE_KIND_BILEVEL1,
    SCAN_CLEANUP_WASM_PLANE_KIND_GRAY8,
    SCAN_CLEANUP_WASM_PLANE_KIND_RGB8,
    SCAN_CLEANUP_WASM_PLANE_ROLE_BACKGROUND,
    SCAN_CLEANUP_WASM_PLANE_ROLE_BILEVEL,
    SCAN_CLEANUP_WASM_PLANE_ROLE_COMPOSITE,
    SCAN_CLEANUP_WASM_PLANE_ROLE_FOREGROUND_ALPHA,
    SCAN_CLEANUP_WASM_PLANE_ROLE_FOREGROUND_MASK,
    SCAN_CLEANUP_WASM_PLANE_ROLE_PICTURE_MASK,
    SCAN_CLEANUP_WASM_PLANE_ROLE_TONE_PRESERVATION_ALPHA,
    SCAN_CLEANUP_WASM_REQUEST_HEADER_BYTES,
    SCAN_CLEANUP_WASM_REQUEST_MAGIC,
    SCAN_CLEANUP_WASM_REQUEST_VERSION,
    SCAN_CLEANUP_WASM_RESULT_HEADER_BYTES,
} from '@contracts/scan-cleanup/browserScanCleanupWasm.generated';
import {SCAN_CLEANUP_ENGINE_MAX_THREADS} from '@electron/features/scan-cleanup/engine/scanCleanupEngineBudget';
import {
    createScanCleanupEnginePartialPath,
    SCAN_CLEANUP_ENGINE_ATTACHMENT_ROLE_CODES,
    SCAN_CLEANUP_ENGINE_OPERATION_CODES,
    SCAN_CLEANUP_ENGINE_PLANES_MODE_CODES,
    ScanCleanupEngineError,
    type IScanCleanupEngineOutputDestination,
    type IScanCleanupEngineOutputResult,
    type IScanCleanupEngineRequest,
    type IScanCleanupEngineResult,
    type IScanCleanupEngineThreadsControllerWorkerData,
    type IScanCleanupEngineThreadSpawnDescriptor,
    type IScanCleanupEngineWorkerCallMessage,
    type IScanCleanupEngineWrittenPlane,
    type TScanCleanupEngineThreadsControllerReply,
} from '@electron/features/scan-cleanup/engine/scanCleanupEngineProtocol';

const U32_MAX = 0xffff_ffff;
const WRITE_CHUNK_BYTES = 4 * 1024 * 1024;
const ENGINE_FAULT_CODE = -2;
const MAGIC_BYTES = new TextEncoder().encode(SCAN_CLEANUP_WASM_REQUEST_MAGIC);
const UTF8_DECODER = new TextDecoder('utf-8', {fatal: true});

const PLANE_ROLES = new Map<number, TScanCleanupWasmPlaneRole>([
    [SCAN_CLEANUP_WASM_PLANE_ROLE_COMPOSITE, 'composite'],
    [SCAN_CLEANUP_WASM_PLANE_ROLE_BILEVEL, 'bilevel'],
    [SCAN_CLEANUP_WASM_PLANE_ROLE_BACKGROUND, 'background'],
    [SCAN_CLEANUP_WASM_PLANE_ROLE_FOREGROUND_MASK, 'foreground-mask'],
    [SCAN_CLEANUP_WASM_PLANE_ROLE_FOREGROUND_ALPHA, 'foreground-alpha'],
    [SCAN_CLEANUP_WASM_PLANE_ROLE_PICTURE_MASK, 'picture-mask'],
    [SCAN_CLEANUP_WASM_PLANE_ROLE_TONE_PRESERVATION_ALPHA, 'tone-preservation-alpha'],
]);

const PLANE_KINDS = new Map<number, TScanCleanupWasmPlaneKind>([
    [SCAN_CLEANUP_WASM_PLANE_KIND_GRAY8, 'gray8'],
    [SCAN_CLEANUP_WASM_PLANE_KIND_RGB8, 'rgb8'],
    [SCAN_CLEANUP_WASM_PLANE_KIND_BILEVEL1, 'bilevel1'],
]);

const PLANE_ENCODINGS = new Map<number, TScanCleanupWasmPlaneEncoding>([
    [SCAN_CLEANUP_WASM_PLANE_ENCODING_RAW, 'raw'],
    [SCAN_CLEANUP_WASM_PLANE_ENCODING_PNG, 'png'],
    [SCAN_CLEANUP_WASM_PLANE_ENCODING_PBM, 'pbm'],
    [SCAN_CLEANUP_WASM_PLANE_ENCODING_PPM, 'ppm'],
    [SCAN_CLEANUP_WASM_PLANE_ENCODING_PGM, 'pgm'],
]);

interface IScanCleanupThreadedWasmExports {
    _initialize: () => void;
    evb_scan_cleanup_alloc: (len: number) => number;
    evb_scan_cleanup_free: (ptr: number, len: number) => void;
    evb_scan_cleanup_run: (ptr: number, len: number) => number;
    evb_scan_cleanup_output_ptr: () => number;
    evb_scan_cleanup_output_len: () => number;
    evb_scan_cleanup_error_ptr: () => number;
    evb_scan_cleanup_error_len: () => number;
    evb_scan_cleanup_start_threads: (threads: number) => number;
    evb_scan_cleanup_thread_fault_ptr: () => number;
}

interface IParsedPlaneView {
    role: TScanCleanupWasmPlaneRole;
    kind: TScanCleanupWasmPlaneKind;
    encoding: TScanCleanupWasmPlaneEncoding;
    width: number;
    height: number;
    data: Uint8Array;
}

interface IParsedOutputView {
    outputIndex: number;
    metadataJson: string;
    planes: IParsedPlaneView[];
}

interface IFileIdentity {
    dev: bigint;
    ino: bigint;
}

interface IInputFileRecord {
    resolvedPath: string;
    realPath: string | null;
    canonicalParentPath: string | null;
    statId: IFileIdentity;
    lstatId: IFileIdentity | null;
}

function isValidControllerWorkerData(value: unknown): value is IScanCleanupEngineThreadsControllerWorkerData {
    if (
        !isRecord(value) ||
        typeof value.wasmPath !== 'string' ||
        value.wasmPath.length === 0 ||
        typeof value.expectedSha256 !== 'string' ||
        value.expectedSha256.length === 0 ||
        typeof value.threads !== 'number' ||
        !Number.isSafeInteger(value.threads) ||
        value.threads < 1 ||
        value.threads > SCAN_CLEANUP_ENGINE_MAX_THREADS
    ) {
        return false;
    }
    if (value.maximumMemoryPages !== undefined) {
        if (
            typeof value.maximumMemoryPages !== 'number' ||
            !Number.isSafeInteger(value.maximumMemoryPages) ||
            value.maximumMemoryPages < NATIVE_WASM_THREADS_INITIAL_MEMORY_PAGES ||
            value.maximumMemoryPages > NATIVE_WASM_THREADS_MAXIMUM_MEMORY_PAGES
        ) {
            return false;
        }
    }
    return true;
}

function isCallMessage(value: unknown): value is IScanCleanupEngineWorkerCallMessage {
    return (
        isRecord(value) &&
        value.type === 'call' &&
        typeof value.callId === 'number' &&
        Number.isSafeInteger(value.callId) &&
        isRecord(value.request) &&
        typeof value.request.operation === 'string' &&
        typeof value.request.requestJson === 'string'
    );
}

function getErrorMessage(error: unknown): string {
    return error instanceof Error ? error.message : String(error);
}

function isFaultCellSet(memory: WebAssembly.Memory, faultPointer: number): boolean {
    if (faultPointer === 0 || faultPointer + 4 > memory.buffer.byteLength) {
        return false;
    }
    return Atomics.load(new Int32Array(memory.buffer), faultPointer >>> 2) !== 0;
}

function decodeSharedUtf8(bytes: Uint8Array): string {
    // TextDecoder rejects SharedArrayBuffer-backed views on some runtimes; copy small text slices.
    return UTF8_DECODER.decode(bytes.slice());
}

function buildPnmHeader(kind: TScanCleanupWasmPlaneKind, width: number, height: number): Uint8Array {
    const header =
        kind === 'gray8' ? `P5\n${width} ${height}\n255\n` : kind === 'rgb8' ? `P6\n${width} ${height}\n255\n` : `P4\n${width} ${height}\n`;
    return Buffer.from(header, 'ascii');
}

function writeAllSync(fd: number, data: Uint8Array): number {
    let writtenTotal = 0;
    while (writtenTotal < data.byteLength) {
        const chunkLen = Math.min(WRITE_CHUNK_BYTES, data.byteLength - writtenTotal);
        const written = writeSync(fd, data, writtenTotal, chunkLen);
        if (written <= 0) {
            throw new ScanCleanupEngineError('ENGINE_FAILED', 'Short write while writing scan-cleanup plane');
        }
        writtenTotal += written;
    }
    return writtenTotal;
}

function parseErrorEnvelope(bytes: Uint8Array): {message: string; nativeErrorCode?: TNativeErrorCode} {
    const raw = decodeSharedUtf8(bytes);
    try {
        const parsed: unknown = JSON.parse(raw);
        if (isRecord(parsed) && typeof parsed.message === 'string' && parsed.message.length > 0) {
            const code =
                typeof parsed.code === 'string' && (NATIVE_ERROR_CODES as readonly string[]).includes(parsed.code)
                    ? (parsed.code as TNativeErrorCode)
                    : undefined;
            return code === undefined ? {message: parsed.message} : {message: parsed.message, nativeErrorCode: code};
        }
    } catch {
        // Fall back to raw error text below.
    }
    return {message: raw.trim() || 'Scan-cleanup threaded WASM engine returned an error'};
}

function parseResultFrameInPlace(frame: Uint8Array): {
    pageMetadataJson: string;
    detailsJson: string;
    outputs: IParsedOutputView[];
} {
    if (frame.byteLength < SCAN_CLEANUP_WASM_RESULT_HEADER_BYTES) {
        throw new ScanCleanupEngineError('ENGINE_INVALID_RESULT', 'Truncated scan-cleanup WASM result header');
    }
    const view = new DataView(frame.buffer, frame.byteOffset, frame.byteLength);
    let offset = 0;
    const readU32 = (): number => {
        if (offset + 4 > frame.byteLength) {
            throw new ScanCleanupEngineError('ENGINE_INVALID_RESULT', 'Truncated scan-cleanup WASM result field');
        }
        const value = view.getUint32(offset, true);
        offset += 4;
        return value;
    };
    const takeSubarray = (length: number): Uint8Array => {
        if (length < 0 || offset + length > frame.byteLength) {
            throw new ScanCleanupEngineError('ENGINE_INVALID_RESULT', 'Truncated scan-cleanup WASM result payload');
        }
        const slice = frame.subarray(offset, offset + length);
        offset += length;
        return slice;
    };
    const readText = (length: number): string => decodeSharedUtf8(takeSubarray(length));

    const pageLength = readU32();
    const detailsLength = readU32();
    const outputCount = readU32();
    const pageMetadataJson = readText(pageLength);
    const detailsJson = readText(detailsLength);

    if (outputCount > (frame.byteLength - offset) / SCAN_CLEANUP_WASM_OUTPUT_HEADER_BYTES) {
        throw new ScanCleanupEngineError('ENGINE_INVALID_RESULT', 'Scan-cleanup WASM output count exceeds frame bounds');
    }

    const outputs: IParsedOutputView[] = [];
    for (let outputIndex = 0; outputIndex < outputCount; outputIndex += 1) {
        const metadataLength = readU32();
        const planeCount = readU32();
        const metadataJson = readText(metadataLength);
        if (planeCount > (frame.byteLength - offset) / SCAN_CLEANUP_WASM_PLANE_HEADER_BYTES) {
            throw new ScanCleanupEngineError('ENGINE_INVALID_RESULT', 'Scan-cleanup WASM plane count exceeds frame bounds');
        }
        const planes: IParsedPlaneView[] = [];
        for (let planeIndex = 0; planeIndex < planeCount; planeIndex += 1) {
            const role = PLANE_ROLES.get(readU32());
            const kind = PLANE_KINDS.get(readU32());
            const encoding = PLANE_ENCODINGS.get(readU32());
            const width = readU32();
            const height = readU32();
            const dataLength = readU32();
            if (!role || !kind || !encoding || width === 0 || height === 0) {
                throw new ScanCleanupEngineError('ENGINE_INVALID_RESULT', 'Unknown or invalid scan-cleanup WASM output plane');
            }
            const expectedRawLength = kind === 'bilevel1' ? Math.ceil(width / 8) * height : width * height * (kind === 'gray8' ? 1 : 3);
            if (encoding === 'raw' && dataLength !== expectedRawLength) {
                throw new ScanCleanupEngineError('ENGINE_INVALID_RESULT', 'Raw scan-cleanup WASM plane length does not match dimensions');
            }
            planes.push({
                role,
                kind,
                encoding,
                width,
                height,
                data: takeSubarray(dataLength),
            });
        }
        outputs.push({
            outputIndex,
            metadataJson,
            planes,
        });
    }

    if (offset !== frame.byteLength) {
        throw new ScanCleanupEngineError('ENGINE_INVALID_RESULT', 'Scan-cleanup WASM result frame has trailing bytes');
    }
    return {
        pageMetadataJson,
        detailsJson,
        outputs,
    };
}

function validateThreadedWasmExports(exports: WebAssembly.Exports): IScanCleanupThreadedWasmExports {
    const record = exports as Record<string, unknown>;
    const requiredFunctions = [
        '_initialize',
        'evb_scan_cleanup_alloc',
        'evb_scan_cleanup_free',
        'evb_scan_cleanup_run',
        'evb_scan_cleanup_output_ptr',
        'evb_scan_cleanup_output_len',
        'evb_scan_cleanup_error_ptr',
        'evb_scan_cleanup_error_len',
        'evb_scan_cleanup_start_threads',
        'evb_scan_cleanup_thread_fault_ptr',
    ] as const;
    for (const name of requiredFunctions) {
        if (typeof record[name] !== 'function') {
            throw new ScanCleanupEngineError('ENGINE_UNAVAILABLE', `Threaded scan-cleanup WASM module is missing export ${name}`);
        }
    }
    return exports as unknown as IScanCleanupThreadedWasmExports;
}

function indexDestinations(
    destinations: readonly IScanCleanupEngineOutputDestination[] | undefined,
): Map<string, IScanCleanupEngineOutputDestination> {
    const map = new Map<string, IScanCleanupEngineOutputDestination>();
    if (!destinations) {
        return map;
    }
    for (const destination of destinations) {
        const outputIndex = destination.outputIndex ?? 0;
        const key = `${outputIndex}:${destination.role}`;
        if (map.has(key)) {
            throw new ScanCleanupEngineError(
                'ENGINE_INVALID_REQUEST',
                `Duplicate scan-cleanup output destination for output ${outputIndex} role ${destination.role}`,
            );
        }
        map.set(key, destination);
    }
    return map;
}

function sameFileIdentity(left: IFileIdentity | null, right: IFileIdentity | null): boolean {
    if (left === null || right === null) {
        return false;
    }
    if (left.dev === 0n && left.ino === 0n) {
        return false;
    }
    return left.dev === right.dev && left.ino === right.ino;
}

function tryRealpathSync(filePath: string): string | null {
    try {
        return realpathSync(filePath);
    } catch {
        return null;
    }
}

function tryLstatSyncIdentity(filePath: string): {id: IFileIdentity; isSymlink: boolean} | null {
    try {
        const st = lstatSync(filePath, {bigint: true});
        return {
            id: {dev: st.dev, ino: st.ino},
            isSymlink: st.isSymbolicLink(),
        };
    } catch {
        return null;
    }
}

function tryStatSyncIdentity(filePath: string): IFileIdentity | null {
    try {
        const st = statSync(filePath, {bigint: true});
        return {dev: st.dev, ino: st.ino};
    } catch {
        return null;
    }
}

function assertOutputPathDoesNotAliasInputs(candidatePath: string, inputs: readonly IInputFileRecord[]): void {
    if (inputs.length === 0) {
        return;
    }
    const resolvedCandidate = resolve(candidatePath);
    const parentReal = tryRealpathSync(dirname(candidatePath));
    const canonicalParentCandidate = parentReal === null ? null : join(parentReal, basename(candidatePath));
    const candidateLstat = tryLstatSyncIdentity(candidatePath);
    const candidateStat = candidateLstat?.isSymlink ? tryStatSyncIdentity(candidatePath) : (candidateLstat?.id ?? null);
    const candidateReal = candidateLstat !== null ? tryRealpathSync(candidatePath) : null;

    for (const input of inputs) {
        const pathAlias =
            resolvedCandidate === input.resolvedPath ||
            (input.realPath !== null &&
                (resolvedCandidate === input.realPath ||
                    canonicalParentCandidate === input.realPath ||
                    candidateReal === input.realPath)) ||
            (input.canonicalParentPath !== null &&
                (resolvedCandidate === input.canonicalParentPath || canonicalParentCandidate === input.canonicalParentPath));
        const inodeAlias =
            sameFileIdentity(candidateLstat?.id ?? null, input.statId) ||
            sameFileIdentity(candidateLstat?.id ?? null, input.lstatId) ||
            sameFileIdentity(candidateStat, input.statId) ||
            sameFileIdentity(candidateStat, input.lstatId);
        if (pathAlias || inodeAlias) {
            throw new ScanCleanupEngineError(
                'ENGINE_INVALID_REQUEST',
                `Scan-cleanup output destination aliases an input attachment: ${candidatePath}`,
            );
        }
    }
}

function writePlanesToDestinations(
    callId: number,
    parsedOutputs: readonly IParsedOutputView[],
    destinations: ReadonlyMap<string, IScanCleanupEngineOutputDestination>,
    inputRecords: readonly IInputFileRecord[],
): IScanCleanupEngineOutputResult[] {
    const stagedPartials: string[] = [];
    const results: IScanCleanupEngineOutputResult[] = [];

    try {
        for (const output of parsedOutputs) {
            const writtenPlanes: IScanCleanupEngineWrittenPlane[] = [];
            for (const plane of output.planes) {
                const destination = destinations.get(`${output.outputIndex}:${plane.role}`);
                if (!destination) {
                    continue;
                }
                if (destination.encoding === 'pnm') {
                    if (plane.encoding !== 'raw') {
                        throw new ScanCleanupEngineError(
                            'ENGINE_INVALID_RESULT',
                            `Expected raw plane for PNM output (${plane.role}), received ${plane.encoding}`,
                        );
                    }
                } else if (destination.encoding !== plane.encoding) {
                    throw new ScanCleanupEngineError(
                        'ENGINE_INVALID_RESULT',
                        `Expected ${destination.encoding} plane for ${plane.role}, received ${plane.encoding}`,
                    );
                }

                const partialPath = createScanCleanupEnginePartialPath(destination.path, callId);
                assertOutputPathDoesNotAliasInputs(destination.path, inputRecords);
                assertOutputPathDoesNotAliasInputs(partialPath, inputRecords);

                let bytesWritten = 0;
                // Stage ONLY to the private O_EXCL partial file; main commits partial -> dest
                // after all N + 1 exit proofs / recycling verification and abort checks.
                const fd = openSync(partialPath, 'wx', 0o600);
                stagedPartials.push(partialPath);
                try {
                    if (destination.encoding === 'pnm') {
                        bytesWritten += writeAllSync(fd, buildPnmHeader(plane.kind, plane.width, plane.height));
                    }
                    bytesWritten += writeAllSync(fd, plane.data);
                } finally {
                    closeSync(fd);
                }
                writtenPlanes.push({
                    role: plane.role,
                    kind: plane.kind,
                    encoding: destination.encoding,
                    width: plane.width,
                    height: plane.height,
                    path: destination.path,
                    bytesWritten,
                });
            }
            results.push({
                outputIndex: output.outputIndex,
                metadataJson: output.metadataJson,
                planes: writtenPlanes,
            });
        }
        return results;
    } catch (error) {
        for (const partialPath of stagedPartials) {
            try {
                unlinkSync(partialPath);
            } catch {
                // Best-effort partial cleanup inside controller.
            }
        }
        throw error;
    }
}

class ThreadedEngineFaultError extends ScanCleanupEngineError {
    public readonly faulted = true;

    public constructor(message: string) {
        super('ENGINE_FAILED', message);
        this.name = 'ThreadedEngineFaultError';
    }
}

function executeCall(
    exports: IScanCleanupThreadedWasmExports,
    memory: WebAssembly.Memory,
    faultPointer: number,
    moduleSha256: string,
    callId: number,
    request: IScanCleanupEngineRequest,
    setActiveCallId: (id: number | null) => void,
): IScanCleanupEngineResult {
    const totalStart = performance.now();
    if (isFaultCellSet(memory, faultPointer)) {
        throw new ThreadedEngineFaultError('Scan-cleanup threaded WASM engine faulted before request execution');
    }

    const operationCode = SCAN_CLEANUP_ENGINE_OPERATION_CODES[request.operation];
    if (operationCode === undefined) {
        throw new ScanCleanupEngineError('ENGINE_INVALID_REQUEST', `Unsupported scan-cleanup operation: ${String(request.operation)}`);
    }
    const planesMode = request.planesMode ?? 'raw';
    const planesCode = SCAN_CLEANUP_ENGINE_PLANES_MODE_CODES[planesMode];
    if (planesCode === undefined) {
        throw new ScanCleanupEngineError('ENGINE_INVALID_REQUEST', `Unsupported scan-cleanup planes mode: ${String(planesMode)}`);
    }

    const destinationMap = indexDestinations(request.outputs);
    const jsonBytes = Buffer.from(request.requestJson, 'utf8');
    if (jsonBytes.byteLength > SCAN_CLEANUP_WASM_MAX_REQUEST_JSON_BYTES) {
        throw new ScanCleanupEngineError('ENGINE_INVALID_REQUEST', 'Scan-cleanup request JSON exceeds admission ceiling');
    }

    const attachments = request.attachments ?? [];
    const openedAttachments: Array<{roleCode: number; fd: number; size: number; path: string}> = [];
    const inputRecords: IInputFileRecord[] = [];
    let requestPtr = 0;
    let frameLen = 0;
    let ioReadMs = 0;
    let wasmRunMs = 0;
    let ioWriteMs = 0;
    let engineFaulted = false;

    try {
        const ioReadStart = performance.now();
        let totalAttachmentBytes = 0;
        for (const attachment of attachments) {
            const roleCode = SCAN_CLEANUP_ENGINE_ATTACHMENT_ROLE_CODES[attachment.role];
            if (roleCode === undefined) {
                throw new ScanCleanupEngineError('ENGINE_INVALID_REQUEST', `Unsupported attachment role: ${String(attachment.role)}`);
            }
            const fd = openSync(attachment.path, 'r');
            try {
                const st = fstatSync(fd, {bigint: true});
                if (!st.isFile()) {
                    throw new ScanCleanupEngineError('ENGINE_INVALID_REQUEST', `Attachment is not a regular file: ${attachment.path}`);
                }
                const sizeNum = Number(st.size);
                if (!Number.isSafeInteger(sizeNum) || sizeNum < 0 || sizeNum > U32_MAX) {
                    throw new ScanCleanupEngineError('ENGINE_MEMORY_BOUND', `Attachment exceeds 32-bit frame limit: ${attachment.path}`);
                }
                const lstatInfo = tryLstatSyncIdentity(attachment.path);
                const parentReal = tryRealpathSync(dirname(attachment.path));
                inputRecords.push({
                    resolvedPath: resolve(attachment.path),
                    realPath: tryRealpathSync(attachment.path),
                    canonicalParentPath: parentReal === null ? null : join(parentReal, basename(attachment.path)),
                    statId: {dev: st.dev, ino: st.ino},
                    lstatId: lstatInfo?.id ?? null,
                });
                openedAttachments.push({roleCode, fd, size: sizeNum, path: attachment.path});
                totalAttachmentBytes += sizeNum;
            } catch (error) {
                closeSync(fd);
                throw error;
            }
        }

        for (const destination of destinationMap.values()) {
            assertOutputPathDoesNotAliasInputs(destination.path, inputRecords);
            assertOutputPathDoesNotAliasInputs(createScanCleanupEnginePartialPath(destination.path, callId), inputRecords);
        }

        const headerBytes = SCAN_CLEANUP_WASM_REQUEST_HEADER_BYTES + openedAttachments.length * SCAN_CLEANUP_WASM_ATTACHMENT_HEADER_BYTES;
        frameLen = headerBytes + jsonBytes.byteLength + totalAttachmentBytes;
        if (!Number.isSafeInteger(frameLen) || frameLen <= 0 || frameLen > SCAN_CLEANUP_WASM_MAX_REQUEST_BYTES) {
            throw new ScanCleanupEngineError(
                'ENGINE_MEMORY_BOUND',
                `Scan-cleanup request frame (${frameLen} bytes) exceeds maximum Wasm request size`,
            );
        }

        requestPtr = exports.evb_scan_cleanup_alloc(frameLen) >>> 0;
        if (requestPtr === 0) {
            throw new ScanCleanupEngineError('ENGINE_MEMORY_BOUND', 'Scan-cleanup threaded WASM engine could not allocate request buffer');
        }
        const memoryBuffer = memory.buffer;
        if (requestPtr + frameLen > memoryBuffer.byteLength) {
            throw new ScanCleanupEngineError('ENGINE_INVALID_RESULT', 'Scan-cleanup WASM request allocation out of bounds');
        }
        const frameView = new Uint8Array(memoryBuffer, requestPtr, frameLen);
        const frameDataView = new DataView(memoryBuffer, requestPtr, frameLen);

        frameView.set(MAGIC_BYTES, 0);
        let writeOffset = MAGIC_BYTES.length;
        const writeU32 = (value: number) => {
            frameDataView.setUint32(writeOffset, value, true);
            writeOffset += 4;
        };
        writeU32(SCAN_CLEANUP_WASM_REQUEST_VERSION);
        writeU32(operationCode);
        writeU32(planesCode);
        writeU32(jsonBytes.byteLength);
        writeU32(openedAttachments.length);
        for (const attachment of openedAttachments) {
            writeU32(attachment.roleCode);
            writeU32(attachment.size);
        }
        frameView.set(jsonBytes, writeOffset);
        writeOffset += jsonBytes.byteLength;

        for (const attachment of openedAttachments) {
            let readPos = 0;
            while (readPos < attachment.size) {
                const bytesRead = readSync(attachment.fd, frameView, writeOffset + readPos, attachment.size - readPos, readPos);
                if (bytesRead <= 0) {
                    throw new ScanCleanupEngineError('ENGINE_FAILED', `Short read while reading attachment: ${attachment.path}`);
                }
                readPos += bytesRead;
            }
            writeOffset += attachment.size;
        }
        for (const attachment of openedAttachments.splice(0)) {
            closeSync(attachment.fd);
        }
        ioReadMs = performance.now() - ioReadStart;

        const wasmStart = performance.now();
        setActiveCallId(callId);
        let rc: number;
        try {
            rc = exports.evb_scan_cleanup_run(requestPtr, frameLen);
        } catch (error) {
            engineFaulted = true;
            throw error;
        } finally {
            setActiveCallId(null);
        }
        wasmRunMs = performance.now() - wasmStart;

        if (rc === ENGINE_FAULT_CODE || isFaultCellSet(memory, faultPointer)) {
            engineFaulted = true;
            throw new ThreadedEngineFaultError('Scan-cleanup threaded WASM engine faulted while executing request');
        }

        // Capture shared linear memory high-water size immediately after the call, before any disposal.
        const linearMemoryBytes = memory.buffer.byteLength;

        if (rc !== 0) {
            const errBuffer = memory.buffer;
            const errPtr = exports.evb_scan_cleanup_error_ptr() >>> 0;
            const errLen = exports.evb_scan_cleanup_error_len() >>> 0;
            if (errPtr + errLen > errBuffer.byteLength) {
                throw new ScanCleanupEngineError('ENGINE_FAILED', `Scan-cleanup threaded WASM engine failed with status ${rc}`);
            }
            const envelope = parseErrorEnvelope(new Uint8Array(errBuffer, errPtr, errLen));
            throw new ScanCleanupEngineError('ENGINE_FAILED', envelope.message, {
                ...(envelope.nativeErrorCode === undefined ? {} : {nativeErrorCode: envelope.nativeErrorCode}),
            });
        }

        const ioWriteStart = performance.now();
        const outBuffer = memory.buffer;
        const outPtr = exports.evb_scan_cleanup_output_ptr() >>> 0;
        const outLen = exports.evb_scan_cleanup_output_len() >>> 0;
        if (
            outLen < SCAN_CLEANUP_WASM_RESULT_HEADER_BYTES ||
            outLen > SCAN_CLEANUP_WASM_MAX_OUTPUT_BYTES ||
            outPtr + outLen > outBuffer.byteLength
        ) {
            throw new ScanCleanupEngineError('ENGINE_INVALID_RESULT', 'Scan-cleanup WASM output buffer is out of bounds');
        }
        const parsed = parseResultFrameInPlace(new Uint8Array(outBuffer, outPtr, outLen));
        const writtenOutputs = writePlanesToDestinations(callId, parsed.outputs, destinationMap, inputRecords);
        ioWriteMs = performance.now() - ioWriteStart;

        return {
            variant: 'threads',
            moduleSha256,
            pageMetadataJson: parsed.pageMetadataJson,
            detailsJson: parsed.detailsJson,
            outputs: writtenOutputs,
            linearMemoryBytes,
            timings: {
                totalMs: performance.now() - totalStart,
                ioReadMs,
                wasmRunMs,
                ioWriteMs,
            },
        };
    } finally {
        for (const attachment of openedAttachments) {
            try {
                closeSync(attachment.fd);
            } catch {
                // Ignore close errors during cleanup.
            }
        }
        // Per native/scan-cleanup/src/wasm.rs: NEVER call evb_scan_cleanup_free after a thread fault (-2),
        // because a dead thread may still hold the allocator lock.
        if (requestPtr !== 0 && !engineFaulted && !isFaultCellSet(memory, faultPointer)) {
            try {
                exports.evb_scan_cleanup_free(requestPtr, frameLen);
            } catch {
                // Ignore free errors if the Wasm instance trapped.
            }
        }
    }
}

function startControllerWorker(): void {
    const port = parentPort;
    if (!port) {
        return;
    }

    let exports: IScanCleanupThreadedWasmExports | null = null;
    let sharedMemory: WebAssembly.Memory | null = null;
    let faultPointer = 0;
    let compiledSha256 = '';
    let activeCallId: number | null = null;

    port.on('message', (message: unknown) => {
        if (!exports || !sharedMemory || !isCallMessage(message)) {
            return;
        }
        try {
            const result = executeCall(exports, sharedMemory, faultPointer, compiledSha256, message.callId, message.request, (id) => {
                activeCallId = id;
            });
            port.postMessage({
                type: 'call-result',
                callId: message.callId,
                ok: true,
                result,
            } satisfies TScanCleanupEngineThreadsControllerReply);
        } catch (error) {
            const engineError = error instanceof ScanCleanupEngineError ? error : null;
            const faulted = error instanceof ThreadedEngineFaultError || isFaultCellSet(sharedMemory, faultPointer);
            port.postMessage({
                type: 'call-result',
                callId: message.callId,
                ok: false,
                code: engineError?.code ?? 'ENGINE_FAILED',
                error: getErrorMessage(error),
                ...(engineError?.nativeErrorCode === undefined ? {} : {nativeErrorCode: engineError.nativeErrorCode}),
                ...(faulted ? {faulted: true} : {}),
            } satisfies TScanCleanupEngineThreadsControllerReply);
        }
    });

    if (!isValidControllerWorkerData(workerData)) {
        port.postMessage({
            type: 'result',
            ok: false,
            error: 'Invalid scan-cleanup threads controller worker payload',
        } satisfies TScanCleanupEngineThreadsControllerReply);
        return;
    }

    try {
        const wasmBytes = readFileSync(workerData.wasmPath);
        compiledSha256 = createHash('sha256').update(wasmBytes).digest('hex');
        if (compiledSha256 !== workerData.expectedSha256) {
            // Report the exact compiled digest so main detects the mismatch as `ENGINE_UNAVAILABLE`.
            port.postMessage({
                type: 'ready',
                moduleSha256: compiledSha256,
                linearMemoryBytes: 0,
            } satisfies TScanCleanupEngineThreadsControllerReply);
            return;
        }

        const compiledModule = new WebAssembly.Module(wasmBytes);
        const memory = createNativeWasmThreadMemory(workerData.maximumMemoryPages);
        const pendingSpawns: IScanCleanupEngineThreadSpawnDescriptor[] = [];
        const writeOutput = createNativeWasmLineWriter((line) => {
            process.stderr.write(`scan-cleanup-controller: ${line}\n`);
        });

        const instance = new WebAssembly.Instance(
            compiledModule,
            createNativeWasmThreadImports({
                memory,
                writeOutput,
                spawnThread: (startArg: number) => {
                    if (pendingSpawns.length >= workerData.threads) {
                        return -1;
                    }
                    const threadId = pendingSpawns.length + 1;
                    pendingSpawns.push({threadId, startArg});
                    return threadId;
                },
                onProgress: (stageCode: number, completed: number, total: number) => {
                    if (activeCallId === null) {
                        return;
                    }
                    const stage = decodeScanCleanupWasmSubPageStage(stageCode >>> 0);
                    if (stage === null) {
                        return;
                    }
                    port.postMessage({
                        type: 'progress',
                        callId: activeCallId,
                        stage,
                        completed: completed >>> 0,
                        total: total >>> 0,
                    } satisfies TScanCleanupEngineThreadsControllerReply);
                },
            }),
        );

        const validatedExports = validateThreadedWasmExports(instance.exports);
        validatedExports._initialize();
        const resolvedFaultPointer = validatedExports.evb_scan_cleanup_thread_fault_ptr() >>> 0;
        const startedCount = validatedExports.evb_scan_cleanup_start_threads(workerData.threads);
        if (startedCount !== workerData.threads || pendingSpawns.length !== workerData.threads) {
            throw new ScanCleanupEngineError(
                'ENGINE_UNAVAILABLE',
                `Threaded scan-cleanup WASM started ${startedCount} of ${workerData.threads} Rayon threads`,
            );
        }

        exports = validatedExports;
        sharedMemory = memory;
        faultPointer = resolvedFaultPointer;

        port.postMessage({
            type: 'spawn-threads',
            moduleSha256: compiledSha256,
            module: compiledModule,
            memory,
            faultPointer: resolvedFaultPointer,
            spawns: pendingSpawns,
            linearMemoryBytes: memory.buffer.byteLength,
        } satisfies TScanCleanupEngineThreadsControllerReply);
    } catch (error) {
        port.postMessage({
            type: 'result',
            ok: false,
            error: getErrorMessage(error),
        } satisfies TScanCleanupEngineThreadsControllerReply);
    }
}

startControllerWorker();
