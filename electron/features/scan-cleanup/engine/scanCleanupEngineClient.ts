import {existsSync} from 'node:fs';
import {lstat, open, realpath, rename, rm, stat, type FileHandle} from 'node:fs/promises';
import {basename, dirname, join, resolve} from 'node:path';
import {fileURLToPath} from 'node:url';
import {Worker} from 'node:worker_threads';
import {reportNativeWasmThreadFault} from '@contracts/nativeWasmThreadHost';
import {WORKER_BUNDLES_BY_ID, type TWorkerBundleId} from '@electron-worker-bundles/electronWorkerBundles.js';
import {runWithAdmittedExecutionTimeout} from '@electron/native-tools/pdfImageCombineBudget';
import {
    getActiveJobBrokerLease,
    type IJobBrokerLease,
    type IJobBrokerRunContext,
    type TTerminationProofSink,
} from '@electron/resources/jobBroker';
import {abortErrorFromSignal, raceWithAbortSignal} from '@electron/utils/abort';
import {createLogger} from '@electron/utils/createLogger';
import {getErrorMessage} from '@electron/utils/error';
import {getUnprovenNativeTerminationDetail, markUnprovenNativeTermination} from '@electron/utils/nativeTerminationProof';
import {resolveUnpackedWorkerPath} from '@electron/utils/workerTask';
import {loadVerifiedWasmModule, readWasmFileIdentity, type TDesktopWasmRole} from '@node-runtime/verifiedWasmLoader';
import {
    assertScanCleanupEngineLinearMemoryWithinBound,
    SCAN_CLEANUP_ENGINE_HIGH_WATER_LINEAR_MEMORY_BYTES,
    SCAN_CLEANUP_ENGINE_MAX_THREADS,
} from '@electron/features/scan-cleanup/engine/scanCleanupEngineBudget';
import {
    getScanCleanupEngineIdentity,
    isPackagedElectronRuntime,
    resolveScanCleanupEngineModuleDescriptor,
    resolveScanCleanupEngineThreadsModuleDescriptor,
} from '@electron/features/scan-cleanup/engine/scanCleanupEngineModule';
import {
    createScanCleanupEnginePartialPath,
    ScanCleanupEngineError,
    type IScanCleanupEngineProgress,
    type IScanCleanupEngineRequest,
    type IScanCleanupEngineResult,
    type IScanCleanupEngineThreadsControllerWorkerData,
    type IScanCleanupEngineThreadWorkerData,
    type IScanCleanupEngineWorkerCallMessage,
    type IScanCleanupEngineWorkerData,
    type TScanCleanupEngineAttachmentRole,
    type TScanCleanupEngineThreadsControllerReply,
    type TScanCleanupEngineThreadWorkerReply,
    type TScanCleanupEngineVariant,
    type TScanCleanupEngineWorkerReply,
} from '@electron/features/scan-cleanup/engine/scanCleanupEngineProtocol';

export {getScanCleanupEngineIdentity};

const logger = createLogger('scan-cleanup-engine-client');
const moduleDir = dirname(fileURLToPath(import.meta.url));
const NETPBM_HEADER_MAX_BYTES = 64 * 1024;
const JPEG_HEADER_MAX_SCAN_BYTES = 2 * 1024 * 1024;
const TIFF_MAX_IFD_ENTRIES = 4096;
const LAYERED_FINAL_ROLES = new Set(['background', 'foreground-mask', 'foreground-alpha', 'picture-mask', 'tone-preservation-alpha']);
const NON_RASTER_ATTACHMENT_ROLES = new Set<TScanCleanupEngineAttachmentRole>(['detail-base-metadata']);
const PRIMARY_RASTER_ATTACHMENT_ROLES = new Set<TScanCleanupEngineAttachmentRole>(['input']);

export interface IScanCleanupEngineCallOptions {
    brokerRun: IJobBrokerRunContext;
    cpuTokens: number;
    exclusivePage: boolean;
    signal: AbortSignal;
    timeoutMs?: number;
    onProgress?: (progress: IScanCleanupEngineProgress) => void;
}

/**
 * D04 selection rule: use Rayon Host B (`variant: 'threads'`) with
 * `min(cpuTokens, 4)` threads when and only when `exclusivePage === true`
 * and `cpuTokens >= 2`; otherwise use Host A (`variant: 'single'`).
 */
export function selectScanCleanupEngineVariant(options: {exclusivePage: boolean; cpuTokens: number}): {
    variant: TScanCleanupEngineVariant;
    threads: number;
} {
    const normalizedCpuTokens = Number.isFinite(options.cpuTokens) ? Math.floor(options.cpuTokens) : 1;
    if (options.exclusivePage === true && normalizedCpuTokens >= 2) {
        return {
            variant: 'threads',
            threads: Math.min(normalizedCpuTokens, SCAN_CLEANUP_ENGINE_MAX_THREADS),
        };
    }
    return {
        variant: 'single',
        threads: 1,
    };
}

interface IManagedWorker {
    worker: Worker;
    wasmPath: string;
    moduleSha256: string;
    ending: boolean;
    exited: boolean;
    exitProof: Promise<boolean>;
    resolveExitProof: () => void;
    terminationAttempt: Promise<boolean> | null;
    registeredProofSinks: WeakSet<TTerminationProofSink>;
}

interface IManagedWorkerGroup {
    variant: TScanCleanupEngineVariant;
    threads: number;
    controller: IManagedWorker;
    threadWorkers: IManagedWorker[];
    wasmPath: string;
    wasmFileIdentity: string;
    moduleSha256: string;
    memory: WebAssembly.Memory | null;
    faultPointer: number;
    faultReason: string | null;
    faulted: boolean;
    busy: boolean;
    ending: boolean;
    teardownResult: {terminationAttempt: Promise<boolean>; exitProof: Promise<boolean>} | null;
}

interface IVerifiedScanCleanupModule {
    wasmPath: string;
    fileIdentity: string;
    module: WebAssembly.Module;
    sha256: string;
}

interface ILeaseSlotWaiter {
    requestedCpuTokens: number;
    slotCost: number;
    grant: () => void;
    reject: (error: Error) => void;
    signal: AbortSignal;
    onAbort: () => void;
}

interface ILeaseState {
    groups: Set<IManagedWorkerGroup>;
    retiringGroups: Set<IManagedWorkerGroup>;
    sessionDepth: number;
    activeSlots: number;
    slotWaiters: ILeaseSlotWaiter[];
}

interface IFileIdentity {
    dev: bigint;
    ino: bigint;
}

interface IInputAttachmentIdentity {
    resolvedPath: string;
    realPath: string | null;
    canonicalParentPath: string | null;
    statId: IFileIdentity;
    lstatId: IFileIdentity | null;
}

interface ICallDestinationOwnership {
    destinationPath: string;
    partialPath: string;
    partialPreExisted: boolean;
}

type TWorkerFactory = (workerPath: string, workerData: IScanCleanupEngineWorkerData) => Worker;
type TThreadsControllerWorkerFactory = (workerPath: string, workerData: IScanCleanupEngineThreadsControllerWorkerData) => Worker;
type TThreadWorkerFactory = (workerPath: string, workerData: IScanCleanupEngineThreadWorkerData) => Worker;

export interface IScanCleanupEngineThreadsTestOptions {
    forceThreads?: number;
    maximumMemoryPages?: number;
}

let nextCallId = 1;
// Bumped synchronously at shutdown so a call whose shared module load settles late never spawns a group.
let shutdownGeneration = 0;
let totalWorkersSpawned = 0;
let totalWorkersRecycled = 0;
const allLiveWorkers = new Set<IManagedWorker>();
const leaseStates = new WeakMap<IJobBrokerLease, ILeaseState>();
let workerFactoryOverride: TWorkerFactory | null = null;
let threadsControllerWorkerFactoryOverride: TThreadsControllerWorkerFactory | null = null;
let threadWorkerFactoryOverride: TThreadWorkerFactory | null = null;
let threadsTestOptionsOverride: IScanCleanupEngineThreadsTestOptions | null = null;

function resolveScanCleanupWorkerBundlePath(bundleId: TWorkerBundleId): string | null {
    const fileName = WORKER_BUNDLES_BY_ID[bundleId].fileName;
    const primary = resolveUnpackedWorkerPath(moduleDir, fileName);
    if (existsSync(primary)) {
        return primary;
    }
    if (isPackagedElectronRuntime(moduleDir)) {
        return null;
    }
    const candidates = [join(process.cwd(), 'dist-electron', fileName), join(moduleDir, '..', '..', '..', '..', 'dist-electron', fileName)];
    return candidates.find((candidate) => existsSync(candidate)) ?? null;
}

function isAsciiWhitespace(byte: number): boolean {
    return byte === 0x20 || (byte >= 0x09 && byte <= 0x0d);
}

