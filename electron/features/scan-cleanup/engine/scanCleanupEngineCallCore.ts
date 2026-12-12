import { closeSync, fstatSync, lstatSync, mkdirSync, openSync, readSync, realpathSync, statSync, unlinkSync, writeSync } from 'node:fs';
import { basename, dirname, join, resolve } from 'node:path';
import type { MessagePort } from 'node:worker_threads';
import type { INativeWasmStandardExports } from '@contracts/admitNativeWasmTool';
import { NATIVE_ERROR_CODES, type TNativeErrorCode } from '@contracts/nativeErrors';
import { isErrnoException, isRecord } from '@contracts/runtimeGuards';
import {
    decodeScanCleanupWasmSubPageStage,
    SCAN_CLEANUP_WASM_PLANE_ENCODINGS,
    SCAN_CLEANUP_WASM_PLANE_KINDS,
    SCAN_CLEANUP_WASM_PLANE_ROLES,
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
    SCAN_CLEANUP_WASM_PLANE_HEADER_BYTES,
    SCAN_CLEANUP_WASM_REQUEST_HEADER_BYTES,
    SCAN_CLEANUP_WASM_REQUEST_MAGIC,
    SCAN_CLEANUP_WASM_REQUEST_VERSION,
    SCAN_CLEANUP_WASM_RESULT_HEADER_BYTES,
} from '@contracts/scan-cleanup/browserScanCleanupWasm.generated';
import {
    createScanCleanupEnginePartialPath,
    SCAN_CLEANUP_ENGINE_ATTACHMENT_ROLE_CODES,
    SCAN_CLEANUP_ENGINE_IPC_INLINE_JSON_MAX_CHARS,
    SCAN_CLEANUP_ENGINE_MAX_REPORT_BYTES,
    SCAN_CLEANUP_ENGINE_OPERATION_CODES,
    SCAN_CLEANUP_ENGINE_PLANES_MODE_CODES,
    ScanCleanupEngineError,
    type IScanCleanupEngineOutputDestination,
    type IScanCleanupEngineOutputResult,
    type IScanCleanupEngineRequest,
    type IScanCleanupEngineResult,
    type IScanCleanupEngineSpilledReportPayload,
    type IScanCleanupEngineWireResult,
    type IScanCleanupEngineWorkerCallMessage,
    type IScanCleanupEngineWrittenPlane,
    type TScanCleanupEngineWorkerReply,
} from '@electron/features/scan-cleanup/engine/scanCleanupEngineProtocol';

/**
 * One call core for both Scan Cleanup engine hosts: the scalar worker (`single`) and the
 * threaded controller (`threads`, SharedArrayBuffer memory). It frames the request into
 * linear memory, runs the engine, parses the result frame in place, and stages planes to
 * private O_EXCL partial files. The main thread commits partials only after exit proof.
 */

const U32_MAX = 0xffff_ffff;
// Threaded engines return this status when a Rayon thread trapped (native/scan-cleanup/src/wasm.rs).
const ENGINE_FAULT_CODE = -2;
const WRITE_CHUNK_BYTES = 4 * 1024 * 1024;
const MAGIC_BYTES = new TextEncoder().encode(SCAN_CLEANUP_WASM_REQUEST_MAGIC);
const UTF8_DECODER = new TextDecoder('utf-8', { fatal: true });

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

function isCallMessage(value: unknown): value is IScanCleanupEngineWorkerCallMessage {
    return (
        isRecord(value) &&
        value.type === 'call' &&
        typeof value.callId === 'number' &&
        Number.isSafeInteger(value.callId) &&
        isRecord(value.request) &&
        typeof value.request.operation === 'string' &&
        typeof value.request.requestJson === 'string' &&
        (value.requestJsonPath === undefined || (typeof value.requestJsonPath === 'string' && value.requestJsonPath.length > 0)) &&
        (value.reportStagePath === undefined || (typeof value.reportStagePath === 'string' && value.reportStagePath.length > 0))
    );
}