function parseNetpbmDimensions(header: Buffer, length: number): {width: number; height: number} | null {
    if (length < 4 || header[0] !== 0x50) {
        return null;
    }
    const magic = header[1];
    if (magic !== 0x34 && magic !== 0x35 && magic !== 0x36) {
        return null;
    }
    const afterMagic = header[2];
    if (afterMagic === undefined || (!isAsciiWhitespace(afterMagic) && afterMagic !== 0x23)) {
        return null;
    }

    let offset = 2;
    const readToken = (allowCommentTerminator: boolean): number | null => {
        while (offset < length) {
            const b = header[offset]!;
            if (b === 0x23) {
                offset += 1;
                while (offset < length) {
                    const c = header[offset]!;
                    offset += 1;
                    if (c === 0x0a || c === 0x0d) {
                        break;
                    }
                }
                continue;
            }
            if (isAsciiWhitespace(b)) {
                offset += 1;
                continue;
            }
            break;
        }
        if (offset >= length) {
            return null;
        }
        let value = 0;
        let digits = 0;
        while (offset < length) {
            const b = header[offset]!;
            if (b >= 0x30 && b <= 0x39) {
                if (digits >= 9) {
                    return null;
                }
                value = value * 10 + (b - 0x30);
                digits += 1;
                offset += 1;
                continue;
            }
            if (isAsciiWhitespace(b)) {
                offset += 1;
                return digits > 0 ? value : null;
            }
            if (allowCommentTerminator && b === 0x23) {
                return digits > 0 ? value : null;
            }
            return null;
        }
        return null;
    };

    const width = readToken(true);
    const height = readToken(magic !== 0x34);
    if (width === null || height === null || width <= 0 || height <= 0) {
        return null;
    }
    if (magic !== 0x34) {
        const maxValue = readToken(false);
        if (maxValue === null || maxValue <= 0 || maxValue > 65_535) {
            return null;
        }
    }
    return {width, height};
}

function parsePngDimensions(header: Buffer, length: number): {width: number; height: number} | null {
    if (
        length < 24 ||
        header[0] !== 0x89 ||
        header[1] !== 0x50 ||
        header[2] !== 0x4e ||
        header[3] !== 0x47 ||
        header[4] !== 0x0d ||
        header[5] !== 0x0a ||
        header[6] !== 0x1a ||
        header[7] !== 0x0a ||
        header.readUInt32BE(8) !== 13 ||
        header.toString('ascii', 12, 16) !== 'IHDR'
    ) {
        return null;
    }
    const width = header.readUInt32BE(16);
    const height = header.readUInt32BE(20);
    if (width <= 0 || height <= 0) {
        return null;
    }
    return {width, height};
}

function isJpegSofMarker(marker: number): boolean {
    return (
        (marker >= 0xc0 && marker <= 0xc3) ||
        (marker >= 0xc5 && marker <= 0xc7) ||
        (marker >= 0xc9 && marker <= 0xcb) ||
        (marker >= 0xcd && marker <= 0xcf)
    );
}

async function readExactRange(handle: FileHandle, position: number, length: number): Promise<Buffer | null> {
    if (length <= 0 || position < 0 || !Number.isSafeInteger(position + length)) {
        return null;
    }
    const buffer = Buffer.allocUnsafe(length);
    let totalRead = 0;
    while (totalRead < length) {
        const {bytesRead} = await handle.read(buffer, totalRead, length - totalRead, position + totalRead);
        if (bytesRead <= 0) {
            return null;
        }
        totalRead += bytesRead;
    }
    return buffer;
}

async function parseJpegDimensions(handle: FileHandle, fileSize: number): Promise<{width: number; height: number} | null> {
    const scanLimit = Math.min(fileSize, JPEG_HEADER_MAX_SCAN_BYTES);
    let offset = 2;
    const singleByte = Buffer.allocUnsafe(1);
    const lenBuf = Buffer.allocUnsafe(2);
    const sofBuf = Buffer.allocUnsafe(5);

    while (offset < scanLimit) {
        const {bytesRead: b1} = await handle.read(singleByte, 0, 1, offset);
        if (b1 <= 0) {
            return null;
        }
        offset += 1;
        if (singleByte[0] !== 0xff) {
            return null;
        }
        let marker = 0xff;
        while (marker === 0xff && offset < scanLimit) {
            const {bytesRead: b2} = await handle.read(singleByte, 0, 1, offset);
            if (b2 <= 0) {
                return null;
            }
            offset += 1;
            marker = singleByte[0]!;
        }
        if (marker === 0xff || marker === 0xd9 || marker === 0xda) {
            return null;
        }
        if (marker === 0x00 || marker === 0x01 || (marker >= 0xd0 && marker <= 0xd8)) {
            continue;
        }
        const {bytesRead: lb} = await handle.read(lenBuf, 0, 2, offset);
        if (lb < 2) {
            return null;
        }
        offset += 2;
        const segmentLength = lenBuf.readUInt16BE(0);
        if (segmentLength < 2) {
            return null;
        }
        const payloadLength = segmentLength - 2;
        if (isJpegSofMarker(marker)) {
            if (payloadLength < 5) {
                return null;
            }
            const {bytesRead: sb} = await handle.read(sofBuf, 0, 5, offset);
            if (sb < 5) {
                return null;
            }
            const height = sofBuf.readUInt16BE(1);
            const width = sofBuf.readUInt16BE(3);
            if (width <= 0 || height <= 0) {
                return null;
            }
            return {width, height};
        }
        offset += payloadLength;
    }
    return null;
}

async function parseTiffDimensions(
    handle: FileHandle,
    header: Buffer,
    length: number,
    fileSize: number,
): Promise<{width: number; height: number} | null> {
    if (length < 8) {
        return null;
    }
    const littleEndian = header[0] === 0x49 && header[1] === 0x49;
    const bigEndian = header[0] === 0x4d && header[1] === 0x4d;
    if (!littleEndian && !bigEndian) {
        return null;
    }
    const readU16 = (buf: Buffer, pos: number) => (littleEndian ? buf.readUInt16LE(pos) : buf.readUInt16BE(pos));
    const readU32 = (buf: Buffer, pos: number) => (littleEndian ? buf.readUInt32LE(pos) : buf.readUInt32BE(pos));
    const readU64 = (buf: Buffer, pos: number) => (littleEndian ? buf.readBigUInt64LE(pos) : buf.readBigUInt64BE(pos));

    const version = readU16(header, 2);
    let width = 0;
    let height = 0;

    if (version === 42) {
        const ifdOffset = readU32(header, 4);
        if (ifdOffset < 8 || ifdOffset + 2 > fileSize) {
            return null;
        }
        const countBuf = await readExactRange(handle, ifdOffset, 2);
        if (!countBuf) {
            return null;
        }
        const entryCount = readU16(countBuf, 0);
        if (entryCount === 0 || entryCount > TIFF_MAX_IFD_ENTRIES) {
            return null;
        }
        const entriesBuf = await readExactRange(handle, ifdOffset + 2, entryCount * 12);
        if (!entriesBuf) {
            return null;
        }
        for (let i = 0; i < entryCount; i += 1) {
            const base = i * 12;
            const tag = readU16(entriesBuf, base);
            if (tag !== 256 && tag !== 257) {
                continue;
            }
            const fieldType = readU16(entriesBuf, base + 2);
            const count = readU32(entriesBuf, base + 4);
            if (count !== 1) {
                return null;
            }
            let value = 0;
            if (fieldType === 1) {
                value = entriesBuf[base + 8]!;
            } else if (fieldType === 3) {
                value = readU16(entriesBuf, base + 8);
            } else if (fieldType === 4) {
                value = readU32(entriesBuf, base + 8);
            } else {
                return null;
            }
            if (tag === 256) {
                width = value;
            } else {
                height = value;
            }
            if (width > 0 && height > 0) {
                return {width, height};
            }
        }
        return null;
    }

    if (version === 43 && length >= 16) {
        const offsetSize = readU16(header, 4);
        const reserved = readU16(header, 6);
        if (offsetSize !== 8 || reserved !== 0) {
            return null;
        }
        const ifdOffsetBig = readU64(header, 8);
        if (ifdOffsetBig < 16n || ifdOffsetBig > BigInt(fileSize)) {
            return null;
        }
        const ifdOffset = Number(ifdOffsetBig);
        const countBuf = await readExactRange(handle, ifdOffset, 8);
        if (!countBuf) {
            return null;
        }
        const entryCountBig = readU64(countBuf, 0);
        if (entryCountBig === 0n || entryCountBig > BigInt(TIFF_MAX_IFD_ENTRIES)) {
            return null;
        }
        const entryCount = Number(entryCountBig);
        const entriesBuf = await readExactRange(handle, ifdOffset + 8, entryCount * 20);
        if (!entriesBuf) {
            return null;
        }
        for (let i = 0; i < entryCount; i += 1) {
            const base = i * 20;
            const tag = readU16(entriesBuf, base);
            if (tag !== 256 && tag !== 257) {
                continue;
            }
            const fieldType = readU16(entriesBuf, base + 2);
            const count = readU64(entriesBuf, base + 4);
            if (count !== 1n) {
                return null;
            }
            let value = 0;
            if (fieldType === 1) {
                value = entriesBuf[base + 12]!;
            } else if (fieldType === 3) {
                value = readU16(entriesBuf, base + 12);
            } else if (fieldType === 4) {
                value = readU32(entriesBuf, base + 12);
            } else if (fieldType === 16) {
                const bigVal = readU64(entriesBuf, base + 12);
                if (bigVal > BigInt(Number.MAX_SAFE_INTEGER)) {
                    return null;
                }
                value = Number(bigVal);
            } else {
                return null;
            }
            if (tag === 256) {
                width = value;
            } else {
                height = value;
            }
            if (width > 0 && height > 0) {
                return {width, height};
            }
        }
    }
    return null;
}