function readSpilledRequestJsonBytes(requestJsonPath: string): Buffer {
    const fd = openSync(requestJsonPath, 'r');
    try {
        const st = fstatSync(fd, { bigint: true });
        if (!st.isFile()) {
            throw new ScanCleanupEngineError(
                'ENGINE_INVALID_REQUEST',
                `Scan-cleanup request JSON file is not a regular file: ${requestJsonPath}`,
            );
        }
        const sizeNum = Number(st.size);
        if (!Number.isSafeInteger(sizeNum) || sizeNum < 0 || sizeNum > SCAN_CLEANUP_WASM_MAX_REQUEST_JSON_BYTES) {
            throw new ScanCleanupEngineError('ENGINE_INVALID_REQUEST', 'Scan-cleanup request JSON exceeds admission ceiling');
        }
        const bytes = Buffer.allocUnsafe(sizeNum);
        let readPos = 0;
        while (readPos < sizeNum) {
            const bytesRead = readSync(fd, bytes, readPos, sizeNum - readPos, readPos);
            if (bytesRead <= 0) {
                throw new ScanCleanupEngineError('ENGINE_FAILED', `Short read while reading request JSON: ${requestJsonPath}`);
            }
            readPos += bytesRead;
        }
        return bytes;
    } finally {
        closeSync(fd);
    }
}

function shouldSpillReportJson(pageMetadataJson: string, detailsJson: string, outputs: readonly IScanCleanupEngineOutputResult[]): boolean {
    if (
        pageMetadataJson.length > SCAN_CLEANUP_ENGINE_IPC_INLINE_JSON_MAX_CHARS ||
        detailsJson.length > SCAN_CLEANUP_ENGINE_IPC_INLINE_JSON_MAX_CHARS
    ) {
        return true;
    }
    return outputs.some((output) => output.metadataJson.length > SCAN_CLEANUP_ENGINE_IPC_INLINE_JSON_MAX_CHARS);
}

function writeSpilledReportFile(
    reportStagePath: string,
    payload: IScanCleanupEngineSpilledReportPayload,
    inputRecords: readonly IInputFileRecord[],
): number {
    assertOutputPathDoesNotAliasInputs(reportStagePath, inputRecords);
    const reportBytes = Buffer.from(JSON.stringify(payload), 'utf8');
    if (reportBytes.byteLength > SCAN_CLEANUP_ENGINE_MAX_REPORT_BYTES) {
        throw new ScanCleanupEngineError('ENGINE_INVALID_RESULT', 'Scan-cleanup engine report exceeds maximum allowed size');
    }
    const spillDir = dirname(reportStagePath);
    try {
        mkdirSync(spillDir, { mode: 0o700 });
    } catch (error) {
        const code = isErrnoException(error) ? error.code : undefined;
        if (code === 'ENOENT') {
            mkdirSync(dirname(spillDir), { recursive: true, mode: 0o700 });
            try {
                mkdirSync(spillDir, { mode: 0o700 });
            } catch (nestedError) {
                if (!isErrnoException(nestedError) || nestedError.code !== 'EEXIST') {
                    throw nestedError;
                }
            }
        } else if (code !== 'EEXIST') {
            throw error;
        }
    }
    const spillDirStat = lstatSync(spillDir);
    if (
        spillDirStat.isSymbolicLink() ||
        !spillDirStat.isDirectory() ||
        (typeof process.getuid === 'function' && spillDirStat.uid !== process.getuid())
    ) {
        throw new ScanCleanupEngineError('ENGINE_FAILED', `Scan-cleanup IPC spill directory is invalid: ${spillDir}`);
    }
    const fd = openSync(reportStagePath, 'wx', 0o600);
    try {
        return writeAllSync(fd, reportBytes);
    } catch (error) {
        try {
            unlinkSync(reportStagePath);
        } catch {
            // Best-effort cleanup of failed report spill.
        }
        throw error;
    } finally {
        closeSync(fd);
    }
}

function getErrorMessage(error: unknown): string {
    return error instanceof Error ? error.message : String(error);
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

function decodeUtf8(bytes: Uint8Array): string {
    // TextDecoder rejects SharedArrayBuffer-backed views on some runtimes; copy shared slices.
    return UTF8_DECODER.decode(bytes.buffer instanceof SharedArrayBuffer ? bytes.slice() : bytes);
}

function parseErrorEnvelope(bytes: Uint8Array, engineLabel: string): { message: string; nativeErrorCode?: TNativeErrorCode } {
    const raw = decodeUtf8(bytes);
    try {
        const parsed: unknown = JSON.parse(raw);
        if (isRecord(parsed) && typeof parsed.message === 'string' && parsed.message.length > 0) {
            const code =
                typeof parsed.code === 'string' && (NATIVE_ERROR_CODES as readonly string[]).includes(parsed.code)
                    ? (parsed.code as TNativeErrorCode)
                    : undefined;
            return code === undefined ? { message: parsed.message } : { message: parsed.message, nativeErrorCode: code };
        }
    } catch {
        // Fall back to raw error text below.
    }
    return { message: raw.trim() || `${engineLabel} returned an error` };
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
    const readText = (length: number): string => decodeUtf8(takeSubarray(length));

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
            const role = SCAN_CLEANUP_WASM_PLANE_ROLES.get(readU32());
            const kind = SCAN_CLEANUP_WASM_PLANE_KINDS.get(readU32());
            const encoding = SCAN_CLEANUP_WASM_PLANE_ENCODINGS.get(readU32());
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

function tryLstatSyncIdentity(filePath: string): { id: IFileIdentity; isSymlink: boolean } | null {
    try {
        const st = lstatSync(filePath, { bigint: true });
        return {
            id: { dev: st.dev, ino: st.ino },
            isSymlink: st.isSymbolicLink(),
        };
    } catch {
        return null;
    }
}

function tryStatSyncIdentity(filePath: string): IFileIdentity | null {
    try {
        const st = statSync(filePath, { bigint: true });
        return { dev: st.dev, ino: st.ino };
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
                // Validate output and partial paths against every input attachment before staging.
                assertOutputPathDoesNotAliasInputs(destination.path, inputRecords);
                assertOutputPathDoesNotAliasInputs(partialPath, inputRecords);

                let bytesWritten = 0;
                // Stage ONLY to the private O_EXCL partial file; the main thread commits partial -> final
                // after exit-proof / recycling verification and abort checks so pre-existing destinations
                // are never overwritten or deleted on abort.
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
                // Best-effort partial cleanup inside the engine host.
            }
        }
        throw error;
    }
}

export interface IScanCleanupEngineCallRuntime {
    variant: IScanCleanupEngineResult['variant'];
    exports: INativeWasmStandardExports;
    moduleSha256: string;
    /** Threaded hosts only: reads the shared Rayon fault cell. A set cell forbids further allocator use. */
    isFaulted?: () => boolean;
}

class ThreadedEngineFaultError extends ScanCleanupEngineError {
    public constructor(message: string) {
        super('ENGINE_FAILED', message);
        this.name = 'ThreadedEngineFaultError';
    }
}