function parseJbig2PdfDimensions(buf: Buffer, len: number): {width: number; height: number} | null {
    // Matches `native/jbig2-codec/src/segments.rs::decode`:
    // Segment 0 is Page Information (type 48, page 1, data length 19, 0 referred segments),
    // with 4-byte BE width and height at data offsets 0..8.
    if (len < 19) {
        return null;
    }
    const segNumber = buf.readUInt32BE(0);
    const flags = buf[4]!;
    const segmentType = flags & 0x3f;
    const longPageAssociation = (flags & 0x40) !== 0;
    const referredCount = buf[5]! >> 5;
    if (segNumber !== 0 || segmentType !== 48 || referredCount !== 0) {
        return null;
    }
    let pos = 6;
    if (pos + (longPageAssociation ? 4 : 1) + 4 > len) {
        return null;
    }
    const page = longPageAssociation ? buf.readUInt32BE(pos) : buf[pos]!;
    pos += longPageAssociation ? 4 : 1;
    if (page !== 1) {
        return null;
    }
    const dataLength = buf.readUInt32BE(pos);
    pos += 4;
    if (dataLength !== 19 || pos + 8 > len) {
        return null;
    }
    const width = buf.readUInt32BE(pos);
    const height = buf.readUInt32BE(pos + 4);
    if (width <= 0 || height <= 0) {
        return null;
    }
    return {width, height};
}

async function probeRasterAttachmentPixelCount(path: string, fileSize: number): Promise<number | null> {
    const handle = await open(path, 'r');
    try {
        const probeSize = Math.min(Math.max(fileSize, 64), NETPBM_HEADER_MAX_BYTES);
        const header = Buffer.allocUnsafe(probeSize);
        let bytesRead = 0;
        while (bytesRead < probeSize) {
            const chunk = await handle.read(header, bytesRead, probeSize - bytesRead, bytesRead);
            if (chunk.bytesRead <= 0) {
                break;
            }
            bytesRead += chunk.bytesRead;
        }
        if (bytesRead < 2) {
            return null;
        }

        let dimensions: {width: number; height: number} | null = null;
        if (header[0] === 0x50 && (header[1] === 0x34 || header[1] === 0x35 || header[1] === 0x36)) {
            dimensions = parseNetpbmDimensions(header, bytesRead);
        } else if (header[0] === 0x89 && header[1] === 0x50) {
            dimensions = parsePngDimensions(header, bytesRead);
        } else if (header[0] === 0xff && header[1] === 0xd8) {
            dimensions = await parseJpegDimensions(handle, fileSize);
        } else if ((header[0] === 0x49 && header[1] === 0x49) || (header[0] === 0x4d && header[1] === 0x4d)) {
            dimensions = await parseTiffDimensions(handle, header, bytesRead, fileSize);
        } else {
            dimensions = parseJbig2PdfDimensions(header, bytesRead);
        }

        if (dimensions === null) {
            return null;
        }
        const pixelCount = dimensions.width * dimensions.height;
        if (!Number.isSafeInteger(pixelCount) || pixelCount <= 0) {
            return null;
        }
        return pixelCount;
    } catch {
        return null;
    } finally {
        await handle.close();
    }
}

/**
 * Probes a raster file's pixel count (`width * height`) from its header
 * (Netpbm P4/P5/P6 with `#` comments, PNG IHDR, JPEG SOF, or classic/BigTIFF IFD0)
 * without decoding pixel bodies. Returns `null` if the file cannot be read or
 * its header cannot be established.
 */
export async function probeScanCleanupRasterPixelCount(path: string): Promise<number | null> {
    try {
        const info = await stat(path);
        if (!info.isFile() || !Number.isSafeInteger(info.size) || info.size <= 0) {
            return null;
        }
        return await probeRasterAttachmentPixelCount(path, info.size);
    } catch {
        return null;
    }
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

async function tryRealpath(filePath: string): Promise<string | null> {
    try {
        return await realpath(filePath);
    } catch {
        return null;
    }
}

async function tryLstatIdentity(filePath: string): Promise<{id: IFileIdentity; isSymlink: boolean} | null> {
    try {
        const st = await lstat(filePath, {bigint: true});
        return {
            id: {dev: st.dev, ino: st.ino},
            isSymlink: st.isSymbolicLink(),
        };
    } catch {
        return null;
    }
}

async function validateOutputPathDoesNotAliasInputs(candidatePath: string, inputs: readonly IInputAttachmentIdentity[]): Promise<void> {
    const candidateLstat = await tryLstatIdentity(candidatePath);
    if (candidateLstat?.isSymlink) {
        throw new ScanCleanupEngineError(
            'ENGINE_INVALID_REQUEST',
            `Scan-cleanup output destination cannot be a symbolic link: ${candidatePath}`,
        );
    }
    if (inputs.length === 0) {
        return;
    }
    const resolvedCandidate = resolve(candidatePath);
    const parentReal = await tryRealpath(dirname(candidatePath));
    const canonicalParentCandidate = parentReal === null ? null : join(parentReal, basename(candidatePath));
    const candidateStat = candidateLstat?.id ?? null;
    const candidateReal = candidateLstat !== null ? await tryRealpath(candidatePath) : null;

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

async function admitRequestBeforeDispatch(request: IScanCleanupEngineRequest, callId: number): Promise<IInputAttachmentIdentity[]> {
    const attachments = request.attachments ?? [];
    let attachmentBytes = 0;
    let probedPrimaryRasterPixels = 0;
    let probedAuxiliaryRasterPixels = 0;
    const inputIdentities: IInputAttachmentIdentity[] = [];

    for (const attachment of attachments) {
        const info = await stat(attachment.path, {bigint: true});
        if (!info.isFile()) {
            throw new ScanCleanupEngineError('ENGINE_INVALID_REQUEST', `Scan-cleanup attachment is not a regular file: ${attachment.path}`);
        }
        const sizeNum = Number(info.size);
        if (!Number.isSafeInteger(sizeNum) || sizeNum < 0) {
            throw new ScanCleanupEngineError('ENGINE_MEMORY_BOUND', `Scan-cleanup attachment size exceeds safe bounds: ${attachment.path}`);
        }
        attachmentBytes += sizeNum;
        const lstatResult = await tryLstatIdentity(attachment.path);
        const realPath = await tryRealpath(attachment.path);
        const parentReal = await tryRealpath(dirname(attachment.path));
        inputIdentities.push({
            resolvedPath: resolve(attachment.path),
            realPath,
            canonicalParentPath: parentReal === null ? null : join(parentReal, basename(attachment.path)),
            statId: {dev: info.dev, ino: info.ino},
            lstatId: lstatResult?.id ?? null,
        });

        if (!NON_RASTER_ATTACHMENT_ROLES.has(attachment.role)) {
            const pixels = await probeRasterAttachmentPixelCount(attachment.path, sizeNum);
            if (pixels === null) {
                throw new ScanCleanupEngineError(
                    'ENGINE_MEMORY_BOUND',
                    `INVALID_RASTER_DIMENSIONS: Unable to establish raster dimensions for ${attachment.role} attachment: ${attachment.path}`,
                );
            }
            if (PRIMARY_RASTER_ATTACHMENT_ROLES.has(attachment.role)) {
                probedPrimaryRasterPixels += pixels;
                if (!Number.isSafeInteger(probedPrimaryRasterPixels)) {
                    throw new ScanCleanupEngineError(
                        'ENGINE_MEMORY_BOUND',
                        `Scan-cleanup raster pixel count exceeds safe bounds for ${attachment.role} attachment`,
                    );
                }
            } else {
                probedAuxiliaryRasterPixels += pixels;
                if (!Number.isSafeInteger(probedAuxiliaryRasterPixels)) {
                    throw new ScanCleanupEngineError(
                        'ENGINE_MEMORY_BOUND',
                        `Scan-cleanup auxiliary raster pixel count exceeds safe bounds for ${attachment.role} attachment`,
                    );
                }
            }
        }
    }

    for (const destination of request.outputs ?? []) {
        await validateOutputPathDoesNotAliasInputs(destination.path, inputIdentities);
        await validateOutputPathDoesNotAliasInputs(createScanCleanupEnginePartialPath(destination.path, callId), inputIdentities);
    }

    const hintPixels =
        request.memoryHint?.pixelCount !== undefined && Number.isFinite(request.memoryHint.pixelCount)
            ? Math.max(0, request.memoryHint.pixelCount)
            : 0;
    const pixelCount = Math.max(probedPrimaryRasterPixels, hintPixels);
    const layeredFinalOutput =
        request.memoryHint?.layeredFinalOutput ??
        Boolean(request.outputs?.some((destination) => LAYERED_FINAL_ROLES.has(destination.role)));

    assertScanCleanupEngineLinearMemoryWithinBound({
        pixelCount,
        auxiliaryPixelCount: probedAuxiliaryRasterPixels,
        layeredFinalOutput,
        attachmentBytes,
    });
    return inputIdentities;
}

async function snapshotCallDestinationOwnership(request: IScanCleanupEngineRequest, callId: number): Promise<ICallDestinationOwnership[]> {
    const outputs = request.outputs;
    if (!outputs || outputs.length === 0) {
        return [];
    }
    const entries: ICallDestinationOwnership[] = [];
    for (const destination of outputs) {
        const partialPath = createScanCleanupEnginePartialPath(destination.path, callId);
        const partialLstat = await tryLstatIdentity(partialPath);
        entries.push({
            destinationPath: destination.path,
            partialPath,
            partialPreExisted: partialLstat !== null,
        });
    }
    return entries;
}

function registerWorkerExitProof(entry: IManagedWorker, brokerRun: IJobBrokerRunContext): void {
    if (entry.registeredProofSinks.has(brokerRun.onTerminationProof)) {
        return;
    }
    entry.registeredProofSinks.add(brokerRun.onTerminationProof);
    brokerRun.onTerminationProof(entry.exitProof);
}

function registerGroupExitProofs(group: IManagedWorkerGroup, brokerRun: IJobBrokerRunContext): void {
    registerWorkerExitProof(group.controller, brokerRun);
    for (const threadEntry of group.threadWorkers) {
        registerWorkerExitProof(threadEntry, brokerRun);
    }
}

function notifyGroupThreadFault(group: IManagedWorkerGroup): void {
    if (group.memory === null || group.faultPointer === 0) {
        return;
    }
    try {
        reportNativeWasmThreadFault(group.memory, group.faultPointer);
    } catch {
        // Best-effort fault-cell notification when shared memory is unavailable.
    }
}

function endManagedWorker(entry: IManagedWorker): {terminationAttempt: Promise<boolean>; exitProof: Promise<boolean>} {
    if (entry.terminationAttempt !== null) {
        return {
            terminationAttempt: entry.terminationAttempt,
            exitProof: entry.exitProof,
        };
    }
    entry.ending = true;
    if (entry.exited) {
        entry.resolveExitProof();
        allLiveWorkers.delete(entry);
        entry.terminationAttempt = Promise.resolve(true);
        return {
            terminationAttempt: entry.terminationAttempt,
            exitProof: entry.exitProof,
        };
    }

    entry.terminationAttempt = new Promise<boolean>((resolveAttempt) => {
        let done = false;
        const settle = (proven: boolean) => {
            if (done) {
                return;
            }
            done = true;
            entry.worker.off('exit', onExit);
            if (proven) {
                entry.exited = true;
                entry.resolveExitProof();
                allLiveWorkers.delete(entry);
            }
            resolveAttempt(proven);
        };
        const onExit = () => settle(true);
        entry.worker.once('exit', onExit);
        if (entry.exited) {
            settle(true);
            return;
        }
        Promise.resolve()
            .then(() => entry.worker.terminate())
            .then(
                () => {
                    if (entry.exited) {
                        settle(true);
                        return;
                    }
                    // Wait for the exit event so the thread exit is observed, while settling immediately once it fires.
                    void entry.exitProof.then(() => settle(true));
                },
                (error: unknown) => {
                    logger.warn('Scan-cleanup engine worker termination failed', {
                        error: getErrorMessage(error),
                    });
                    settle(entry.exited);
                },
            );
    });
    return {
        terminationAttempt: entry.terminationAttempt,
        exitProof: entry.exitProof,
    };
}

function attachPersistentThreadFaultListeners(
    threadWorker: Worker,
    group: IManagedWorkerGroup,
    threadId: number,
    leaseState: ILeaseState,
): void {
    // Persistent fault watchers across the thread worker's lifetime (kept at module
    // scope so closures never retain the startup `reply.memory` / `reply.module`).
    threadWorker.on('message', (threadReply: TScanCleanupEngineThreadWorkerReply) => {
        if (!threadReply || typeof threadReply !== 'object') {
            return;
        }
        if (threadReply.type === 'fault') {
            group.faulted = true;
            group.faultReason ??= threadReply.message;
            notifyGroupThreadFault(group);
        }
    });
    threadWorker.on('error', (error: unknown) => {
        if (!group.ending) {
            group.faulted = true;
            group.faultReason ??= getErrorMessage(error);
            notifyGroupThreadFault(group);
        }
    });
    threadWorker.on('exit', (code: number) => {
        if (!group.ending) {
            group.faulted = true;
            group.faultReason ??= `Scan-cleanup thread worker ${threadId} exited unexpectedly (${code})`;
            notifyGroupThreadFault(group);
            if (!group.busy) {
                void endManagedWorkerGroup(group, leaseState);
            } else {
                leaseState.groups.delete(group);
            }
        }
    });
}

/**
 * K1: terminates the controller AND all N thread workers (N + 1 handles owned
 * directly by main), awaiting ALL N + 1 exit events. Controller exit alone
 * proves nothing; failure on ANY worker leaves termination unproven.
 */
function endManagedWorkerGroup(
    group: IManagedWorkerGroup,
    leaseState?: ILeaseState,
): {terminationAttempt: Promise<boolean>; exitProof: Promise<boolean>} {
    if (group.teardownResult !== null) {
        if (leaseState) {
            leaseState.groups.delete(group);
        }
        return group.teardownResult;
    }
    group.ending = true;
    group.busy = true;
    leaseState?.groups.delete(group);
    leaseState?.retiringGroups.add(group);
    const allEntries: IManagedWorker[] = [group.controller, ...group.threadWorkers];
    const results = allEntries.map((entry) => endManagedWorker(entry));
    const exitProof = Promise.all(results.map((result) => result.exitProof)).then(() => {
        // Release main's reference to the shared WebAssembly.Memory once all N + 1
        // workers have exited so V8 can reclaim the SharedArrayBuffer promptly.
        group.memory = null;
        return true;
    });
    const terminationAttempt = Promise.all(results.map((result) => result.terminationAttempt)).then((provenList) =>
        provenList.every(Boolean),
    );
    const teardownResult = {terminationAttempt, exitProof};
    group.teardownResult = teardownResult;
    if (leaseState) {
        void terminationAttempt.then((proven) => {
            if (proven) {
                leaseState.retiringGroups.delete(group);
            }
        });
    }
    return teardownResult;
}

function getOrCreateLeaseState(lease: IJobBrokerLease): ILeaseState {
    let state = leaseStates.get(lease);
    if (!state) {
        state = {
            groups: new Set(),
            retiringGroups: new Set(),
            sessionDepth: 0,
            activeSlots: 0,
            slotWaiters: [],
        };
        leaseStates.set(lease, state);
    }
    return state;
}

function resolveEffectiveSlotLimit(requestedCpuTokens: number, lease: IJobBrokerLease): number {
    const requested = Number.isFinite(requestedCpuTokens) ? Math.floor(requestedCpuTokens) : 1;
    const leased = Number.isFinite(lease.resources.cpuTokens) ? Math.floor(lease.resources.cpuTokens) : 1;
    return Math.max(1, Math.min(requested, leased));
}

function acquireLeaseSlot(
    leaseState: ILeaseState,
    lease: IJobBrokerLease,
    requestedCpuTokens: number,
    requestedSlotCost: number,
    signal: AbortSignal,
): Promise<number> {
    if (signal.aborted) {
        return Promise.reject(abortErrorFromSignal(signal));
    }
    const slotLimit = resolveEffectiveSlotLimit(requestedCpuTokens, lease);
    const slotCost = Math.max(1, Math.min(requestedSlotCost, slotLimit));
    if (leaseState.activeSlots + slotCost <= slotLimit) {
        leaseState.activeSlots += slotCost;
        return Promise.resolve(slotCost);
    }
    return new Promise<number>((resolveSlot, rejectSlot) => {
        const waiter: ILeaseSlotWaiter = {
            requestedCpuTokens,
            slotCost,
            grant: () => {
                signal.removeEventListener('abort', waiter.onAbort);
                resolveSlot(slotCost);
            },
            reject: (error: Error) => {
                signal.removeEventListener('abort', waiter.onAbort);
                rejectSlot(error);
            },
            signal,
            onAbort: () => {
                const index = leaseState.slotWaiters.indexOf(waiter);
                if (index >= 0) {
                    leaseState.slotWaiters.splice(index, 1);
                }
                rejectSlot(abortErrorFromSignal(signal));
            },
        };
        signal.addEventListener('abort', waiter.onAbort, {once: true});
        if (signal.aborted) {
            waiter.onAbort();
            return;
        }
        leaseState.slotWaiters.push(waiter);
    });
}

function releaseLeaseSlot(leaseState: ILeaseState, lease: IJobBrokerLease, slotCost: number): void {
    leaseState.activeSlots = Math.max(0, leaseState.activeSlots - slotCost);
    for (let index = 0; index < leaseState.slotWaiters.length;) {
        const waiter = leaseState.slotWaiters[index]!;
        if (waiter.signal.aborted) {
            leaseState.slotWaiters.splice(index, 1);
            waiter.reject(abortErrorFromSignal(waiter.signal));
            continue;
        }
        const slotLimit = resolveEffectiveSlotLimit(waiter.requestedCpuTokens, lease);
        if (leaseState.activeSlots + waiter.slotCost <= slotLimit) {
            leaseState.slotWaiters.splice(index, 1);
            leaseState.activeSlots += waiter.slotCost;
            waiter.grant();
            continue;
        }
        index += 1;
    }
}

function createWorkerInstance(workerPath: string, workerData: IScanCleanupEngineWorkerData): Worker {
    if (workerFactoryOverride !== null) {
        return workerFactoryOverride(workerPath, workerData);
    }
    return new Worker(workerPath, {workerData});
}

function createThreadsControllerWorkerInstance(workerPath: string, workerData: IScanCleanupEngineThreadsControllerWorkerData): Worker {
    if (threadsControllerWorkerFactoryOverride !== null) {
        return threadsControllerWorkerFactoryOverride(workerPath, workerData);
    }
    return new Worker(workerPath, {workerData});
}

function createThreadWorkerInstance(workerPath: string, workerData: IScanCleanupEngineThreadWorkerData): Worker {
    if (threadWorkerFactoryOverride !== null) {
        return threadWorkerFactoryOverride(workerPath, workerData);
    }
    return new Worker(workerPath, {workerData});
}

function createManagedWorkerEntry(worker: Worker, wasmPath: string, moduleSha256: string, brokerRun: IJobBrokerRunContext): IManagedWorker {
    totalWorkersSpawned += 1;
    const exitDeferred = Promise.withResolvers<boolean>();
    const entry: IManagedWorker = {
        worker,
        wasmPath,
        moduleSha256,
        ending: false,
        exited: false,
        exitProof: exitDeferred.promise,
        resolveExitProof: () => exitDeferred.resolve(true),
        terminationAttempt: null,
        registeredProofSinks: new WeakSet(),
    };
    allLiveWorkers.add(entry);

    worker.on('error', (error: unknown) => {
        logger.debug('Scan-cleanup engine worker emitted error', {
            error: getErrorMessage(error),
        });
    });
    worker.on('exit', () => {
        entry.exited = true;
        entry.resolveExitProof();
        allLiveWorkers.delete(entry);
    });
    // Register the worker's real exit proof immediately on spawn (before dispatching
    // work) so `broker.run` cannot release its lease while this worker is still alive.
    registerWorkerExitProof(entry, brokerRun);
    return entry;
}

async function spawnManagedSingleGroup(
    leaseState: ILeaseState,
    workerPath: string,
    verified: IVerifiedScanCleanupModule,
    signal: AbortSignal,
    brokerRun: IJobBrokerRunContext,
    onUnprovenExitProof: (proof: Promise<boolean>) => void,
): Promise<IManagedWorkerGroup> {
    if (signal.aborted) {
        throw abortErrorFromSignal(signal);
    }
    const {wasmPath, sha256: expectedSha256} = verified;
    const worker = createWorkerInstance(workerPath, {module: verified.module, moduleSha256: expectedSha256});
    const controller = createManagedWorkerEntry(worker, wasmPath, expectedSha256, brokerRun);
    const group: IManagedWorkerGroup = {
        variant: 'single',
        threads: 1,
        controller,
        threadWorkers: [],
        wasmPath,
        wasmFileIdentity: verified.fileIdentity,
        moduleSha256: expectedSha256,
        memory: null,
        faultPointer: 0,
        faultReason: null,
        faulted: false,
        busy: true,
        ending: false,
        teardownResult: null,
    };
    leaseState.groups.add(group);
    worker.on('exit', () => {
        if (!group.ending) {
            group.faulted = true;
            group.faultReason ??= 'Scan-cleanup worker exited unexpectedly';
            if (!group.busy) {
                void endManagedWorkerGroup(group, leaseState);
            } else {
                leaseState.groups.delete(group);
            }
        }
    });

    return new Promise<IManagedWorkerGroup>((resolveGroup, rejectGroup) => {
        let settled = false;
        const cleanup = () => {
            worker.off('message', onMessage);
            worker.off('error', onError);
            worker.off('exit', onExit);
            signal.removeEventListener('abort', onAbort);
        };
        const failAndTerminate = (baseError: Error) => {
            if (settled) {
                return;
            }
            settled = true;
            cleanup();
            const {terminationAttempt, exitProof} = endManagedWorkerGroup(group, leaseState);
            registerGroupExitProofs(group, brokerRun);
            void terminationAttempt.then((proven) => {
                if (!proven) {
                    onUnprovenExitProof(exitProof);
                }
                rejectGroup(
                    proven
                        ? baseError
                        : markUnprovenNativeTermination(baseError, 'Scan-cleanup engine worker termination could not be confirmed'),
                );
            });
        };
        const onMessage = (reply: TScanCleanupEngineWorkerReply) => {
            if (!reply || typeof reply !== 'object') {
                return;
            }
            if (reply.type === 'ready') {
                if (reply.moduleSha256 !== expectedSha256) {
                    failAndTerminate(
                        new ScanCleanupEngineError(
                            'ENGINE_UNAVAILABLE',
                            'Scan-cleanup WASM module digest mismatch between main and worker',
                        ),
                    );
                    return;
                }
                if (settled) {
                    return;
                }
                settled = true;
                cleanup();
                resolveGroup(group);
                return;
            }
            if (reply.type === 'result' && reply.ok === false) {
                failAndTerminate(new ScanCleanupEngineError('ENGINE_UNAVAILABLE', reply.error));
            }
        };
        const onError = (error: Error) => {
            failAndTerminate(new ScanCleanupEngineError('ENGINE_UNAVAILABLE', getErrorMessage(error), {cause: error}));
        };
        const onExit = (code: number) => {
            failAndTerminate(
                new ScanCleanupEngineError('ENGINE_UNAVAILABLE', `Scan-cleanup engine worker exited during startup (${code})`),
            );
        };
        const onAbort = () => {
            failAndTerminate(abortErrorFromSignal(signal));
        };

        worker.on('message', onMessage);
        worker.on('error', onError);
        worker.on('exit', onExit);
        signal.addEventListener('abort', onAbort, {once: true});
        if (signal.aborted) {
            onAbort();
        }
    });
}

async function spawnManagedThreadsGroup(
    leaseState: ILeaseState,
    controllerWorkerPath: string,
    threadWorkerPath: string,
    verified: IVerifiedScanCleanupModule,
    threads: number,
    maximumMemoryPages: number | undefined,
    signal: AbortSignal,
    brokerRun: IJobBrokerRunContext,
    onUnprovenExitProof: (proof: Promise<boolean>) => void,
): Promise<IManagedWorkerGroup> {
    if (signal.aborted) {
        throw abortErrorFromSignal(signal);
    }
    const {wasmPath, sha256: expectedSha256} = verified;
    const controllerWorker = createThreadsControllerWorkerInstance(controllerWorkerPath, {
        module: verified.module,
        moduleSha256: expectedSha256,
        threads,
        ...(maximumMemoryPages === undefined ? {} : {maximumMemoryPages}),
    });
    const controller = createManagedWorkerEntry(controllerWorker, wasmPath, expectedSha256, brokerRun);
    const group: IManagedWorkerGroup = {
        variant: 'threads',
        threads,
        controller,
        threadWorkers: [],
        wasmPath,
        wasmFileIdentity: verified.fileIdentity,
        moduleSha256: expectedSha256,
        memory: null,
        faultPointer: 0,
        faultReason: null,
        faulted: false,
        busy: true,
        ending: false,
        teardownResult: null,
    };
    leaseState.groups.add(group);
    controllerWorker.on('exit', () => {
        if (!group.ending) {
            group.faulted = true;
            group.faultReason ??= 'Scan-cleanup threaded controller worker exited unexpectedly';
            notifyGroupThreadFault(group);
            if (!group.busy) {
                void endManagedWorkerGroup(group, leaseState);
            } else {
                leaseState.groups.delete(group);
            }
        }
    });

    return new Promise<IManagedWorkerGroup>((resolveGroup, rejectGroup) => {
        let settled = false;
        let spawnsInitiated = false;
        let startedCount = 0;
        const threadStartupCleanups: Array<() => void> = [];

        const cleanup = () => {
            controllerWorker.off('message', onControllerMessage);
            controllerWorker.off('error', onControllerError);
            controllerWorker.off('exit', onControllerExit);
            signal.removeEventListener('abort', onAbort);
            for (const fn of threadStartupCleanups.splice(0)) {
                fn();
            }
        };

        const failAndTerminate = (baseError: Error) => {
            if (settled) {
                return;
            }
            settled = true;
            cleanup();
            notifyGroupThreadFault(group);
            const {terminationAttempt, exitProof} = endManagedWorkerGroup(group, leaseState);
            registerGroupExitProofs(group, brokerRun);
            void terminationAttempt.then((proven) => {
                if (!proven) {
                    onUnprovenExitProof(exitProof);
                }
                rejectGroup(
                    proven
                        ? baseError
                        : markUnprovenNativeTermination(baseError, 'Scan-cleanup engine worker termination could not be confirmed'),
                );
            });
        };

        const onControllerMessage = (reply: TScanCleanupEngineThreadsControllerReply) => {
            if (settled || !reply || typeof reply !== 'object') {
                return;
            }
            if (reply.type === 'ready') {
                if (reply.moduleSha256 !== expectedSha256) {
                    failAndTerminate(
                        new ScanCleanupEngineError(
                            'ENGINE_UNAVAILABLE',
                            'Scan-cleanup threaded WASM module digest mismatch between main and controller',
                        ),
                    );
                }
                return;
            }
            if (reply.type === 'result' && reply.ok === false) {
                failAndTerminate(new ScanCleanupEngineError('ENGINE_UNAVAILABLE', reply.error));
                return;
            }
            if (reply.type !== 'spawn-threads' || spawnsInitiated) {
                return;
            }
            spawnsInitiated = true;

            if (reply.moduleSha256 !== expectedSha256) {
                failAndTerminate(
                    new ScanCleanupEngineError(
                        'ENGINE_UNAVAILABLE',
                        'Scan-cleanup threaded WASM module digest mismatch between main and controller',
                    ),
                );
                return;
            }
            if (
                !(reply.module instanceof WebAssembly.Module) ||
                !(reply.memory instanceof WebAssembly.Memory) ||
                !Array.isArray(reply.spawns) ||
                reply.spawns.length !== threads
            ) {
                failAndTerminate(
                    new ScanCleanupEngineError(
                        'ENGINE_UNAVAILABLE',
                        'Threaded scan-cleanup controller returned invalid thread spawn payload',
                    ),
                );
                return;
            }

            group.memory = reply.memory;
            group.faultPointer = reply.faultPointer;

            for (const spawn of reply.spawns) {
                if (settled) {
                    return;
                }
                if (signal.aborted) {
                    failAndTerminate(abortErrorFromSignal(signal));
                    return;
                }
                let threadWorker: Worker;
                try {
                    threadWorker = createThreadWorkerInstance(threadWorkerPath, {
                        module: reply.module,
                        memory: reply.memory,
                        threadId: spawn.threadId,
                        startArg: spawn.startArg,
                        faultPointer: reply.faultPointer,
                    });
                } catch (error) {
                    failAndTerminate(
                        new ScanCleanupEngineError(
                            'ENGINE_UNAVAILABLE',
                            `Failed to spawn scan-cleanup thread worker ${spawn.threadId}: ${getErrorMessage(error)}`,
                            {cause: error},
                        ),
                    );
                    return;
                }

                // Main owns every thread worker handle directly and registers its exit proof on spawn (K1).
                const threadEntry = createManagedWorkerEntry(threadWorker, wasmPath, expectedSha256, brokerRun);
                group.threadWorkers.push(threadEntry);
                attachPersistentThreadFaultListeners(threadWorker, group, spawn.threadId, leaseState);

                let threadStarted = false;
                const onThreadStartupMessage = (threadReply: TScanCleanupEngineThreadWorkerReply) => {
                    if (settled || threadStarted || !threadReply || typeof threadReply !== 'object') {
                        return;
                    }
                    if (threadReply.type === 'started' && threadReply.threadId === spawn.threadId) {
                        threadStarted = true;
                        startedCount += 1;
                        if (startedCount === threads) {
                            settled = true;
                            cleanup();
                            resolveGroup(group);
                        }
                        return;
                    }
                    if (threadReply.type === 'failed') {
                        failAndTerminate(
                            new ScanCleanupEngineError(
                                'ENGINE_UNAVAILABLE',
                                `Scan-cleanup thread worker ${spawn.threadId} failed to start: ${threadReply.message}`,
                            ),
                        );
                        return;
                    }
                    if (threadReply.type === 'result' && threadReply.ok === false) {
                        failAndTerminate(new ScanCleanupEngineError('ENGINE_UNAVAILABLE', threadReply.error));
                        return;
                    }
                    if (threadReply.type === 'fault') {
                        failAndTerminate(
                            new ScanCleanupEngineError(
                                'ENGINE_UNAVAILABLE',
                                `Scan-cleanup thread worker ${spawn.threadId} trapped during startup: ${threadReply.message}`,
                            ),
                        );
                    }
                };
                const onThreadStartupError = (error: Error) => {
                    if (!threadStarted) {
                        failAndTerminate(
                            new ScanCleanupEngineError(
                                'ENGINE_UNAVAILABLE',
                                `Scan-cleanup thread worker ${spawn.threadId} error during startup: ${getErrorMessage(error)}`,
                                {cause: error},
                            ),
                        );
                    }
                };
                const onThreadStartupExit = (code: number) => {
                    if (!threadStarted) {
                        failAndTerminate(
                            new ScanCleanupEngineError(
                                'ENGINE_UNAVAILABLE',
                                `Scan-cleanup thread worker ${spawn.threadId} exited during startup (${code})`,
                            ),
                        );
                    }
                };

                threadWorker.on('message', onThreadStartupMessage);
                threadWorker.on('error', onThreadStartupError);
                threadWorker.on('exit', onThreadStartupExit);
                threadStartupCleanups.push(() => {
                    threadWorker.off('message', onThreadStartupMessage);
                    threadWorker.off('error', onThreadStartupError);
                    threadWorker.off('exit', onThreadStartupExit);
                });
            }
        };

        const onControllerError = (error: Error) => {
            failAndTerminate(new ScanCleanupEngineError('ENGINE_UNAVAILABLE', getErrorMessage(error), {cause: error}));
        };
        const onControllerExit = (code: number) => {
            failAndTerminate(
                new ScanCleanupEngineError('ENGINE_UNAVAILABLE', `Scan-cleanup threads controller exited during startup (${code})`),
            );
        };
        const onAbort = () => {
            failAndTerminate(abortErrorFromSignal(signal));
        };

        controllerWorker.on('message', onControllerMessage);
        controllerWorker.on('error', onControllerError);
        controllerWorker.on('exit', onControllerExit);
        signal.addEventListener('abort', onAbort, {once: true});
        if (signal.aborted) {
            onAbort();
        }
    });
}

async function cleanupCallOwnedArtifacts(ownership: readonly ICallDestinationOwnership[]): Promise<void> {
    if (ownership.length === 0) {
        return;
    }
    const pathsToRemove: string[] = [];
    for (const entry of ownership) {
        // Unlink ONLY this call's private staging partial; never touch or unlink `destinationPath`.
        if (!entry.partialPreExisted) {
            pathsToRemove.push(entry.partialPath);
        }
    }
    await Promise.all(pathsToRemove.map((filePath) => rm(filePath, {force: true}))).catch(() => undefined);
}

async function commitStagedOutputs(
    result: IScanCleanupEngineResult,
    callId: number,
    ownership: readonly ICallDestinationOwnership[],
    inputIdentities: readonly IInputAttachmentIdentity[],
    signal: AbortSignal,
): Promise<void> {
    const allowedDestinations = new Set(ownership.map((entry) => entry.destinationPath));
    const stagedCommits: Array<{partialPath: string; destinationPath: string}> = [];
    for (const output of result.outputs) {
        for (const plane of output.planes) {
            if (!allowedDestinations.has(plane.path)) {
                throw new ScanCleanupEngineError(
                    'ENGINE_INVALID_RESULT',
                    `Scan-cleanup worker reported an unrequested output destination: ${plane.path}`,
                );
            }
            stagedCommits.push({
                partialPath: createScanCleanupEnginePartialPath(plane.path, callId),
                destinationPath: plane.path,
            });
        }
    }
    if (stagedCommits.length === 0) {
        return;
    }
    if (signal.aborted) {
        throw abortErrorFromSignal(signal);
    }
    // Re-validate every destination and staging partial for symlinks/input-aliases right before atomic commit.
    for (const commit of stagedCommits) {
        await validateOutputPathDoesNotAliasInputs(commit.destinationPath, inputIdentities);
        await validateOutputPathDoesNotAliasInputs(commit.partialPath, inputIdentities);
    }
    if (signal.aborted) {
        throw abortErrorFromSignal(signal);
    }
    const newlyPublished: Array<{destinationPath: string; dev: number; ino: number}> = [];
    try {
        for (const commit of stagedCommits) {
            if (signal.aborted) {
                throw abortErrorFromSignal(signal);
            }
            const partialStat = await lstat(commit.partialPath);
            let destinationExisted = true;
            try {
                await lstat(commit.destinationPath);
            } catch (error) {
                if ((error as NodeJS.ErrnoException | undefined)?.code === 'ENOENT') {
                    destinationExisted = false;
                } else {
                    throw error;
                }
            }
            await rename(commit.partialPath, commit.destinationPath);
            if (!destinationExisted) {
                newlyPublished.push({
                    destinationPath: commit.destinationPath,
                    dev: partialStat.dev,
                    ino: partialStat.ino,
                });
            }
        }
    } catch (error) {
        for (const published of newlyPublished) {
            try {
                const currentStat = await lstat(published.destinationPath);
                if (currentStat.dev === published.dev && currentStat.ino === published.ino) {
                    await rm(published.destinationPath, {force: true});
                }
            } catch {
                // Best-effort rollback of newly created destination; ignore missing/unreadable files.
            }
        }
        throw error;
    }
}

async function dispatchCallOnGroup(
    leaseState: ILeaseState,
    group: IManagedWorkerGroup,
    callId: number,
    request: IScanCleanupEngineRequest,
    ownership: ICallDestinationOwnership[],
    inputIdentities: readonly IInputAttachmentIdentity[],
    signal: AbortSignal,
    brokerRun: IJobBrokerRunContext,
    onUnprovenExitProof: (proof: Promise<boolean>) => void,
    onProgress?: (progress: IScanCleanupEngineProgress) => void,
): Promise<IScanCleanupEngineResult> {
    const {worker} = group.controller;

    return new Promise<IScanCleanupEngineResult>((resolveResult, rejectResult) => {
        let settled = false;
        let terminating = false;

        const cleanup = () => {
            worker.off('message', onMessage);
            worker.off('error', onError);
            worker.off('exit', onExit);
            signal.removeEventListener('abort', onAbort);
        };

        const terminateAndReject = (buildError: () => Error) => {
            if (settled || terminating) {
                return;
            }
            terminating = true;
            cleanup();
            const {terminationAttempt, exitProof} = endManagedWorkerGroup(group, leaseState);
            registerGroupExitProofs(group, brokerRun);
            void terminationAttempt.then(async (proven) => {
                if (proven) {
                    await cleanupCallOwnedArtifacts(ownership);
                } else {
                    onUnprovenExitProof(exitProof);
                }
                if (settled) {
                    return;
                }
                settled = true;
                const baseError = buildError();
                rejectResult(
                    proven
                        ? baseError
                        : markUnprovenNativeTermination(baseError, 'Scan-cleanup engine worker termination could not be confirmed'),
                );
            });
        };

        const onMessage = (reply: TScanCleanupEngineWorkerReply) => {
            if (settled || terminating || !reply || typeof reply !== 'object') {
                return;
            }
            if (reply.type === 'progress' && reply.callId === callId) {
                try {
                    onProgress?.({
                        stage: reply.stage,
                        completed: reply.completed,
                        total: reply.total,
                    });
                } catch (error) {
                    logger.warn('Scan-cleanup progress callback threw', {error: getErrorMessage(error)});
                }
                return;
            }
            if (reply.type === 'call-result' && reply.callId === callId) {
                cleanup();
                if (!reply.ok) {
                    // Recycle the entire worker group on failure so no dirty/faulted Wasm state is reused.
                    const replyCode = reply.code;
                    const replyError = reply.error;
                    const replyNativeErrorCode = reply.nativeErrorCode;
                    const replyFaulted = reply.faulted === true;
                    terminateAndReject(() => {
                        const message =
                            (replyFaulted || group.faulted) && group.faultReason !== null
                                ? `${replyError}: ${group.faultReason}`
                                : replyError;
                        return new ScanCleanupEngineError(replyCode, message, {
                            ...(replyNativeErrorCode === undefined ? {} : {nativeErrorCode: replyNativeErrorCode}),
                        });
                    });
                    return;
                }

                const result = reply.result;
                if (signal.aborted) {
                    terminateAndReject(() => abortErrorFromSignal(signal));
                    return;
                }

                // D05: apply 256 MiB high-water recycling to linear memory (shared memory for Host B).
                const exceedsHighWater = result.linearMemoryBytes > SCAN_CLEANUP_ENGINE_HIGH_WATER_LINEAR_MEMORY_BYTES;
                const mustTerminateGroup = exceedsHighWater || leaseState.sessionDepth === 0 || group.faulted;
                if (mustTerminateGroup) {
                    terminating = true;
                    if (exceedsHighWater) {
                        totalWorkersRecycled += 1;
                    }
                    const {terminationAttempt, exitProof} = endManagedWorkerGroup(group, leaseState);
                    registerGroupExitProofs(group, brokerRun);
                    void terminationAttempt.then(async (proven) => {
                        if (settled) {
                            return;
                        }
                        if (!proven) {
                            onUnprovenExitProof(exitProof);
                            settled = true;
                            rejectResult(
                                markUnprovenNativeTermination(
                                    new ScanCleanupEngineError(
                                        'ENGINE_FAILED',
                                        exceedsHighWater
                                            ? 'Scan-cleanup engine worker recycling termination could not be confirmed'
                                            : 'Scan-cleanup engine worker exit could not be confirmed before lease release',
                                    ),
                                    'Scan-cleanup engine worker termination could not be confirmed',
                                ),
                            );
                            return;
                        }
                        if (signal.aborted) {
                            await cleanupCallOwnedArtifacts(ownership);
                            if (settled) {
                                return;
                            }
                            settled = true;
                            rejectResult(abortErrorFromSignal(signal));
                            return;
                        }
                        try {
                            await commitStagedOutputs(result, callId, ownership, inputIdentities, signal);
                        } catch (commitError) {
                            await cleanupCallOwnedArtifacts(ownership);
                            if (settled) {
                                return;
                            }
                            settled = true;
                            rejectResult(commitError instanceof Error ? commitError : new Error(getErrorMessage(commitError)));
                            return;
                        }
                        if (settled) {
                            return;
                        }
                        settled = true;
                        resolveResult(result);
                    });
                    return;
                }

                // Warm session worker group (<= 256 MiB): commit staged partial -> final on main thread before returning group to pool.
                void commitStagedOutputs(result, callId, ownership, inputIdentities, signal).then(
                    () => {
                        if (
                            !group.ending &&
                            !group.faulted &&
                            !group.controller.exited &&
                            group.threadWorkers.every((threadEntry) => !threadEntry.exited)
                        ) {
                            group.busy = false;
                        }
                        if (settled) {
                            return;
                        }
                        settled = true;
                        resolveResult(result);
                    },
                    async (commitError: unknown) => {
                        await cleanupCallOwnedArtifacts(ownership);
                        if (
                            !group.ending &&
                            !group.faulted &&
                            !group.controller.exited &&
                            group.threadWorkers.every((threadEntry) => !threadEntry.exited)
                        ) {
                            group.busy = false;
                        }
                        if (settled) {
                            return;
                        }
                        settled = true;
                        rejectResult(commitError instanceof Error ? commitError : new Error(getErrorMessage(commitError)));
                    },
                );
            }
        };

        const onError = (error: Error) => {
            terminateAndReject(() => new ScanCleanupEngineError('ENGINE_FAILED', getErrorMessage(error), {cause: error}));
        };

        const onExit = (code: number) => {
            group.controller.exited = true;
            terminateAndReject(
                () => new ScanCleanupEngineError('ENGINE_FAILED', `Scan-cleanup engine worker exited unexpectedly (${code})`),
            );
        };

        const onAbort = () => {
            terminateAndReject(() => abortErrorFromSignal(signal));
        };

        worker.on('message', onMessage);
        worker.on('error', onError);
        worker.on('exit', onExit);
        signal.addEventListener('abort', onAbort, {once: true});

        if (signal.aborted) {
            onAbort();
            return;
        }

        try {
            worker.postMessage({
                type: 'call',
                callId,
                request,
            } satisfies IScanCleanupEngineWorkerCallMessage);
        } catch (error) {
            terminateAndReject(() => new ScanCleanupEngineError('ENGINE_FAILED', getErrorMessage(error), {cause: error}));
        }
    });
}

async function terminateLeaseGroups(
    leaseState: ILeaseState,
    brokerRun: IJobBrokerRunContext,
    groups: readonly IManagedWorkerGroup[],
    failureMessage: string,
): Promise<void> {
    if (groups.length === 0) {
        return;
    }
    const terminations = groups.map((group) => {
        const {terminationAttempt} = endManagedWorkerGroup(group, leaseState);
        registerGroupExitProofs(group, brokerRun);
        return terminationAttempt;
    });
    const results = await Promise.all(terminations);
    if (results.some((proven) => !proven)) {
        throw markUnprovenNativeTermination(
            new ScanCleanupEngineError('ENGINE_FAILED', failureMessage),
            'Scan-cleanup engine worker termination could not be confirmed',
        );
    }
}

/**
 * Runs a lease-bound scan-cleanup session that may reuse warm workers across
 * multiple `runScanCleanupEngineCall` invocations under `brokerRun`, then
 * deterministically terminates every worker (controller and threads), registers
 * every exit proof with `brokerRun.onTerminationProof`, and awaits every `exit`
 * before returning.
 */
export async function withScanCleanupEngineSession<T>(
    brokerRun: IJobBrokerRunContext,
    fn: (sessionBrokerRun: IJobBrokerRunContext) => Promise<T>,
): Promise<T> {
    const activeLease = getActiveJobBrokerLease(brokerRun);
    if (activeLease === undefined) {
        throw new ScanCleanupEngineError('ENGINE_INVALID_REQUEST', 'Scan-cleanup engine session requires an active broker lease');
    }
    const leaseState = getOrCreateLeaseState(activeLease);
    leaseState.sessionDepth += 1;
    let fnResult!: T;
    let fnError: unknown;
    let fnThrew = false;
    try {
        fnResult = await fn(brokerRun);
    } catch (error) {
        fnError = error;
        fnThrew = true;
    } finally {
        leaseState.sessionDepth -= 1;
    }
    let teardownError: unknown;
    if (leaseState.sessionDepth === 0) {
        try {
            const sessionGroups = [...new Set([...leaseState.groups, ...leaseState.retiringGroups])];
            await terminateLeaseGroups(
                leaseState,
                brokerRun,
                sessionGroups,
                'Scan-cleanup engine worker exit could not be confirmed at session close',
            );
        } catch (error) {
            teardownError = error;
        }
    }
    if (teardownError !== undefined) {
        if (fnThrew && getUnprovenNativeTerminationDetail(fnError) !== undefined) {
            throw fnError;
        }
        throw teardownError;
    }
    if (fnThrew) {
        throw fnError;
    }
    return fnResult;
}

/**
 * Terminates and awaits exit of every idle worker group still attached to a
 * broker lease. Call in a lease's `finally` block when deterministic exit
 * before lease release is required.
 */
export async function releaseScanCleanupEngineLeaseWorkers(brokerRun: IJobBrokerRunContext): Promise<void> {
    const leaseState = leaseStates.get(brokerRun.lease);
    if (!leaseState || (leaseState.groups.size === 0 && leaseState.retiringGroups.size === 0)) {
        return;
    }
    const idleGroups = [...leaseState.groups].filter((group) => !group.busy && !group.ending);
    const groupsToJoin = [...new Set([...idleGroups, ...leaseState.retiringGroups])];
    await terminateLeaseGroups(
        leaseState,
        brokerRun,
        groupsToJoin,
        'Scan-cleanup engine worker exit could not be confirmed at lease release',
    );
}

/**
 * Frozen desktop Wasm scan-cleanup engine client entry point (Host A & Rayon Host B).
 * Selects Host B (`variant: 'threads'`, `min(cpuTokens, 4)` threads) when
 * `options.exclusivePage === true && options.cpuTokens >= 2`, otherwise Host A
 * (`variant: 'single'`). Runs under the caller's active broker lease
 * (`options.brokerRun`) and never acquires a lease of its own. Outside
 * `withScanCleanupEngineSession`, all spawned workers (1 for Host A, N + 1 for
 * Host B) are terminated and awaited before this call settles so no worker can
 * outlive its broker lease.
 */
export async function runScanCleanupEngineCall(
    request: IScanCleanupEngineRequest,
    options: IScanCleanupEngineCallOptions,
): Promise<IScanCleanupEngineResult> {
    const generation = shutdownGeneration;
    if (options.signal.aborted) {
        throw abortErrorFromSignal(options.signal);
    }
    const activeLease = getActiveJobBrokerLease(options.brokerRun);
    if (activeLease === undefined) {
        throw new ScanCleanupEngineError('ENGINE_INVALID_REQUEST', 'Scan-cleanup engine requires an active broker lease');
    }

    const selection =
        threadsTestOptionsOverride?.forceThreads !== undefined
            ? {
                  variant: 'threads' as const,
                  threads: Math.max(1, Math.min(SCAN_CLEANUP_ENGINE_MAX_THREADS, Math.floor(threadsTestOptionsOverride.forceThreads))),
              }
            : selectScanCleanupEngineVariant({
                  exclusivePage: options.exclusivePage,
                  cpuTokens: options.cpuTokens,
              });

    const wasmRole: TDesktopWasmRole = selection.variant === 'threads' ? 'scan-cleanup-threads' : 'scan-cleanup';
    let wasmPath: string;
    let wasmSha256: string;
    let singleWorkerPath: string | null = null;
    let threadsControllerWorkerPath: string | null = null;
    let threadWorkerPath: string | null = null;

    if (selection.variant === 'threads') {
        const threadsDescriptor = await resolveScanCleanupEngineThreadsModuleDescriptor(options.signal);
        if (threadsDescriptor === null) {
            throw new ScanCleanupEngineError('ENGINE_UNAVAILABLE', 'Scan-cleanup threaded WASM engine module is unavailable');
        }
        threadsControllerWorkerPath = resolveScanCleanupWorkerBundlePath('scan-cleanup-engine-threads-controller');
        threadWorkerPath = resolveScanCleanupWorkerBundlePath('scan-cleanup-engine-thread');
        if (threadsControllerWorkerPath === null || threadWorkerPath === null) {
            throw new ScanCleanupEngineError('ENGINE_UNAVAILABLE', 'Scan-cleanup threaded engine worker bundle is unavailable');
        }
        wasmPath = threadsDescriptor.wasmPath;
        wasmSha256 = threadsDescriptor.sha256;
    } else {
        const singleDescriptor = await resolveScanCleanupEngineModuleDescriptor(options.signal);
        if (singleDescriptor === null) {
            throw new ScanCleanupEngineError('ENGINE_UNAVAILABLE', 'Scan-cleanup WASM engine module is unavailable');
        }
        singleWorkerPath = resolveScanCleanupWorkerBundlePath('scan-cleanup-engine');
        if (singleWorkerPath === null) {
            throw new ScanCleanupEngineError('ENGINE_UNAVAILABLE', 'Scan-cleanup engine worker bundle is unavailable');
        }
        wasmPath = singleDescriptor.wasmPath;
        wasmSha256 = singleDescriptor.sha256;
    }

    const callId = nextCallId++;
    const inputIdentities = await admitRequestBeforeDispatch(request, callId);
    if (options.signal.aborted) {
        throw abortErrorFromSignal(options.signal);
    }

    const leaseState = getOrCreateLeaseState(activeLease);
    const requestedSlotCost = selection.variant === 'threads' ? selection.threads : 1;
    const heldSlotCost = await acquireLeaseSlot(leaseState, activeLease, options.cpuTokens, requestedSlotCost, options.signal);

    let unprovenExitProof: Promise<boolean> | null = null;
    const recordUnprovenExitProof = (proof: Promise<boolean>) => {
        unprovenExitProof = proof;
    };

    try {
        if (options.signal.aborted) {
            throw abortErrorFromSignal(options.signal);
        }
        if (getActiveJobBrokerLease(options.brokerRun) !== activeLease) {
            throw new ScanCleanupEngineError('ENGINE_INVALID_REQUEST', 'Scan-cleanup engine requires an active broker lease');
        }

        const execute = async (executionSignal: AbortSignal): Promise<IScanCleanupEngineResult> => {
            const ownership = await snapshotCallDestinationOwnership(request, callId);
            if (executionSignal.aborted) {
                throw abortErrorFromSignal(executionSignal);
            }
            if (getActiveJobBrokerLease(options.brokerRun) !== activeLease) {
                throw new ScanCleanupEngineError('ENGINE_INVALID_REQUEST', 'Scan-cleanup engine requires an active broker lease');
            }
            // A replaced file at the same path gets a new witness, so it misses warm groups and re-enters verification.
            const wasmFileIdentity = await readWasmFileIdentity(wasmPath).catch(() => null);
            if (wasmFileIdentity === null) {
                throw new ScanCleanupEngineError('ENGINE_UNAVAILABLE', 'Scan-cleanup WASM engine module is unavailable');
            }
            if (executionSignal.aborted) {
                throw abortErrorFromSignal(executionSignal);
            }
            let group =
                leaseState.sessionDepth > 0
                    ? [...leaseState.groups].find(
                          (candidate) =>
                              !candidate.busy &&
                              !candidate.ending &&
                              !candidate.faulted &&
                              !candidate.controller.exited &&
                              candidate.threadWorkers.every((threadEntry) => !threadEntry.exited) &&
                              candidate.variant === selection.variant &&
                              candidate.threads === selection.threads &&
                              candidate.wasmPath === wasmPath &&
                              candidate.wasmFileIdentity === wasmFileIdentity &&
                              candidate.moduleSha256 === wasmSha256,
                      )
                    : undefined;
            if (group) {
                group.busy = true;
                registerGroupExitProofs(group, options.brokerRun);
            } else {
                // Concurrent misses share one verified read, hash and compile per role, path, digest and witness.
                // Each waiter races only its own signal; the shared load keeps running for the others.
                const loaded = await raceWithAbortSignal(
                    loadVerifiedWasmModule({
                        role: wasmRole,
                        filePath: wasmPath,
                        expectedSha256: wasmSha256,
                        expectedFileIdentity: wasmFileIdentity,
                    }),
                    executionSignal,
                );
                if (executionSignal.aborted) {
                    throw abortErrorFromSignal(executionSignal);
                }
                if (getActiveJobBrokerLease(options.brokerRun) !== activeLease) {
                    throw new ScanCleanupEngineError('ENGINE_INVALID_REQUEST', 'Scan-cleanup engine requires an active broker lease');
                }
                if (generation !== shutdownGeneration) {
                    throw new ScanCleanupEngineError('ENGINE_UNAVAILABLE', 'Scan-cleanup engine client shut down during startup');
                }
                const verified: IVerifiedScanCleanupModule = {
                    wasmPath,
                    fileIdentity: wasmFileIdentity,
                    module: loaded.module,
                    sha256: loaded.sha256,
                };
                group =
                    selection.variant === 'threads'
                        ? await spawnManagedThreadsGroup(
                              leaseState,
                              threadsControllerWorkerPath!,
                              threadWorkerPath!,
                              verified,
                              selection.threads,
                              threadsTestOptionsOverride?.maximumMemoryPages,
                              executionSignal,
                              options.brokerRun,
                              recordUnprovenExitProof,
                          )
                        : await spawnManagedSingleGroup(
                              leaseState,
                              singleWorkerPath!,
                              verified,
                              executionSignal,
                              options.brokerRun,
                              recordUnprovenExitProof,
                          );
            }
            return dispatchCallOnGroup(
                leaseState,
                group,
                callId,
                request,
                ownership,
                inputIdentities,
                executionSignal,
                options.brokerRun,
                recordUnprovenExitProof,
                options.onProgress,
            );
        };

        if (options.timeoutMs !== undefined) {
            return await runWithAdmittedExecutionTimeout(
                {
                    timeoutMs: options.timeoutMs,
                    label: `evb-scan-cleanup(${request.operation})`,
                    signal: options.signal,
                },
                execute,
            );
        }

        return await execute(options.signal);
    } finally {
        const deferredProof = unprovenExitProof as Promise<boolean> | null;
        if (deferredProof !== null) {
            void deferredProof.finally(() => {
                releaseLeaseSlot(leaseState, activeLease, heldSlotCost);
            });
        } else {
            releaseLeaseSlot(leaseState, activeLease, heldSlotCost);
        }
    }
}

/** Terminates all live engine workers (used on app quit / tests). */
export async function shutdownScanCleanupEngineClient(): Promise<void> {
    shutdownGeneration += 1;
    const proofs: Array<Promise<boolean>> = [];
    for (const entry of [...allLiveWorkers]) {
        const {exitProof} = endManagedWorker(entry);
        proofs.push(exitProof);
    }
    await Promise.all(proofs);
}

export function setScanCleanupEngineWorkerFactoryForTests(factory: TWorkerFactory | null): void {
    workerFactoryOverride = factory;
}

export function setScanCleanupEngineThreadsWorkerFactoriesForTests(
    factories: {
        controller?: TThreadsControllerWorkerFactory | null;
        thread?: TThreadWorkerFactory | null;
    } | null,
): void {
    threadsControllerWorkerFactoryOverride = factories?.controller ?? null;
    threadWorkerFactoryOverride = factories?.thread ?? null;
}

export function setScanCleanupEngineThreadsTestOptionsForTests(options: IScanCleanupEngineThreadsTestOptions | null): void {
    threadsTestOptionsOverride = options;
}

export function getScanCleanupEngineStatsForTests() {
    return {
        liveWorkers: allLiveWorkers.size,
        totalWorkersSpawned,
        totalWorkersRecycled,
    };
}

export function resetScanCleanupEngineStatsForTests(): void {
    totalWorkersSpawned = 0;
    totalWorkersRecycled = 0;
}