function executeCall(
    runtime: IScanCleanupEngineCallRuntime,
    callId: number,
    request: IScanCleanupEngineRequest,
    setActiveCallId: (id: number | null) => void,
    ioPaths?: { requestJsonPath?: string | undefined; reportStagePath?: string | undefined },
): IScanCleanupEngineWireResult {
    const { exports, isFaulted } = runtime;
    const engineLabel = runtime.variant === 'threads' ? 'Scan-cleanup threaded WASM engine' : 'Scan-cleanup WASM engine';
    const totalStart = performance.now();
    if (isFaulted?.()) {
        throw new ThreadedEngineFaultError(`${engineLabel} faulted before request execution`);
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
    const jsonBytes =
        ioPaths?.requestJsonPath !== undefined
            ? readSpilledRequestJsonBytes(ioPaths.requestJsonPath)
            : Buffer.from(request.requestJson, 'utf8');
    if (jsonBytes.byteLength > SCAN_CLEANUP_WASM_MAX_REQUEST_JSON_BYTES) {
        throw new ScanCleanupEngineError('ENGINE_INVALID_REQUEST', 'Scan-cleanup request JSON exceeds admission ceiling');
    }

    const attachments = request.attachments ?? [];
    const openedAttachments: Array<{ roleCode: number; fd: number; size: number; path: string }> = [];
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
                const st = fstatSync(fd, { bigint: true });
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
                    statId: { dev: st.dev, ino: st.ino },
                    lstatId: lstatInfo?.id ?? null,
                });
                openedAttachments.push({ roleCode, fd, size: sizeNum, path: attachment.path });
                totalAttachmentBytes += sizeNum;
            } catch (error) {
                closeSync(fd);
                throw error;
            }
        }

        // Validate every configured output destination against every input attachment before staging or running Wasm.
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

        requestPtr = exports.alloc(frameLen) >>> 0;
        if (requestPtr === 0) {
            throw new ScanCleanupEngineError('ENGINE_MEMORY_BOUND', `${engineLabel} could not allocate request buffer`);
        }
        // Re-derive view immediately after allocation in case linear memory grew.
        const memoryBuffer = exports.memory.buffer;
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
        // Close attachment descriptors before entering Wasm compute.
        for (const attachment of openedAttachments.splice(0)) {
            closeSync(attachment.fd);
        }
        ioReadMs = performance.now() - ioReadStart;

        const wasmStart = performance.now();
        setActiveCallId(callId);
        let rc: number;
        try {
            rc = exports.run(requestPtr, frameLen);
        } catch (error) {
            engineFaulted = isFaulted !== undefined;
            throw error;
        } finally {
            setActiveCallId(null);
        }
        wasmRunMs = performance.now() - wasmStart;

        if (isFaulted && (rc === ENGINE_FAULT_CODE || isFaulted())) {
            engineFaulted = true;
            throw new ThreadedEngineFaultError(`${engineLabel} faulted while executing request`);
        }

        // Capture high-water linear memory size immediately after the call, before any disposal.
        const linearMemoryBytes = exports.memory.buffer.byteLength;

        if (rc !== 0) {
            const errBuffer = exports.memory.buffer;
            const errPtr = exports.errorPtr() >>> 0;
            const errLen = exports.errorLen() >>> 0;
            if (errPtr + errLen > errBuffer.byteLength) {
                throw new ScanCleanupEngineError('ENGINE_FAILED', `${engineLabel} failed with status ${rc}`);
            }
            const envelope = parseErrorEnvelope(new Uint8Array(errBuffer, errPtr, errLen), engineLabel);
            throw new ScanCleanupEngineError('ENGINE_FAILED', envelope.message, {
                ...(envelope.nativeErrorCode === undefined ? {} : { nativeErrorCode: envelope.nativeErrorCode }),
            });
        }

        const ioWriteStart = performance.now();
        const outBuffer = exports.memory.buffer;
        const outPtr = exports.outputPtr() >>> 0;
        const outLen = exports.outputLen() >>> 0;
        if (
            outLen < SCAN_CLEANUP_WASM_RESULT_HEADER_BYTES ||
            outLen > SCAN_CLEANUP_WASM_MAX_OUTPUT_BYTES ||
            outPtr + outLen > outBuffer.byteLength
        ) {
            throw new ScanCleanupEngineError('ENGINE_INVALID_RESULT', 'Scan-cleanup WASM output buffer is out of bounds');
        }
        const parsed = parseResultFrameInPlace(new Uint8Array(outBuffer, outPtr, outLen));
        const writtenOutputs = writePlanesToDestinations(callId, parsed.outputs, destinationMap, inputRecords);
        let pageMetadataJson = parsed.pageMetadataJson;
        let detailsJson = parsed.detailsJson;
        let outputsForWire = writtenOutputs;
        let reportFile: IScanCleanupEngineWireResult['reportFile'];
        if (ioPaths?.reportStagePath !== undefined && shouldSpillReportJson(pageMetadataJson, detailsJson, writtenOutputs)) {
            try {
                const bytesWritten = writeSpilledReportFile(
                    ioPaths.reportStagePath,
                    {
                        pageMetadataJson,
                        detailsJson,
                        outputMetadataJsons: writtenOutputs.map((output) => output.metadataJson),
                    },
                    inputRecords,
                );
                pageMetadataJson = '';
                detailsJson = '';
                outputsForWire = writtenOutputs.map((output) => ({ ...output, metadataJson: '' }));
                reportFile = { path: ioPaths.reportStagePath, bytesWritten };
            } catch (error) {
                for (const output of writtenOutputs) {
                    for (const plane of output.planes) {
                        try {
                            unlinkSync(createScanCleanupEnginePartialPath(plane.path, callId));
                        } catch {
                            // Best-effort cleanup of staged partials when report spill fails.
                        }
                    }
                }
                throw error;
            }
        }
        ioWriteMs = performance.now() - ioWriteStart;

        return {
            variant: runtime.variant,
            moduleSha256: runtime.moduleSha256,
            pageMetadataJson,
            detailsJson,
            outputs: outputsForWire,
            ...(reportFile !== undefined ? { reportFile } : {}),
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
        if (requestPtr !== 0 && !engineFaulted && !isFaulted?.()) {
            try {
                exports.free(requestPtr, frameLen);
            } catch {
                // Ignore free errors if the Wasm instance trapped.
            }
        }
    }
}

export interface IScanCleanupEngineCallServer {
    /** `evb_progress` import: forwards sub-page progress for the call currently inside `run`. */
    reportProgress: (stageCode: number, completed: number, total: number) => void;
    /** Starts serving queued and future `call` messages with an admitted engine. */
    attach: (runtime: IScanCleanupEngineCallRuntime) => void;
    reportStartupFailure: (error: unknown) => void;
}

/** Owns the worker port protocol shared by the scalar worker and the threaded controller. */
export function createScanCleanupEngineCallServer(port: MessagePort): IScanCleanupEngineCallServer {
    let runtime: IScanCleanupEngineCallRuntime | null = null;
    let activeCallId: number | null = null;

    port.on('message', (message: unknown) => {
        if (!runtime || !isCallMessage(message)) {
            return;
        }
        try {
            const result = executeCall(
                runtime,
                message.callId,
                message.request,
                (id) => {
                    activeCallId = id;
                },
                {
                    requestJsonPath: message.requestJsonPath,
                    reportStagePath: message.reportStagePath,
                },
            );
            port.postMessage({
                type: 'call-result',
                callId: message.callId,
                ok: true,
                result,
            } satisfies TScanCleanupEngineWorkerReply);
        } catch (error) {
            const engineError = error instanceof ScanCleanupEngineError ? error : null;
            const faulted = error instanceof ThreadedEngineFaultError || runtime.isFaulted?.() === true;
            port.postMessage({
                type: 'call-result',
                callId: message.callId,
                ok: false,
                code: engineError?.code ?? 'ENGINE_FAILED',
                error: getErrorMessage(error),
                ...(engineError?.nativeErrorCode === undefined ? {} : { nativeErrorCode: engineError.nativeErrorCode }),
                ...(faulted ? { faulted: true } : {}),
            } satisfies TScanCleanupEngineWorkerReply);
        }
    });

    return {
        reportProgress: (stageCode, completed, total) => {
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
            } satisfies TScanCleanupEngineWorkerReply);
        },
        attach: (nextRuntime) => {
            runtime = nextRuntime;
        },
        reportStartupFailure: (error) => {
            port.postMessage({
                type: 'result',
                ok: false,
                error: getErrorMessage(error),
            } satisfies TScanCleanupEngineWorkerReply);
        },
    };
}
