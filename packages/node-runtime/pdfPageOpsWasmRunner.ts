import {
    assertPdfViewerDataMatchesQuery,
    createTempSiblingPath,
    getCloneStagingDirPath,
    PDF_PAGE_OPS_WASM_FILE_NAME,
    PDF_TILE_WASM_FILE_NAME,
    PdfPageOpsNativeError,
    resolvePdfPageOpsWasmPath,
    resolvePdfTileWasmPath,
    type IDesktopPageOpsAppendOutcome,
    type IDesktopPageOpsHostOptions,
} from './pdfPageOpsHost';
import {
    AppendExtentSink,
    AppendExtentUnsupportedError,
    openAppendExtentChain,
    type IAppendExtentChain,
    type IAppendExtentManifest,
    type IExtentSegment,
} from './pdfAppendExtents';
import {
    loadVerifiedWasmModule,
    loadVerifiedWasmModuleSync,
    readExpectedDesktopWasmSha256,
    readWasmFileIdentitySync,
} from './verifiedWasmLoader';
import {execFileSync} from 'node:child_process';
import * as v from 'valibot';
import {assertNever} from '@contracts/assertNever';
import {
    CLASSIFY_PAGE_IMAGES_REPORT_SCHEMA,
    INSPECT_PDF_OPTIMIZE_REPORT_SCHEMA,
    RECOMPRESS_IMAGES_REPORT_SCHEMA,
    REPLACE_PAGE_IMAGES_REPORT_SCHEMA,
    SCAN_CLEANUP_PAGE_OPS_REPORT_SCHEMA,
} from '@contracts/browserPageOpsWriters';
import {decodePageGeometry} from '@contracts/decodePageGeometry';
import {
    PDF_CONFORMANCE_FACTS_SCHEMA,
    PDF_PAGE_DISPLAY_LIST_MAX_JSON_BYTES,
    PDF_PAGE_IMAGE_MAX_REPORT_BYTES,
    type IDesktopPageOpsReplyMap,
    type TDesktopPageOpsKind,
    type TDesktopPageOpsMutations,
    type TDesktopPageOpsRequest,
} from '@contracts/desktopPdfPageOps';
import {PDF_PRINT_LAYOUT_REPORT_SCHEMA} from '@contracts/documentsPlatformFeatureSchemas';
import {PDF_NATIVE_TEXT_BOX_APPEARANCE_LIMITS, normalizePdfNativeTextBoxAppearanceMetadata} from '@contracts/nativePdfTextBoxAppearance';
import {PDF_APPEND_ADMISSION_SCHEMA} from '@contracts/pdfAppendAdmission';
import {PDF_DECRYPT_PASSWORD_MAX_BYTES} from '@contracts/pdfDecryptSchemas';
import {encodeOcrTextVisibilityTail, PDF_OCR_TEXT_VISIBILITY_REPORT_SCHEMA} from '@contracts/pdfOcrTextVisibility';
import {PDF_PAGE_DISPLAY_LIST_SCHEMA} from '@contracts/pdfPageDisplayList';
import {
    PDF_PAGE_IMAGE_MAX_PIXELS,
    PDF_PAGE_IMAGE_REPORT_SCHEMA,
    PDF_PAGE_IMAGE_REQUEST_SCHEMA,
    PDF_VIEWER_SLICE_MAX_BYTES,
    type TPdfPageImageRequest,
    type TPdfPageTileRequest,
} from '@contracts/pdfPageImage';
import {PDF_VIEWER_DATA_MAX_JSON_BYTES, PDF_VIEWER_DATA_SCHEMA, PDF_VIEWER_QUERY_SCHEMA} from '@contracts/pdfViewerData';
import {
    PDF_DECRYPT_OUTCOME_FORMAT,
    PDF_DECRYPT_OUTCOME_SCHEMA_VERSION,
    type TPdfNativeSaveReportWire,
} from '@contracts/pdfPageOpsWire.generated';
import {isRecord} from '@contracts/runtimeGuards';
import type {IWasmLinearMemorySample} from '@contracts/wasmLinearMemory';
import {randomFillSync, randomUUID} from 'node:crypto';
import {
    chmodSync,
    closeSync,
    constants as fsConstants,
    copyFileSync,
    existsSync,
    fstatSync,
    fsyncSync,
    ftruncateSync,
    linkSync,
    lstatSync,
    mkdirSync,
    mkdtempSync,
    openSync,
    readSync,
    realpathSync,
    renameSync,
    rmSync,
    statSync,
    unlinkSync,
    writeSync,
} from 'node:fs';
import {tmpdir, totalmem} from 'node:os';
import {basename, dirname, join, resolve} from 'node:path';
import {
    BYTES_HEADER,
    FILE_REQUEST_HEADER,
    MAX_BUFFER_BYTES,
    OPERATION_CODES,
    REQUEST_HEADER,
    REQUEST_MAGIC,
    REQUEST_VERSION,
    REQUEST_VERSION_FILES,
    RESPONSE_JSON,
    RESPONSE_TEXT_BOX_APPEARANCE,
    RESPONSE_WRITTEN,
    TEXT_BOX_APPEARANCE_HEADER,
    U32_BYTES,
    WRITTEN_HEADER,
} from '@contracts/browserPageOpsWasm.generated';
import {admitNativeWasmTool, type INativeWasmStandardExports} from '@contracts/admitNativeWasmTool';
import {getCheckedWasmMemoryView} from '@contracts/getCheckedWasmMemoryView';
import {NATIVE_ERROR_ENVELOPE_SCHEMA, type INativeErrorEnvelope} from '@contracts/nativeErrors';
import {decodeSerializableErrorEnvelope} from '@contracts/serializableError';
import {
    decodePdfViewerSliceResponse,
    encodePdfViewerSliceOptions,
    openPdfPageTileSession,
    renderPdfPageTile,
    type IPdfPageTileSession,
} from '@wasm-runtime/pdfPageTile';
import type {WasmJobCollector} from '@wasm-runtime/wasmJobTelemetry';

const MIB = 1024 * 1024;
const FOUR_GIB = 4 * 1024 * MIB;
const COPY_CHUNK_BYTES = 4 * MIB;
const MAX_COLLECTION_ITEMS = 100_000;
const MAX_PATH_INPUT_PDF_PAGES = 1_000_000;
export const MAX_SIDECAR_BYTES = 256 * MIB;
export const PDF_PAGE_DISPLAY_LIST_MAX_RESPONSE_BYTES = PDF_PAGE_DISPLAY_LIST_MAX_JSON_BYTES + BYTES_HEADER.bytes;
export const PDF_PAGE_IMAGE_MAX_RESPONSE_BYTES = PDF_PAGE_IMAGE_MAX_REPORT_BYTES + WRITTEN_HEADER.bytes;
export const PDF_VIEWER_DATA_MAX_RESPONSE_BYTES = PDF_VIEWER_DATA_MAX_JSON_BYTES + BYTES_HEADER.bytes;
export const PDF_VIEWER_SLICE_MAX_RESPONSE_BYTES = PDF_VIEWER_SLICE_MAX_BYTES + BYTES_HEADER.bytes;
const MAX_OPEN_EXTRA_SOURCE_FDS = 16;
const MAX_U32 = 0xffff_ffff;
const CONFORMANCE_FLAG_STRICT = 1 << 0;
const CONFORMANCE_FLAG_WITH_MARKERS = 1 << 1;
const CONFORMANCE_FLAG_MARKERS_ONLY = 1 << 2;
export const HOST_SOURCE_READ_CACHE_BLOCK_BYTES = 128 * 1024;
export const HOST_SOURCE_READ_CACHE_MAX_BLOCKS = 16;
const PERSISTENT_HOST_SOURCE_READ_CACHE_MAX_BLOCKS = 128; // 16 MiB across commands on one runner
const VIEWER_SESSION_LRU_CAPACITY = 4;
const TILE_SESSION_LRU_CAPACITY = 3;
const TILE_SESSION_MAX_TOTAL_MEMORY_BYTES = 128 * MIB;
const NETPBM_MAX_DIMENSION = 32_768;
const NETPBM_DEFAULT_TILE_PX = 1024;

const textEncoder = new TextEncoder();
const textDecoder = new TextDecoder();
const requestMagicBytes = textEncoder.encode(REQUEST_MAGIC);

export function defaultDesktopPageOpsWasmHighWaterBytes() {
    return totalmem() > FOUR_GIB ? 256 * MIB : 128 * MIB;
}

interface IHostSourceEntry {
    fd: number | null;
    /** Source 0 of an Optimize append pass: its witnessed extent chain, read in place of `fd`. */
    chain?: IAppendExtentChain;
    len: number | null;
    lenSinkGen?: number | undefined;
    fdIdentity?: string;
    dev?: bigint | undefined;
    ino?: bigint | undefined;
    aliasCheckOpenGen?: number | undefined;
    aliasesSink?: boolean | undefined;
    path: string;
}

interface IHostSinkState {
    fd: number | null;
    path: string;
    dev?: bigint | undefined;
    ino?: bigint | undefined;
    openGeneration?: number | undefined;
    mutationGeneration?: number | undefined;
    inPlace: boolean;
    exclusive?: boolean | undefined;
    createdBySink?: boolean | undefined;
    originalLen: number;
    baseSourceLen: number;
    baseCopied: boolean;
    writtenAny: boolean;
    maxLen: number;
    maxBytes?: number | undefined;
    limitExceeded?: boolean | undefined;
    extent?: IHostExtentState | undefined;
}

/** One attempt of an Optimize append pass under the append-extent pilot. */
interface IHostExtentState {
    /** The first positive write at source 0's end may stage a tail; false on the ordinary replay. */
    pilot: boolean;
    simulateCloneMiss: boolean;
    sink: AppendExtentSink | null;
    /** The first unsupported write: further mutations are refused and the pass replays on the ordinary path. */
    replay: AppendExtentUnsupportedError | null;
    /** The first host fault; the guest sees only -1, so a nominal guest success cannot clear it. */
    fault: {error: unknown} | null;
    sealed: IExtentSegment | null;
}

export interface IHostIoContext {
    sources: IHostSourceEntry[];
    extraOpenOrder: number[];
    sink: IHostSinkState | null;
    memory: WebAssembly.Memory | null;
}

interface IFileWitness {
    size: number;
    mtimeMs: number;
    ctimeMs: number;
    dev: number;
    ino: number;
}

type TPdfPageOpsWasmTool = INativeWasmStandardExports & {
    clearOutput?: (() => void) | undefined;
};

function readExports(exports: WebAssembly.Exports): TPdfPageOpsWasmTool {
    const admitted = admitNativeWasmTool(exports, {
        prefix: 'evb_pdf_page_ops',
        runExport: 'run',
        extraFunctions: {evb_pdf_page_ops_append_admission: 2},
    });
    if (!admitted.ok) {
        throw new PdfPageOpsNativeError(
            'native-failure',
            `evb-pdf-page-ops.wasm does not match this version of the app: ${admitted.reason}`,
        );
    }
    const clearOutputExport = exports.evb_pdf_page_ops_clear_output;
    return {
        ...admitted.tool,
        ...(typeof clearOutputExport === 'function' ? {clearOutput: clearOutputExport as () => void} : {}),
    };
}

function readErrorEnvelope(tool: INativeWasmStandardExports, resultCode: number): INativeErrorEnvelope {
    const length = tool.errorLen();
    const encoded =
        length === 0
            ? null
            : textDecoder.decode(getCheckedWasmMemoryView(tool.memory, tool.errorPtr(), length, 'evb-pdf-page-ops').slice());
    return (
        decodeSerializableErrorEnvelope(encoded, NATIVE_ERROR_ENVELOPE_SCHEMA, {allowBareJsonString: true}) ?? {
            code: 'native-failure',
            message: encoded ?? `evb-pdf-page-ops failed with result code ${resultCode}`,
        }
    );
}

/** What the host reads source bytes from: a descriptor, or an append extent chain that charges its own descriptor reads. */
type THostReadable = number | Pick<IAppendExtentChain, 'read'>;

/** One positional `readSync` attempt, counted as physical I/O even when it throws. */
function readSyncCounted(
    fd: THostReadable,
    target: Uint8Array,
    offset: number,
    length: number,
    position: number,
    telemetry: WasmJobCollector | null,
): number {
    if (typeof fd !== 'number') {
        return fd.read(target, offset, length, position);
    }
    if (telemetry) {
        telemetry.physicalReadCalls += 1;
    }
    const read = readSync(fd, target, offset, length, position);
    if (telemetry) {
        telemetry.physicalReadBytes += read;
    }
    return read;
}

function writeSyncCounted(
    fd: number,
    source: Uint8Array,
    offset: number,
    length: number,
    position: number,
    telemetry: WasmJobCollector | null,
): number {
    if (telemetry) {
        telemetry.physicalWriteCalls += 1;
    }
    const written = writeSync(fd, source, offset, length, position);
    if (telemetry) {
        telemetry.physicalWriteBytes += written;
    }
    return written;
}

function readExactSync(fd: THostReadable, target: Uint8Array, offset: number, telemetry: WasmJobCollector | null): boolean {
    let total = 0;
    while (total < target.byteLength) {
        const read = readSyncCounted(fd, target, total, target.byteLength - total, offset + total, telemetry);
        if (read <= 0) {
            return false;
        }
        total += read;
    }
    return true;
}

interface IReadCacheEntry {
    sourceIndex: number;
    sourceKey: string;
    dev?: bigint | undefined;
    ino?: bigint | undefined;
    path?: string | undefined;
    blockIndex: number;
    blockStart: number;
    validLen: number;
    data: Uint8Array;
}

/**
 * Fixed-size LRU read block cache for positional `evb_host_source_read` calls.
 * Supports both command-local isolation (keyed by `sourceIndex`) and
 * runner-scoped persistence across commands (keyed by `(path, fdIdentity)`
 * witness and invalidated on sink mutations or runner disposal).
 */
export class HostSourceReadCache {
    readonly blockBytes: number;
    readonly maxBlocks: number;
    private readonly entries = new Map<string, IReadCacheEntry>();
    private readonly freeBuffers: Uint8Array[] = [];
    private telemetry: WasmJobCollector | null;
    private mostRecent: IReadCacheEntry | null = null;

    constructor(
        blockBytes = HOST_SOURCE_READ_CACHE_BLOCK_BYTES,
        maxBlocks = HOST_SOURCE_READ_CACHE_MAX_BLOCKS,
        telemetry: WasmJobCollector | null = null,
    ) {
        this.blockBytes = blockBytes;
        this.maxBlocks = maxBlocks;
        this.telemetry = telemetry;
    }

    setTelemetry(telemetry: WasmJobCollector | null) {
        this.telemetry = telemetry;
    }

    readExact(sourceIndex: number, fd: THostReadable, target: Uint8Array, offset: number): boolean {
        return this.readExactKeyed(String(sourceIndex), sourceIndex, fd, target, offset);
    }

    readExactKeyed(
        sourceKey: string,
        sourceIndex: number,
        fd: THostReadable,
        target: Uint8Array,
        offset: number,
        dev?: bigint,
        ino?: bigint,
        path?: string,
    ): boolean {
        const len = target.byteLength;
        if (len === 0) {
            return true;
        }
        if (!Number.isSafeInteger(offset) || offset < 0 || !Number.isSafeInteger(offset + len)) {
            return false;
        }
        // Bypass for reads >= one block so large sequential scans and bulk reads
        // avoid extra copies and do not evict hot small random-access blocks.
        if (len >= this.blockBytes) {
            return readExactSync(fd, target, offset, this.telemetry);
        }

        let written = 0;
        while (written < len) {
            const pos = offset + written;
            const blockIndex = Math.floor(pos / this.blockBytes);
            const blockStart = blockIndex * this.blockBytes;
            const offsetInBlock = pos - blockStart;
            const sliceLen = Math.min(len - written, this.blockBytes - offsetInBlock);
            const entry = this.getOrFillBlock(
                sourceKey,
                sourceIndex,
                fd,
                blockIndex,
                blockStart,
                offsetInBlock,
                offsetInBlock + sliceLen,
                dev,
                ino,
                path,
            );
            if (!entry || offsetInBlock + sliceLen > entry.validLen) {
                return false;
            }
            target.set(entry.data.subarray(offsetInBlock, offsetInBlock + sliceLen), written);
            written += sliceLen;
        }
        return true;
    }

    private getOrFillBlock(
        sourceKey: string,
        sourceIndex: number,
        fd: THostReadable,
        blockIndex: number,
        blockStart: number,
        demandStart: number,
        minRequiredLen: number,
        dev?: bigint,
        ino?: bigint,
        path?: string,
    ): IReadCacheEntry | null {
        // The most recent block is already at the end of the LRU.
        const recent = this.mostRecent;
        if (recent?.sourceKey === sourceKey && recent.blockIndex === blockIndex && minRequiredLen <= recent.validLen) {
            return recent;
        }
        const key = `${sourceKey}:${blockIndex}`;
        const cached = this.entries.get(key);
        if (cached) {
            this.entries.delete(key);
            this.entries.set(key, cached);
            this.mostRecent = cached;
            if (minRequiredLen <= cached.validLen) {
                return cached;
            }
            try {
                const refreshedLen = this.fillBufferFromFd(fd, cached.data, blockStart, demandStart, minRequiredLen);
                if (refreshedLen <= 0) {
                    this.entries.delete(key);
                    this.releaseBuffer(cached.data);
                    return null;
                }
                cached.validLen = refreshedLen;
                return cached;
            } catch (error) {
                this.entries.delete(key);
                this.releaseBuffer(cached.data);
                throw error;
            }
        }

        const buffer = this.acquireBuffer();
        let validLen: number;
        try {
            validLen = this.fillBufferFromFd(fd, buffer, blockStart, demandStart, minRequiredLen);
        } catch (error) {
            this.releaseBuffer(buffer);
            throw error;
        }
        if (validLen <= 0) {
            this.releaseBuffer(buffer);
            return null;
        }
        const entry: IReadCacheEntry = {
            sourceIndex,
            sourceKey,
            ...(dev !== undefined ? {dev} : {}),
            ...(ino !== undefined ? {ino} : {}),
            ...(path !== undefined ? {path} : {}),
            blockIndex,
            blockStart,
            validLen,
            data: buffer,
        };
        this.entries.set(key, entry);
        this.mostRecent = entry;
        return entry;
    }

    /** Fills one block; bytes it brings in outside `[demandStart, demandEnd)` count as read-ahead. */
    private fillBufferFromFd(fd: THostReadable, buffer: Uint8Array, blockStart: number, demandStart: number, demandEnd: number): number {
        let total = 0;
        while (total < this.blockBytes) {
            const read = readSyncCounted(fd, buffer, total, this.blockBytes - total, blockStart + total, this.telemetry);
            if (read <= 0) {
                break;
            }
            total += read;
        }
        this.telemetry?.readAhead(total - Math.max(0, Math.min(total, demandEnd) - demandStart));
        return total;
    }

    private acquireBuffer(): Uint8Array {
        while (this.entries.size >= this.maxBlocks) {
            const oldestKey = this.entries.keys().next().value;
            if (oldestKey === undefined) {
                break;
            }
            const evicted = this.entries.get(oldestKey);
            this.entries.delete(oldestKey);
            if (evicted) {
                this.releaseBuffer(evicted.data);
            }
        }
        return this.freeBuffers.pop() ?? new Uint8Array(this.blockBytes);
    }

    private releaseBuffer(buffer: Uint8Array) {
        if (this.mostRecent?.data === buffer) {
            this.mostRecent = null;
        }
        if (this.freeBuffers.length < this.maxBlocks) {
            this.freeBuffers.push(buffer);
        }
    }

    /** Invalidates every cached block of `sourceIndex` overlapping `[start, end)`. */
    invalidateRange(sourceIndex: number, start: number, end: number) {
        if (end <= start || this.entries.size === 0) {
            return;
        }
        for (const [key, entry] of this.entries) {
            if (entry.sourceIndex !== sourceIndex) {
                continue;
            }
            const blockEnd = entry.blockStart + this.blockBytes;
            if (entry.blockStart < end && blockEnd > start) {
                this.entries.delete(key);
                this.releaseBuffer(entry.data);
            }
        }
    }

    /**
     * Invalidates every cached block of `sourceIndex` covering bytes at or past
     * `fromOffset` (used on truncation and file extension).
     */
    invalidateFrom(sourceIndex: number, fromOffset: number) {
        this.invalidateRange(sourceIndex, Math.max(0, fromOffset), Number.POSITIVE_INFINITY);
    }

    invalidateSource(sourceIndex: number) {
        this.invalidateRange(sourceIndex, 0, Number.POSITIVE_INFINITY);
    }

    invalidateByAlias(dev: bigint | undefined, ino: bigint | undefined, path: string) {
        if (this.entries.size === 0) {
            return;
        }
        const hasInode = dev !== undefined && ino !== undefined && ino !== 0n;
        for (const [key, entry] of this.entries) {
            const inodeMatch = hasInode && entry.dev !== undefined && entry.ino !== undefined && entry.dev === dev && entry.ino === ino;
            const pathMatch = entry.path !== undefined && (entry.path === path || sameFileSync(entry.path, path));
            if (inodeMatch || pathMatch) {
                this.entries.delete(key);
                this.releaseBuffer(entry.data);
            }
        }
    }

    cachedSourceIndices(): Set<number> {
        const indices = new Set<number>();
        for (const entry of this.entries.values()) {
            indices.add(entry.sourceIndex);
        }
        return indices;
    }

    clear() {
        this.mostRecent = null;
        this.entries.clear();
        this.freeBuffers.length = 0;
    }

    get size(): number {
        return this.entries.size;
    }
}

function writeExactSync(fd: number, source: Uint8Array, offset: number, telemetry: WasmJobCollector | null): boolean {
    let total = 0;
    while (total < source.byteLength) {
        const written = writeSyncCounted(fd, source, total, source.byteLength - total, offset + total, telemetry);
        if (written <= 0) {
            return false;
        }
        total += written;
    }
    return true;
}

function isAllZero(chunk: Uint8Array): boolean {
    const wordCount = Math.floor(chunk.byteLength / 4);
    if (wordCount > 0) {
        const words = new Uint32Array(chunk.buffer, chunk.byteOffset, wordCount);
        for (let i = 0; i < words.length; i += 1) {
            if (words[i] !== 0) {
                return false;
            }
        }
    }
    for (let i = wordCount * 4; i < chunk.byteLength; i += 1) {
        if (chunk[i] !== 0) {
            return false;
        }
    }
    return true;
}

function isSafeHostRange(offset: number, length: number) {
    return (
        Number.isSafeInteger(offset) && offset >= 0 && Number.isSafeInteger(length) && length >= 0 && Number.isSafeInteger(offset + length)
    );
}

function streamCopyFdRangeSync(
    srcFd: THostReadable,
    srcOffset: number,
    length: number,
    dstFd: number,
    dstOffset: number,
    scratch: Uint8Array,
    preserveHoles: boolean,
    telemetry: WasmJobCollector | null,
): boolean {
    let remaining = length;
    let readPos = srcOffset;
    let writePos = dstOffset;
    let skippedTrailingZero = false;
    while (remaining > 0) {
        const chunkLen = Math.min(remaining, scratch.byteLength);
        const chunk = chunkLen === scratch.byteLength ? scratch : scratch.subarray(0, chunkLen);
        if (!readExactSync(srcFd, chunk, readPos, telemetry)) {
            return false;
        }
        if (preserveHoles && isAllZero(chunk)) {
            skippedTrailingZero = true;
        } else {
            if (!writeExactSync(dstFd, chunk, writePos, telemetry)) {
                return false;
            }
            skippedTrailingZero = false;
        }
        readPos += chunkLen;
        writePos += chunkLen;
        remaining -= chunkLen;
    }
    if (preserveHoles && skippedTrailingZero) {
        ftruncateSync(dstFd, dstOffset + length);
    }
    return true;
}

function unlinkBestEffortSync(filePath: string) {
    try {
        unlinkSync(filePath);
    } catch {
        // Best-effort cleanup of a temporary or orphaned output file.
    }
}

const apfsDeviceCache = new Map<number, boolean>();

function isApfsDeviceSync(dev: number, directoryPath: string): boolean {
    const cached = apfsDeviceCache.get(dev);
    if (cached !== undefined) {
        return cached;
    }
    let isApfs = false;
    try {
        execFileSync('/bin/df', ['-T', 'apfs', directoryPath], {stdio: 'ignore'});
        isApfs = true;
    } catch {
        isApfs = false;
    }
    apfsDeviceCache.set(dev, isApfs);
    return isApfs;
}

function sameStatIdentity(left: ReturnType<typeof fstatSync>, right: ReturnType<typeof fstatSync>): boolean {
    return (
        left.dev === right.dev &&
        left.ino === right.ino &&
        left.size === right.size &&
        left.mtimeMs === right.mtimeMs &&
        left.ctimeMs === right.ctimeMs
    );
}

function tryReflinkBaseSync(srcPath: string, srcFd: number, dstPath: string): boolean {
    if (process.platform === 'darwin') {
        // Libuv's COPYFILE_FICLONE_FORCE returns ENOSYS on macOS; `/bin/cp -c` invokes APFS clonefile(2).
        // Gate on APFS + same device so `cp -c` never falls back to a dense copyfile(2) on non-APFS
        // volumes (which would bypass the sparse descriptor fallback), verify `srcPath` matches `srcFd`
        // before and after cloning so pathname replacement cannot substitute bytes, and install via a
        // deterministic private staging directory + `linkSync` so `dstPath` is created exclusively and
        // main-thread abort rollback can remove the directory if the worker is terminated mid-clone.
        const srcStat = fstatSync(srcFd);
        const dstDir = dirname(dstPath);
        if (
            !srcStat.isFile() ||
            srcStat.dev !== statSync(dstDir).dev ||
            existsSync(dstPath) ||
            !isApfsDeviceSync(srcStat.dev, dstDir) ||
            !sameStatIdentity(srcStat, statSync(srcPath))
        ) {
            return false;
        }
        const stageDir = getCloneStagingDirPath(dstPath);
        mkdirSync(stageDir, {mode: 0o700});
        try {
            const stageFile = join(stageDir, 'copy');
            execFileSync('/bin/cp', ['-c', '--', srcPath, stageFile], {stdio: 'ignore'});
            if (!sameStatIdentity(srcStat, statSync(srcPath))) {
                return false;
            }
            linkSync(stageFile, dstPath);
        } finally {
            try {
                rmSync(stageDir, {recursive: true, force: true});
            } catch {
                // Best-effort cleanup of private clone staging directory.
            }
        }
        if ((srcStat.mode & 0o200) === 0) {
            chmodSync(dstPath, (srcStat.mode & 0o777) | 0o200);
        }
        return true;
    }
    copyFileSync(srcPath, dstPath, fsConstants.COPYFILE_FICLONE_FORCE);
    return true;
}

const FORCED_CLONE_CAPABILITY_MISS_CODES: ReadonlySet<string> = new Set(['ENOTSUP', 'EOPNOTSUPP', 'ENOSYS']);

/** Whether a forced clone failed only because this filesystem or OS cannot clone; `EXDEV` counts only across devices. */
export function isForcedCloneCapabilityMiss(error: unknown, sourceDev: bigint, stageDev: bigint): boolean {
    const code = (error as NodeJS.ErrnoException | null)?.code;
    return code !== undefined && (FORCED_CLONE_CAPABILITY_MISS_CODES.has(code) || (code === 'EXDEV' && sourceDev !== stageDev));
}

/**
 * The append-extent pilot's first append onto a plain source 0. A verified
 * forced clone becomes the ordinary writable scratch output (its descriptor
 * is returned); a capability miss returns `'extent'` once the clone's
 * pathname is proven absent. Other platforms keep the legacy clone/copy.
 */
function routePilotFirstAppendSync(
    chain: IAppendExtentChain,
    srcLen: number,
    dstPath: string,
    simulateMiss: boolean,
): number | 'extent' | 'legacy' {
    if (chain.segmentCount > 1) {
        return 'extent';
    }
    if (!simulateMiss && process.platform !== 'linux') {
        return 'legacy';
    }
    try {
        if (simulateMiss) {
            throw Object.assign(new Error('Forced clone simulated as unsupported'), {code: 'ENOTSUP'});
        }
        copyFileSync(chain.basePath, dstPath, fsConstants.COPYFILE_EXCL | fsConstants.COPYFILE_FICLONE_FORCE);
    } catch (error) {
        const sourceDev = fstatSync(chain.baseFd, {bigint: true}).dev;
        if (!isForcedCloneCapabilityMiss(error, sourceDev, statSync(dirname(dstPath), {bigint: true}).dev)) {
            throw new PdfPageOpsNativeError('io', `Forced clone of the Optimize input failed: ${(error as Error).message}`);
        }
        if (lstatExists(dstPath)) {
            throw new PdfPageOpsNativeError('io', `Unexpected entry at the Optimize staging path after a clone miss: ${dstPath}`);
        }
        return 'extent';
    }
    let fd: number | null = null;
    try {
        chmodSync(dstPath, 0o600);
        fd = openSync(dstPath, 'r+');
        if (fstatSync(fd).size !== srcLen) {
            throw new PdfPageOpsNativeError('io', 'Forced clone of the Optimize input has the wrong length');
        }
        chain.assertUnchanged();
        return fd;
    } catch (error) {
        if (fd !== null) {
            closeSync(fd);
        }
        unlinkBestEffortSync(dstPath);
        throw error;
    }
}

function lstatExists(filePath: string) {
    try {
        lstatSync(filePath);
        return true;
    } catch (error) {
        if ((error as NodeJS.ErrnoException).code === 'ENOENT') {
            return false;
        }
        throw error;
    }
}

/**
 * Copies `source0` into a fresh staging file while preserving sparse holes:
 * tries a copy-on-write reflink (`/bin/cp -c` on macOS APFS, `COPYFILE_FICLONE_FORCE`
 * elsewhere) first, then falls back to zero-skipping chunked copy so multi-GiB
 * sparse PDFs never exhaust space. A composite extent chain has no single file
 * to clone and streams through the same loop.
 */
function copyBasePreservingSparseSync(
    srcPath: string,
    srcFd: number,
    chain: IAppendExtentChain | undefined,
    srcLen: number,
    dstPath: string,
    scratch: Uint8Array,
    telemetry: WasmJobCollector | null,
): number {
    let dstCreated = false;
    try {
        if (
            (chain === undefined || (chain.segmentCount === 1 && process.platform === 'darwin')) &&
            tryReflinkBaseSync(srcPath, srcFd, dstPath)
        ) {
            dstCreated = true;
            const fd = openSync(dstPath, 'r+');
            try {
                if (fstatSync(fd).size === srcLen) {
                    return fd;
                }
            } catch (error) {
                closeSync(fd);
                throw error;
            }
            closeSync(fd);
            unlinkSync(dstPath);
        }
    } catch {
        // Reflink unavailable on this filesystem or OS; fall through to sparse-preserving copy.
        if (dstCreated) {
            unlinkBestEffortSync(dstPath);
        }
    }
    const fd = chain
        ? openSync(dstPath, fsConstants.O_CREAT | fsConstants.O_EXCL | fsConstants.O_RDWR | (fsConstants.O_NOFOLLOW ?? 0), 0o600)
        : openSync(dstPath, 'w+');
    try {
        if (!streamCopyFdRangeSync(chain ?? srcFd, 0, srcLen, fd, 0, scratch, true, telemetry)) {
            throw new Error('Failed to stream source prefix into staging file');
        }
        return fd;
    } catch (error) {
        try {
            closeSync(fd);
        } catch {
            // Ignore close error during copy failure.
        }
        unlinkBestEffortSync(dstPath);
        throw error;
    }
}

function canonicalPathForAliasCheck(filePath: string): string {
    try {
        return realpathSync(filePath);
    } catch {
        const resolved = resolve(filePath);
        try {
            return join(realpathSync(dirname(resolved)), basename(resolved));
        } catch {
            return resolved;
        }
    }
}

function sameFileSync(pathA: string, pathB: string): boolean {
    if (pathA === pathB) {
        return true;
    }
    try {
        const statA = statSync(pathA);
        const statB = statSync(pathB);
        if (statA.dev !== 0 && statA.ino !== 0 && statA.dev === statB.dev && statA.ino === statB.ino) {
            return true;
        }
    } catch {
        // One path may not exist yet; fall through to canonical path comparison.
    }
    const canonA = canonicalPathForAliasCheck(pathA);
    const canonB = canonicalPathForAliasCheck(pathB);
    return process.platform === 'win32' ? canonA.toLowerCase() === canonB.toLowerCase() : canonA === canonB;
}

function captureFileWitness(filePath: string): IFileWitness | null {
    try {
        const st = statSync(filePath);
        if (!st.isFile()) {
            return null;
        }
        return {
            size: st.size,
            mtimeMs: st.mtimeMs,
            ctimeMs: st.ctimeMs,
            dev: st.dev,
            ino: st.ino,
        };
    } catch {
        return null;
    }
}

function assertFileWitnessUnchanged(filePath: string, expected: IFileWitness, label: string) {
    const current = captureFileWitness(filePath);
    if (
        !current ||
        current.size !== expected.size ||
        current.mtimeMs !== expected.mtimeMs ||
        current.ctimeMs !== expected.ctimeMs ||
        (expected.ino !== 0 && (current.dev !== expected.dev || current.ino !== expected.ino))
    ) {
        throw new PdfPageOpsNativeError('io', `${label} changed on disk while evb-pdf-page-ops was running: ${filePath}`);
    }
}

function ensureSourceLenSync(io: IHostIoContext, index: number): number {
    const entry = io.sources[index];
    if (!entry) {
        return -1;
    }
    const sinkMutationGen = io.sink?.mutationGeneration ?? 0;
    if (entry.len !== null) {
        // Closed sources skip eager per-write alias checks so multi-source merges
        // stay O(1); refresh their length lazily only if a sink mutation occurred.
        if (entry.fd !== null || (entry.lenSinkGen ?? 0) === sinkMutationGen) {
            return entry.len;
        }
        entry.len = null;
    }
    try {
        const st = entry.fd !== null ? fstatSync(entry.fd) : statSync(entry.path);
        if (!st.isFile()) {
            return -1;
        }
        entry.len = st.size;
        entry.lenSinkGen = sinkMutationGen;
        return entry.len;
    } catch {
        return -1;
    }
}

function ensureFdIdentitySync(entry: {fd: number | null; dev?: bigint | undefined; ino?: bigint | undefined}) {
    if (entry.fd === null || (entry.dev !== undefined && entry.ino !== undefined)) {
        return;
    }
    try {
        const st = fstatSync(entry.fd, {bigint: true});
        entry.dev = st.dev;
        entry.ino = st.ino;
    } catch {
        // Fall back to path-based alias comparison when fstat fails.
    }
}

function doesOpenSourceAliasSinkSync(source: IHostSourceEntry, sink: IHostSinkState): boolean {
    if (sink.fd !== null && source.fd !== null && sink.fd === source.fd) {
        return true;
    }
    const sinkOpenGen = sink.openGeneration ?? 0;
    if (source.aliasCheckOpenGen === sinkOpenGen && source.aliasesSink !== undefined) {
        return source.aliasesSink;
    }
    ensureFdIdentitySync(source);
    ensureFdIdentitySync(sink);
    let aliased: boolean;
    if (
        source.dev !== undefined &&
        source.ino !== undefined &&
        sink.dev !== undefined &&
        sink.ino !== undefined &&
        source.ino !== 0n &&
        sink.ino !== 0n
    ) {
        aliased = source.dev === sink.dev && source.ino === sink.ino;
    } else {
        aliased = sameFileSync(source.path, sink.path);
    }
    source.aliasCheckOpenGen = sinkOpenGen;
    source.aliasesSink = aliased;
    return aliased;
}

function collectInvalidationCandidateSources(openSources: ReadonlySet<number>, readCache: HostSourceReadCache | null): Iterable<number> {
    if (!readCache || readCache.size === 0) {
        return openSources;
    }
    const candidates = new Set<number>(openSources);
    for (const index of readCache.cachedSourceIndices()) {
        candidates.add(index);
    }
    return candidates;
}

function invalidateAliasedSourcesFrom(
    io: IHostIoContext,
    openSources: ReadonlySet<number>,
    readCache: HostSourceReadCache | null,
    fromOffset: number,
) {
    const sink = io.sink;
    if (!sink) {
        return;
    }
    sink.mutationGeneration = (sink.mutationGeneration ?? 0) + 1;
    ensureFdIdentitySync(sink);
    for (const i of collectInvalidationCandidateSources(openSources, readCache)) {
        const source = io.sources[i];
        if (!source || !doesOpenSourceAliasSinkSync(source, sink)) {
            continue;
        }
        source.len = null;
        readCache?.invalidateFrom(i, fromOffset);
    }
}

function invalidateAliasedSourcesAfterSinkMutation(
    io: IHostIoContext,
    openSources: ReadonlySet<number>,
    readCache: HostSourceReadCache | null,
    prevSinkMaxLen: number,
    writeStart: number,
    writeEnd: number,
) {
    const sink = io.sink;
    if (!sink) {
        return;
    }
    sink.mutationGeneration = (sink.mutationGeneration ?? 0) + 1;
    ensureFdIdentitySync(sink);
    for (const i of collectInvalidationCandidateSources(openSources, readCache)) {
        const source = io.sources[i];
        if (!source || !doesOpenSourceAliasSinkSync(source, sink)) {
            continue;
        }
        const knownLen = source.len === null ? prevSinkMaxLen : Math.min(prevSinkMaxLen, source.len);
        source.len = null;
        if (!readCache) {
            continue;
        }
        if (writeEnd > knownLen) {
            readCache.invalidateFrom(i, Math.min(knownLen, writeStart));
        } else if (writeEnd > writeStart) {
            readCache.invalidateRange(i, writeStart, writeEnd);
        }
    }
}

function ensureSourceFdSync(io: IHostIoContext, index: number, openSources: Set<number>, readCache: HostSourceReadCache | null): number {
    const entry = io.sources[index];
    if (!entry) {
        return -1;
    }
    if (entry.fd !== null) {
        ensureFdIdentitySync(entry);
        openSources.add(index);
        if (index > 0) {
            const pos = io.extraOpenOrder.indexOf(index);
            if (pos >= 0) {
                io.extraOpenOrder.splice(pos, 1);
                io.extraOpenOrder.push(index);
            }
        }
        return entry.fd;
    }
    if (index > 0) {
        while (io.extraOpenOrder.length >= MAX_OPEN_EXTRA_SOURCE_FDS) {
            const evictIndex = io.extraOpenOrder.shift();
            if (evictIndex !== undefined) {
                const evicted = io.sources[evictIndex];
                if (evicted && evicted.fd !== null) {
                    try {
                        closeSync(evicted.fd);
                    } catch {
                        // Ignore close error on LRU eviction.
                    }
                    evicted.fd = null;
                    evicted.dev = undefined;
                    evicted.ino = undefined;
                    evicted.aliasCheckOpenGen = undefined;
                    evicted.aliasesSink = undefined;
                    openSources.delete(evictIndex);
                    readCache?.invalidateSource(evictIndex);
                }
            }
        }
    }
    const fd = openSync(entry.path, 'r');
    const st = fstatSync(fd, {bigint: true});
    if (!st.isFile()) {
        closeSync(fd);
        return -1;
    }
    entry.fd = fd;
    entry.len = Number(st.size);
    entry.lenSinkGen = io.sink?.mutationGeneration ?? 0;
    entry.dev = st.dev;
    entry.ino = st.ino;
    entry.aliasCheckOpenGen = undefined;
    entry.aliasesSink = undefined;
    openSources.add(index);
    if (index > 0) {
        io.extraOpenOrder.push(index);
    }
    return fd;
}

function renameWithRetrySync(sourcePath: string, targetPath: string) {
    const maxAttempts = process.platform === 'win32' ? 5 : 1;
    let lastError: unknown;
    for (let attempt = 0; attempt < maxAttempts; attempt += 1) {
        try {
            renameSync(sourcePath, targetPath);
            return;
        } catch (error) {
            lastError = error;
            const code = (error as NodeJS.ErrnoException | undefined)?.code;
            if (attempt + 1 >= maxAttempts || (code !== 'EPERM' && code !== 'EACCES' && code !== 'EBUSY')) {
                throw error;
            }
            Atomics.wait(new Int32Array(new SharedArrayBuffer(4)), 0, 0, 20 * (attempt + 1));
        }
    }
    throw lastError;
}

export interface IPdfPageOpsWasmRunner {
    /** `wipeInput` zeroes the guest's copy of the request before it is freed (password frames). */
    runFileRequest(
        request: Uint8Array,
        io: IHostIoContext,
        options?: {wipeInput?: boolean; maxOutputBytes?: number},
    ): Uint8Array<ArrayBuffer>;
    runRawRequest(request: Uint8Array): Uint8Array<ArrayBuffer>;
    /** Runs a read-only viewer op (`ReadViewerData`, `ReadViewerSlice`, `ReadPageDisplayList`, `DecodePageImageFile`) reusing a runner-scoped Rust `ViewerSourceSession` when supported. */
    runViewerSessionFileRequest?(
        io: IHostIoContext,
        buildRequest: (afterPage: number) => Uint8Array,
        options?: {maxOutputBytes?: number},
    ): Uint8Array<ArrayBuffer>;
    /** Returns a cached `IPdfPageTileSession` for `(inputPath, witness, pageNumber, sliceOptions)` or opens and caches one. */
    getOrOpenTileSession?(key: string, tileModule: WebAssembly.Module, openSlice: () => Uint8Array): IPdfPageTileSession;
    /** Refreshes a cached tile session's memory accounting after a render call, evicting older entries if over cap. */
    refreshTileSessionMemory?(key: string): void;
    /** Closes and removes a cached tile session (e.g. after a render error). */
    evictTileSession?(key: string): void;
    getVisibilitySessionIdentity?(sessionId: number): string | undefined;
    setVisibilitySessionIdentity?(sessionId: number, identity: string | null): void;
    getScanCleanupSessionIdentity?(sessionId: number): string | undefined;
    setScanCleanupSessionIdentity?(sessionId: number, identity: string | null): void;
    maybeRecycle(): void;
    dispose(): void;
    memoryBytes(): number;
    peakMemoryBytes?(): number;
    beginRequestMemorySample(): void;
    readRequestMemorySample(): IWasmLinearMemorySample;
    readWorkerMemoryDisposition(): IWasmLinearMemorySample & {retirementLimitBytes: number; retireWorker: boolean};
    /** Routes this request's host I/O, instantiation and trap into `collector`; pass null when it ends. */
    attachRequestTelemetry?(collector: WasmJobCollector | null): void;
}

/**
 * Reusable single-threaded runner over one compiled `evb-pdf-page-ops.wasm`
 * module with synchronous positional Node `fs` host imports (`evb_host`).
 */
export function createPdfPageOpsWasmRunner(
    wasmModule: WebAssembly.Module,
    options: {
        highWaterBytes?: number;
        workerOwnsRetirement?: boolean;
        readCacheBlockBytes?: number;
        readCacheMaxBlocks?: number;
    } = {},
): IPdfPageOpsWasmRunner {
    const highWaterBytes = options.highWaterBytes ?? defaultDesktopPageOpsWasmHighWaterBytes();
    const readCacheBlockBytes = options.readCacheBlockBytes ?? HOST_SOURCE_READ_CACHE_BLOCK_BYTES;
    const readCacheMaxBlocks = options.readCacheMaxBlocks ?? HOST_SOURCE_READ_CACHE_MAX_BLOCKS;
    const persistentReadCacheMaxBlocks = options.readCacheMaxBlocks ?? PERSISTENT_HOST_SOURCE_READ_CACHE_MAX_BLOCKS;
    const copyBuffer = new Uint8Array(COPY_CHUNK_BYTES);
    let tool: TPdfPageOpsWasmTool | null = null;
    let activeIo: IHostIoContext | null = null;
    let activeOpenSources: Set<number> = new Set();
    let activeReadCache: HostSourceReadCache | null = null;
    const persistentReadCache = new HostSourceReadCache(readCacheBlockBytes, persistentReadCacheMaxBlocks, null);
    let telemetry: WasmJobCollector | null = null;

    function ensureSinkOpen(io: IHostIoContext): IHostSinkState | null {
        const sink = io.sink;
        if (!sink) {
            return null;
        }
        if (sink.fd === null) {
            const truncatesExisting = !sink.inPlace && !sink.exclusive;
            if (sink.inPlace) {
                sink.fd = openSync(sink.path, 'r+');
            } else if (sink.exclusive) {
                const exclusiveFlags =
                    fsConstants.O_CREAT |
                    fsConstants.O_EXCL |
                    fsConstants.O_RDWR |
                    (typeof fsConstants.O_NOFOLLOW === 'number' ? fsConstants.O_NOFOLLOW : 0);
                sink.fd = openSync(sink.path, exclusiveFlags, 0o600);
                sink.createdBySink = true;
            } else {
                sink.fd = openSync(sink.path, 'w+');
                sink.createdBySink = true;
            }
            sink.dev = undefined;
            sink.ino = undefined;
            sink.openGeneration = (sink.openGeneration ?? 0) + 1;
            ensureFdIdentitySync(sink);
            if (truncatesExisting) {
                // Opening with `'w+'` truncates any aliased target to 0 bytes.
                invalidateAliasedSourcesFrom(io, activeOpenSources, activeReadCache, 0);
                persistentReadCache.invalidateByAlias(sink.dev, sink.ino, sink.path);
            }
        } else {
            ensureFdIdentitySync(sink);
        }
        return sink;
    }

    const checkedView = (pointer: number, len: number, label: string, memory = activeIo?.memory ?? tool?.memory) =>
        memory ? getCheckedWasmMemoryView(memory, pointer, len, label) : null;

    /** Records the first failure of a pilot attempt and answers the guest with -1. */
    function latchExtentFailure(extent: IHostExtentState | undefined, error: unknown) {
        if (extent === undefined) {
            return -1;
        }
        if (error instanceof AppendExtentUnsupportedError) {
            extent.replay ??= error;
        } else {
            extent.fault ??= {error};
        }
        return -1;
    }

    /**
     * The pilot's sink write. Routes the first positive write at source 0's
     * end to a tail (or a verified forced clone), keeps later writes in the
     * tail, and returns false when the ordinary sink path should take it.
     */
    function writeAppendExtentSync(
        io: IHostIoContext,
        sink: IHostSinkState,
        extent: IHostExtentState,
        at: number,
        pointer: number,
        len: number,
    ) {
        if (extent.fault !== null) {
            throw extent.fault.error;
        }
        if (extent.replay !== null) {
            throw extent.replay;
        }
        if (len === 0) {
            return true;
        }
        if (extent.sink === null) {
            const source0 = io.sources[0];
            if (!extent.pilot || !source0?.chain || sink.writtenAny || sink.baseCopied || sink.fd !== null || at !== sink.baseSourceLen) {
                return false;
            }
            const route = routePilotFirstAppendSync(source0.chain, sink.baseSourceLen, sink.path, extent.simulateCloneMiss);
            if (route !== 'extent') {
                extent.pilot = false;
                if (route !== 'legacy') {
                    sink.fd = route;
                    sink.createdBySink = true;
                    sink.baseCopied = true;
                    sink.maxLen = Math.max(sink.maxLen, sink.baseSourceLen);
                    sink.openGeneration = (sink.openGeneration ?? 0) + 1;
                    ensureFdIdentitySync(sink);
                }
                return false;
            }
            extent.sink = new AppendExtentSink(sink.baseSourceLen, source0.chain, sink.path, telemetry);
        }
        if (len > 0) {
            let written = false;
            try {
                extent.sink.write(checkedView(pointer, len, 'evb_host_sink_write', io.memory ?? undefined)!, at);
                written = true;
            } finally {
                telemetry?.hostWrite(written ? len : 0);
            }
            sink.writtenAny = true;
            sink.maxLen = Math.max(sink.maxLen, at + len);
        }
        return true;
    }

    const hostImports: WebAssembly.Imports = {
        evb_host: {
            evb_host_source_len(index: number): number {
                return activeIo ? ensureSourceLenSync(activeIo, index) : -1;
            },
            evb_host_source_read(index: number, offset: number, pointer: number, len: number): number {
                const extent = activeIo?.sink?.extent;
                if (extent && !isSafeHostRange(offset, len)) {
                    return latchExtentFailure(extent, new PdfPageOpsNativeError('io', 'Invalid append source read range'));
                }
                if (!activeIo?.memory || !Number.isFinite(offset) || offset < 0 || len < 0) {
                    return -1;
                }
                let delivered = false;
                try {
                    if (len === 0) {
                        return 0;
                    }
                    const fd = ensureSourceFdSync(activeIo, index, activeOpenSources, activeReadCache);
                    if (fd < 0) {
                        return -1;
                    }
                    const view = checkedView(pointer, len, 'evb_host_source_read', activeIo.memory)!;
                    const source = activeIo.sources[index];
                    const readable = source?.chain ?? fd;
                    const canUsePersistentCache =
                        source !== undefined &&
                        source.fdIdentity !== undefined &&
                        source.chain === undefined &&
                        (activeIo.sink === null || !doesOpenSourceAliasSinkSync(source, activeIo.sink));
                    delivered = canUsePersistentCache
                        ? persistentReadCache.readExactKeyed(
                              `${source.path}\0${source.fdIdentity!}`,
                              index,
                              readable,
                              view,
                              offset,
                              source.dev,
                              source.ino,
                              source.path,
                          )
                        : activeReadCache
                          ? activeReadCache.readExact(index, readable, view, offset)
                          : readExactSync(readable, view, offset, telemetry);
                    if (extent && !delivered) {
                        throw new PdfPageOpsNativeError('io', 'Append source read ended early');
                    }
                    return delivered ? 0 : -1;
                } catch (error) {
                    return latchExtentFailure(activeIo.sink?.extent, error);
                } finally {
                    if (delivered) {
                        telemetry?.hostReadRange(index, offset, len);
                    } else {
                        telemetry?.hostRead(0);
                    }
                }
            },
            evb_host_source_copy(index: number, offset: number, len: number, at: number): number {
                const extent = activeIo?.sink?.extent;
                if (extent && (!isSafeHostRange(offset, len) || !isSafeHostRange(at, len))) {
                    return latchExtentFailure(extent, new PdfPageOpsNativeError('io', 'Invalid append source copy range'));
                }
                if (
                    !activeIo ||
                    !Number.isFinite(offset) ||
                    !Number.isFinite(len) ||
                    !Number.isFinite(at) ||
                    offset < 0 ||
                    len < 0 ||
                    at < 0
                ) {
                    return -1;
                }
                try {
                    if (extent?.fault) {
                        throw extent.fault.error;
                    }
                    if (extent?.replay) {
                        throw extent.replay;
                    }
                    if (extent?.pilot && len > 0) {
                        throw new AppendExtentUnsupportedError('source copy into an append extent');
                    }
                    if (extent && len === 0) {
                        return 0;
                    }
                    if (activeIo.sink?.maxBytes !== undefined && (!isSafeHostRange(at, len) || at + len > activeIo.sink.maxBytes)) {
                        activeIo.sink.limitExceeded = true;
                        return -1;
                    }
                    const srcFd = ensureSourceFdSync(activeIo, index, activeOpenSources, activeReadCache);
                    const sink = srcFd >= 0 ? ensureSinkOpen(activeIo) : null;
                    if (!sink || sink.fd === null) {
                        return -1;
                    }
                    const prevMaxLen = sink.maxLen;
                    let copied = true;
                    try {
                        if (len > 0) {
                            copied = false;
                            copied = streamCopyFdRangeSync(
                                activeIo.sources[index]?.chain ?? srcFd,
                                offset,
                                len,
                                sink.fd,
                                at,
                                copyBuffer,
                                false,
                                telemetry,
                            );
                        }
                    } finally {
                        // One logical read and write for a host-to-host copy; syscalls count underneath.
                        telemetry?.hostRead(copied ? len : 0);
                        telemetry?.hostWrite(copied ? len : 0);
                        if (len > 0) {
                            invalidateAliasedSourcesAfterSinkMutation(
                                activeIo,
                                activeOpenSources,
                                activeReadCache,
                                prevMaxLen,
                                at,
                                at + len,
                            );
                            persistentReadCache.invalidateByAlias(sink.dev, sink.ino, sink.path);
                        }
                    }
                    if (!copied) {
                        if (extent) {
                            throw new PdfPageOpsNativeError('io', 'Append source copy failed');
                        }
                        return -1;
                    }
                    sink.writtenAny = true;
                    sink.maxLen = Math.max(sink.maxLen, at + len);
                    return 0;
                } catch (error) {
                    return latchExtentFailure(activeIo.sink?.extent, error);
                }
            },
            evb_host_sink_write(at: number, pointer: number, len: number): number {
                const extent = activeIo?.sink?.extent;
                if (extent && !isSafeHostRange(at, len)) {
                    return latchExtentFailure(extent, new PdfPageOpsNativeError('io', 'Invalid append sink write range'));
                }
                if (!activeIo?.memory || !Number.isFinite(at) || at < 0 || len < 0) {
                    return -1;
                }
                try {
                    const sink = activeIo.sink;
                    if (!sink) {
                        return -1;
                    }
                    if (sink.maxBytes !== undefined && (!isSafeHostRange(at, len) || at + len > sink.maxBytes)) {
                        sink.limitExceeded = true;
                        return -1;
                    }
                    if (sink.extent && writeAppendExtentSync(activeIo, sink, sink.extent, at, pointer, len)) {
                        return 0;
                    }
                    // Lazy copy-on-first-append: when an incremental op targets a separate output
                    // file and its VERY FIRST write begins at `source0Len`, clone or sparse-copy
                    // source 0's prefix first so no-op runs copy 0 bytes and full rewrites that
                    // start at offset 0 and grow past `source0Len` never clobber their own prefix.
                    if (!sink.inPlace && !sink.baseCopied && !sink.writtenAny && sink.baseSourceLen > 0 && at >= sink.baseSourceLen) {
                        const source0 = activeIo.sources[0];
                        const source0Fd = source0 ? ensureSourceFdSync(activeIo, 0, activeOpenSources, activeReadCache) : -1;
                        if (!source0 || source0Fd < 0 || sameFileSync(source0.path, sink.path)) {
                            return -1;
                        }
                        if (sink.fd !== null) {
                            closeSync(sink.fd);
                            sink.fd = null;
                        }
                        try {
                            sink.fd = copyBasePreservingSparseSync(
                                source0.path,
                                source0Fd,
                                source0.chain,
                                sink.baseSourceLen,
                                sink.path,
                                copyBuffer,
                                telemetry,
                            );
                            sink.createdBySink = true;
                        } finally {
                            sink.dev = undefined;
                            sink.ino = undefined;
                            sink.openGeneration = (sink.openGeneration ?? 0) + 1;
                            ensureFdIdentitySync(sink);
                            invalidateAliasedSourcesFrom(activeIo, activeOpenSources, activeReadCache, 0);
                            persistentReadCache.invalidateByAlias(sink.dev, sink.ino, sink.path);
                        }
                        sink.baseCopied = true;
                        sink.maxLen = Math.max(sink.maxLen, sink.baseSourceLen);
                    } else if (sink.fd === null) {
                        ensureSinkOpen(activeIo);
                    }
                    if (sink.fd === null) {
                        return -1;
                    }
                    if (len === 0) {
                        telemetry?.hostWrite(0);
                    }
                    const prevMaxLen = sink.maxLen;
                    if (len > 0) {
                        const view = checkedView(pointer, len, 'evb_host_sink_write', activeIo.memory)!;
                        let written = false;
                        try {
                            written = writeExactSync(sink.fd, view, at, telemetry);
                            if (extent && !written) {
                                throw new PdfPageOpsNativeError('io', 'Append sink write failed');
                            }
                        } finally {
                            telemetry?.hostWrite(written ? len : 0);
                            invalidateAliasedSourcesAfterSinkMutation(
                                activeIo,
                                activeOpenSources,
                                activeReadCache,
                                prevMaxLen,
                                at,
                                at + len,
                            );
                            persistentReadCache.invalidateByAlias(sink.dev, sink.ino, sink.path);
                        }
                        if (!written) {
                            return -1;
                        }
                        sink.maxLen = Math.max(sink.maxLen, at + len);
                    }
                    sink.writtenAny = true;
                    return 0;
                } catch (error) {
                    return latchExtentFailure(activeIo.sink?.extent, error);
                }
            },
            evb_host_sink_read(offset: number, pointer: number, len: number): number {
                // Post-write readback validation MUST always read real bytes directly
                // from the OS descriptor, never from any cached source blocks.
                const sink = activeIo?.sink;
                const extentSink = sink?.extent?.sink ?? null;
                if (sink?.extent && !isSafeHostRange(offset, len)) {
                    return latchExtentFailure(sink.extent, new PdfPageOpsNativeError('io', 'Invalid append sink read range'));
                }
                if (
                    !activeIo?.memory ||
                    !sink ||
                    (sink.fd === null && extentSink === null) ||
                    !Number.isFinite(offset) ||
                    offset < 0 ||
                    len < 0
                ) {
                    return -1;
                }
                let delivered = false;
                try {
                    if (len === 0) {
                        return 0;
                    }
                    const view = checkedView(pointer, len, 'evb_host_sink_read', activeIo.memory)!;
                    if (extentSink === null) {
                        delivered = readExactSync(sink.fd!, view, offset, telemetry);
                        if (sink.extent && !delivered) {
                            throw new PdfPageOpsNativeError('io', 'Append sink read ended early');
                        }
                    } else {
                        extentSink.readExact(view, offset);
                        delivered = true;
                    }
                    return delivered ? 0 : -1;
                } catch (error) {
                    return latchExtentFailure(sink.extent, error);
                } finally {
                    if (delivered) {
                        // The sink is its own descriptor, distinct from every source index.
                        telemetry?.hostReadRange(-1, offset, len);
                    } else {
                        telemetry?.hostRead(0);
                    }
                }
            },
            evb_host_random_fill(pointer: number, len: number): number {
                if (len === 0) {
                    return 0;
                }
                if (!Number.isInteger(len) || len < 0) {
                    return -1;
                }
                try {
                    const view = checkedView(pointer, len, 'evb_host_random_fill');
                    if (!view) {
                        return -1;
                    }
                    randomFillSync(view);
                    return 0;
                } catch {
                    return -1;
                }
            },
        },
    };

    const visibilitySessionIdentities = new Map<number, string>();
    const scanCleanupSessionIdentities = new Map<number, string>();
    const viewerSessions = new Map<string, number>();
    const tileSessions = new Map<string, {session: IPdfPageTileSession; module: WebAssembly.Module; memoryBytes: number}>();
    let totalTileSessionBytes = 0;
    let nextViewerSessionId = 1;
    let viewerSessionsSupported = true;
    let peakLinearMemoryBytes = 0;
    let requestPeakLinearBytes = 0;
    let generation = 0;

    function closeAllTileSessions() {
        for (const entry of tileSessions.values()) {
            try {
                entry.session.close();
            } catch {
                // Best-effort cleanup of cached tile session.
            }
        }
        tileSessions.clear();
        totalTileSessionBytes = 0;
    }

    function evictTileSession(key: string) {
        const entry = tileSessions.get(key);
        if (!entry) {
            return;
        }
        tileSessions.delete(key);
        totalTileSessionBytes = Math.max(0, totalTileSessionBytes - entry.memoryBytes);
        try {
            entry.session.close();
        } catch {
            // Best-effort cleanup of cached tile session.
        }
    }

    function evictTileSessionsForBudget(keepKey: string | null, incomingBytes: number) {
        while (
            tileSessions.size > 0 &&
            (tileSessions.size > TILE_SESSION_LRU_CAPACITY || totalTileSessionBytes + incomingBytes > TILE_SESSION_MAX_TOTAL_MEMORY_BYTES)
        ) {
            let victimKey: string | undefined;
            for (const candidateKey of tileSessions.keys()) {
                if (candidateKey !== keepKey) {
                    victimKey = candidateKey;
                    break;
                }
            }
            if (victimKey === undefined) {
                break;
            }
            evictTileSession(victimKey);
        }
    }

    function getOrOpenTileSession(key: string, tileModule: WebAssembly.Module, openSlice: () => Uint8Array): IPdfPageTileSession {
        const existing = tileSessions.get(key);
        if (existing !== undefined) {
            if (existing.module === tileModule && !existing.session.closed) {
                tileSessions.delete(key);
                tileSessions.set(key, existing);
                return existing.session;
            }
            evictTileSession(key);
        }
        const slice = openSlice();
        const session = openPdfPageTileSession(tileModule, slice);
        const memoryBytes = session.memory?.buffer.byteLength ?? 0;
        evictTileSessionsForBudget(null, memoryBytes);
        while (tileSessions.size >= TILE_SESSION_LRU_CAPACITY) {
            const oldestKey = tileSessions.keys().next().value;
            if (oldestKey === undefined) {
                break;
            }
            evictTileSession(oldestKey);
        }
        tileSessions.set(key, {session, module: tileModule, memoryBytes});
        totalTileSessionBytes += memoryBytes;
        return session;
    }

    function refreshTileSessionMemory(key: string) {
        const entry = tileSessions.get(key);
        if (!entry) {
            return;
        }
        const currentBytes = entry.session.memory?.buffer.byteLength ?? 0;
        totalTileSessionBytes = Math.max(0, totalTileSessionBytes - entry.memoryBytes) + currentBytes;
        entry.memoryBytes = currentBytes;
        evictTileSessionsForBudget(key, 0);
    }

    function closeEvictedViewerSession(sessionId: number) {
        if (tool === null) {
            return;
        }
        try {
            runInternal(
                encodeFileRequest({
                    operation: OPERATION_CODES.readViewerData,
                    sourceCount: 0,
                    afterPage: sessionId,
                    pages: [],
                    tail: textEncoder.encode('close'),
                }),
                null,
            );
        } catch {
            // Best-effort close on LRU eviction; ignore errors from older WASM or closed sessions.
        }
    }

    function runViewerSessionFileRequest(
        io: IHostIoContext,
        buildRequest: (afterPage: number) => Uint8Array,
        runOptions?: {maxOutputBytes?: number},
    ): Uint8Array<ArrayBuffer> {
        const source0 = io.sources[0];
        if (!viewerSessionsSupported || source0 === undefined || source0.fdIdentity === undefined || source0.chain !== undefined) {
            return runInternal(buildRequest(0), io, runOptions);
        }
        const sessionKey = `${source0.path}\0${source0.fdIdentity}`;
        let sessionId = viewerSessions.get(sessionKey);
        if (sessionId !== undefined) {
            viewerSessions.delete(sessionKey);
            viewerSessions.set(sessionKey, sessionId);
        } else {
            while (viewerSessions.size >= VIEWER_SESSION_LRU_CAPACITY) {
                const oldest = viewerSessions.entries().next().value as [string, number] | undefined;
                if (oldest === undefined) {
                    break;
                }
                viewerSessions.delete(oldest[0]);
                closeEvictedViewerSession(oldest[1]);
            }
            sessionId = nextViewerSessionId;
            nextViewerSessionId = nextViewerSessionId >= MAX_U32 ? 1 : nextViewerSessionId + 1;
            viewerSessions.set(sessionKey, sessionId);
        }
        try {
            return runInternal(buildRequest(sessionId), io, runOptions);
        } catch (error) {
            if (
                error instanceof PdfPageOpsNativeError &&
                tool !== null &&
                (error.code === 'invalid-request' || error.message.includes('A read takes one source'))
            ) {
                // Automatic fallback when running against a WASM binary without ViewerSourceSession support.
                viewerSessionsSupported = false;
                viewerSessions.clear();
                return runInternal(buildRequest(0), io, runOptions);
            }
            throw error;
        }
    }

    function recordLinearMemoryBytes() {
        const current = tool?.memory.buffer.byteLength ?? 0;
        if (current > peakLinearMemoryBytes) {
            peakLinearMemoryBytes = current;
        }
        requestPeakLinearBytes = Math.max(requestPeakLinearBytes, current);
    }

    function getTool() {
        if (tool === null) {
            telemetry?.begin('instantiateMs');
            try {
                tool = readExports(new WebAssembly.Instance(wasmModule, hostImports).exports);
            } finally {
                telemetry?.end('instantiateMs');
            }
            generation++;
        }
        recordLinearMemoryBytes();
        return tool;
    }

    let instanceInvalidated = false;

    function dispose() {
        instanceInvalidated ||= tool !== null;
        recordLinearMemoryBytes();
        tool = null;
        visibilitySessionIdentities.clear();
        scanCleanupSessionIdentities.clear();
        viewerSessions.clear();
        persistentReadCache.clear();
        closeAllTileSessions();
    }

    function getVisibilitySessionIdentity(sessionId: number) {
        return visibilitySessionIdentities.get(sessionId);
    }

    function setVisibilitySessionIdentity(sessionId: number, identity: string | null) {
        if (identity !== null) {
            visibilitySessionIdentities.set(sessionId, identity);
        } else {
            visibilitySessionIdentities.delete(sessionId);
        }
    }

    function getScanCleanupSessionIdentity(sessionId: number) {
        return scanCleanupSessionIdentities.get(sessionId);
    }

    function setScanCleanupSessionIdentity(sessionId: number, identity: string | null) {
        if (identity !== null) {
            scanCleanupSessionIdentities.set(sessionId, identity);
        } else {
            scanCleanupSessionIdentities.delete(sessionId);
        }
    }

    function retirementLimitBytes() {
        const hasSessions = visibilitySessionIdentities.size > 0 || scanCleanupSessionIdentities.size > 0;
        return hasSessions ? highWaterBytes * 2 : highWaterBytes;
    }

    function readRequestMemorySample(): IWasmLinearMemorySample {
        const retainedLinearBytes = tool?.memory.buffer.byteLength ?? 0;
        return {
            peakLinearBytes: Math.max(requestPeakLinearBytes, retainedLinearBytes),
            retainedLinearBytes,
            generation,
            scope: 'page-ops',
        };
    }

    function maybeRecycle() {
        if (!options.workerOwnsRetirement && (tool?.memory.buffer.byteLength ?? 0) > retirementLimitBytes()) {
            dispose();
        }
    }

    function runInternal(
        request: Uint8Array,
        io: IHostIoContext | null,
        runOptions: {wipeInput?: boolean; maxOutputBytes?: number} = {},
    ): Uint8Array<ArrayBuffer> {
        const wipeInput = runOptions.wipeInput === true;
        const outputLimit =
            runOptions.maxOutputBytes === undefined ? MAX_BUFFER_BYTES : Math.min(MAX_BUFFER_BYTES, Math.max(0, runOptions.maxOutputBytes));
        const byteLength = request.byteLength;
        if (byteLength === 0 || byteLength > MAX_BUFFER_BYTES) {
            throw new PdfPageOpsNativeError('too-large', 'evb-pdf-page-ops request exceeds the admission ceiling');
        }
        const active = getTool();
        const pointer = active.alloc(byteLength);
        if (pointer === 0) {
            dispose();
            throw new PdfPageOpsNativeError('too-large', 'evb-pdf-page-ops could not allocate request memory');
        }
        if (io) {
            io.memory = active.memory;
        }
        activeIo = io;
        activeOpenSources = new Set<number>();
        if (io) {
            for (let i = 0; i < io.sources.length; i += 1) {
                const source = io.sources[i];
                if (source?.fd !== null) {
                    activeOpenSources.add(i);
                }
                if (source?.chain) {
                    source.chain.counters = telemetry;
                }
            }
        }
        activeReadCache = io ? new HostSourceReadCache(readCacheBlockBytes, readCacheMaxBlocks, telemetry) : null;
        persistentReadCache.setTelemetry(telemetry);
        telemetry?.observeIo();
        let resultCode: number;
        try {
            getCheckedWasmMemoryView(active.memory, pointer, byteLength, 'evb-pdf-page-ops allocation').set(request);
            resultCode = active.run(pointer, byteLength);
        } catch (error) {
            const trapped = error instanceof WebAssembly.RuntimeError;
            if (trapped) {
                telemetry?.recordTrap(error);
            }
            dispose();
            throw new PdfPageOpsNativeError(trapped ? 'panic' : 'native-failure', error instanceof Error ? error.message : String(error));
        } finally {
            recordLinearMemoryBytes();
            activeReadCache?.clear();
            activeReadCache = null;
            persistentReadCache.setTelemetry(null);
            activeOpenSources.clear();
            activeIo = null;
        }

        let output: Uint8Array<ArrayBuffer> | null = null;
        let envelope: INativeErrorEnvelope | null = null;
        try {
            if (resultCode !== 0) {
                envelope = readErrorEnvelope(active, resultCode);
            } else {
                const outputLength = active.outputLen();
                if (outputLength === 0 || outputLength > outputLimit) {
                    envelope = {
                        code: outputLength > outputLimit ? 'too-large' : 'invalid-request',
                        message:
                            outputLength > outputLimit
                                ? `evb-pdf-page-ops response exceeded ${outputLimit} bytes`
                                : 'evb-pdf-page-ops returned an invalid output envelope',
                    };
                } else {
                    const slice = getCheckedWasmMemoryView(active.memory, active.outputPtr(), outputLength, 'evb-pdf-page-ops');
                    const copy = new Uint8Array(new ArrayBuffer(outputLength));
                    copy.set(slice);
                    output = copy;
                }
            }
        } finally {
            try {
                // Release retained guest LAST_OUTPUT buffer promptly once copied out.
                if (tool === active) {
                    active.clearOutput?.();
                }
                // A trap already disposed the instance above; only a live one still holds the copy.
                if (wipeInput && tool === active) {
                    getCheckedWasmMemoryView(active.memory, pointer, byteLength, 'evb-pdf-page-ops allocation').fill(0);
                }
                active.free(pointer, byteLength);
            } catch {
                dispose();
            }
        }

        if (envelope !== null) {
            if (envelope.code === 'panic') {
                dispose();
            }
            throw new PdfPageOpsNativeError(envelope.code, envelope.message);
        }
        return output!;
    }

    return {
        runFileRequest: (request, io, runOptions) => runInternal(request, io, runOptions),
        runRawRequest: (request) => runInternal(request, null),
        runViewerSessionFileRequest,
        getOrOpenTileSession,
        refreshTileSessionMemory,
        evictTileSession,
        getVisibilitySessionIdentity,
        setVisibilitySessionIdentity,
        getScanCleanupSessionIdentity,
        setScanCleanupSessionIdentity,
        maybeRecycle,
        dispose,
        memoryBytes: () => tool?.memory.buffer.byteLength ?? 0,
        peakMemoryBytes: () => Math.max(peakLinearMemoryBytes, tool?.memory.buffer.byteLength ?? 0),
        beginRequestMemorySample: () => {
            instanceInvalidated = false;
            requestPeakLinearBytes = tool?.memory.buffer.byteLength ?? 0;
        },
        attachRequestTelemetry: (collector) => {
            telemetry = collector;
        },
        readRequestMemorySample,
        readWorkerMemoryDisposition: () => {
            const memory = readRequestMemorySample();
            const limit = retirementLimitBytes();
            return {
                ...memory,
                retirementLimitBytes: limit,
                retireWorker: instanceInvalidated || memory.retainedLinearBytes > limit,
            };
        },
    };
}

function encodeFileRequest(options: {
    operation: number;
    sourceCount: number;
    afterPage?: number;
    pages?: readonly number[];
    tail?: Uint8Array;
}): Uint8Array {
    const pages = options.pages ?? [];
    const tail = options.tail ?? new Uint8Array(0);
    const totalBytes = FILE_REQUEST_HEADER.bytes + pages.length * U32_BYTES + tail.byteLength;
    const buffer = new Uint8Array(totalBytes);
    const view = new DataView(buffer.buffer);
    buffer.set(requestMagicBytes, FILE_REQUEST_HEADER.magic);
    view.setUint32(FILE_REQUEST_HEADER.version, REQUEST_VERSION_FILES, true);
    view.setUint32(FILE_REQUEST_HEADER.operation, options.operation, true);
    view.setUint32(FILE_REQUEST_HEADER.sourceCount, options.sourceCount, true);
    view.setUint32(FILE_REQUEST_HEADER.afterPage, options.afterPage ?? 0, true);
    view.setUint32(FILE_REQUEST_HEADER.pageCount, pages.length, true);
    let offset = FILE_REQUEST_HEADER.bytes;
    for (const page of pages) {
        view.setUint32(offset, page, true);
        offset += U32_BYTES;
    }
    if (tail.byteLength > 0) {
        buffer.set(tail, offset);
    }
    return buffer;
}

function encodeStandardRequest(options: {operation: number; insertionData?: Uint8Array}): Uint8Array {
    const insertionData = options.insertionData ?? new Uint8Array(0);
    const buffer = new Uint8Array(REQUEST_HEADER.bytes + insertionData.byteLength);
    const view = new DataView(buffer.buffer);
    buffer.set(requestMagicBytes, REQUEST_HEADER.magic);
    view.setUint32(REQUEST_HEADER.version, REQUEST_VERSION, true);
    view.setUint32(REQUEST_HEADER.operation, options.operation, true);
    view.setUint32(REQUEST_HEADER.insertionDataLength, insertionData.byteLength, true);
    if (insertionData.byteLength > 0) {
        buffer.set(insertionData, REQUEST_HEADER.bytes);
    }
    return buffer;
}

/** The JSON bytes of a guest response, still undecoded so callers can cap them first. */
function readJsonResponseBytes(bytes: Uint8Array): Uint8Array {
    if (bytes.byteLength < BYTES_HEADER.bytes) {
        throw new PdfPageOpsNativeError('invalid-request', 'evb-pdf-page-ops returned a truncated JSON response');
    }
    const view = new DataView(bytes.buffer, bytes.byteOffset, bytes.byteLength);
    const kind = view.getUint32(BYTES_HEADER.kind, true);
    const dataLength = view.getUint32(BYTES_HEADER.dataLength, true);
    if (kind !== RESPONSE_JSON || BYTES_HEADER.bytes + dataLength !== bytes.byteLength) {
        throw new PdfPageOpsNativeError('invalid-request', 'evb-pdf-page-ops returned an unexpected response kind');
    }
    return bytes.subarray(BYTES_HEADER.bytes, BYTES_HEADER.bytes + dataLength);
}

function decodeWrittenResponse(bytes: Uint8Array): {
    pageCount: number;
    length: number;
    trailing: Uint8Array;
} {
    if (bytes.byteLength < WRITTEN_HEADER.bytes) {
        throw new PdfPageOpsNativeError('invalid-request', 'evb-pdf-page-ops returned a truncated written response');
    }
    const view = new DataView(bytes.buffer, bytes.byteOffset, bytes.byteLength);
    const kind = view.getUint32(WRITTEN_HEADER.kind, true);
    if (kind !== RESPONSE_WRITTEN) {
        throw new PdfPageOpsNativeError('invalid-request', 'evb-pdf-page-ops returned an unexpected written response kind');
    }
    return {
        pageCount: view.getUint32(WRITTEN_HEADER.pageCount, true),
        length: view.getFloat64(WRITTEN_HEADER.length, true),
        trailing: bytes.subarray(WRITTEN_HEADER.bytes),
    };
}

function decodeTextBoxAppearanceResponse(bytes: Uint8Array): {
    pdfBytes: Uint8Array;
    metadataBytes: Uint8Array;
} {
    if (bytes.byteLength < TEXT_BOX_APPEARANCE_HEADER.bytes) {
        throw new PdfPageOpsNativeError('invalid-request', 'evb-pdf-page-ops returned a truncated text-box appearance response');
    }
    const view = new DataView(bytes.buffer, bytes.byteOffset, bytes.byteLength);
    const kind = view.getUint32(TEXT_BOX_APPEARANCE_HEADER.kind, true);
    const dataLength = view.getUint32(TEXT_BOX_APPEARANCE_HEADER.dataLength, true);
    const metadataLength = view.getUint32(TEXT_BOX_APPEARANCE_HEADER.metadataLength, true);
    if (kind !== RESPONSE_TEXT_BOX_APPEARANCE || TEXT_BOX_APPEARANCE_HEADER.bytes + dataLength + metadataLength !== bytes.byteLength) {
        throw new PdfPageOpsNativeError('invalid-request', 'evb-pdf-page-ops returned an invalid text-box appearance envelope');
    }
    const pdfStart = TEXT_BOX_APPEARANCE_HEADER.bytes;
    const metadataStart = pdfStart + dataLength;
    return {
        pdfBytes: bytes.subarray(pdfStart, metadataStart),
        metadataBytes: bytes.subarray(metadataStart, metadataStart + metadataLength),
    };
}

export function readBoundedSidecarBytes(filePath: string, label: string, maxBytes = MAX_SIDECAR_BYTES): Uint8Array {
    let fd: number;
    try {
        fd = openSync(filePath, 'r');
    } catch (error) {
        throw new PdfPageOpsNativeError(
            'invalid-request',
            `Failed to read ${label}: ${error instanceof Error ? error.message : String(error)}`,
        );
    }
    try {
        const st = fstatSync(fd);
        if (!st.isFile()) {
            throw new PdfPageOpsNativeError('invalid-request', `${label} is not a regular file`);
        }
        if (st.size > maxBytes) {
            throw new PdfPageOpsNativeError('too-large', `${label} exceeds the byte admission ceiling`);
        }
        const expected = st.size;
        const output = new Uint8Array(expected);
        let offset = 0;
        while (offset < expected) {
            const read = readSync(fd, output, offset, expected - offset, offset);
            if (read <= 0) {
                return output.subarray(0, offset);
            }
            offset += read;
        }
        // Guard against concurrent growth beyond maxBytes.
        const probe = new Uint8Array(1);
        const extra = readSync(fd, probe, 0, 1, offset);
        if (extra > 0 && offset >= maxBytes) {
            throw new PdfPageOpsNativeError('too-large', `${label} exceeds the byte admission ceiling`);
        }
        if (extra > 0) {
            const chunks: Uint8Array[] = [output, probe];
            let total = offset + 1;
            const scratch = new Uint8Array(64 * 1024);
            while (true) {
                const want = Math.min(scratch.byteLength, maxBytes - total + 1);
                const read = readSync(fd, scratch, 0, want, total);
                if (read <= 0) {
                    break;
                }
                total += read;
                if (total > maxBytes) {
                    throw new PdfPageOpsNativeError('too-large', `${label} exceeds the byte admission ceiling`);
                }
                chunks.push(scratch.slice(0, read));
            }
            const combined = new Uint8Array(total);
            let cursor = 0;
            for (const chunk of chunks) {
                combined.set(chunk, cursor);
                cursor += chunk.byteLength;
            }
            return combined;
        }
        return output;
    } finally {
        try {
            closeSync(fd);
        } catch {
            // Ignore close error on read-only sidecar.
        }
    }
}

function assertNotSymlinkTarget(filePath: string, label: string) {
    try {
        const st = lstatSync(filePath);
        if (st.isSymbolicLink()) {
            throw new PdfPageOpsNativeError('invalid-request', `${label} must not be a symlink: ${filePath}`);
        }
    } catch (error) {
        if (error instanceof PdfPageOpsNativeError) {
            throw error;
        }
        if ((error as NodeJS.ErrnoException | undefined)?.code !== 'ENOENT') {
            throw error;
        }
    }
}

function assertValidTupleOutputTarget(filePath: string, label: string) {
    try {
        const st = lstatSync(filePath);
        if (st.isSymbolicLink()) {
            throw new PdfPageOpsNativeError('invalid-request', `${label} must not be a symlink: ${filePath}`);
        }
        if (st.isDirectory()) {
            throw new PdfPageOpsNativeError('invalid-request', `EISDIR: ${label} must not be a directory: ${filePath}`);
        }
    } catch (error) {
        if (error instanceof PdfPageOpsNativeError) {
            throw error;
        }
        if ((error as NodeJS.ErrnoException | undefined)?.code !== 'ENOENT') {
            throw error;
        }
    }
}

function withHostFiles<T>(
    options: {
        sourcePaths: readonly string[];
        outputPath?: string;
        stagedOutputPath?: string;
        inPlace?: boolean;
        exclusive?: boolean;
        keepPartialOutput?: boolean;
        rejectSymlinkOutput?: boolean;
        lazyAppendBase?: boolean;
        forbidOutputAliasingInput?: boolean;
        verifyWitness?: boolean;
        maxSinkBytes?: number;
        skipFsync?: boolean;
        /** Source 0 is this witnessed chain (its base is `sourcePaths[0]`) and the sink follows the pilot `state`. */
        appendExtents?: {input: IAppendExtentManifest; state: IHostExtentState};
    },
    work: (io: IHostIoContext) => {
        result: T;
        commitOutput: boolean;
    },
): T {
    const sources: IHostSourceEntry[] = [];
    const extraOpenOrder: number[] = [];
    let sink: IHostSinkState | null = null;
    let committed = false;
    try {
        if (options.rejectSymlinkOutput && options.outputPath !== undefined) {
            assertNotSymlinkTarget(options.outputPath, 'Output path');
        }
        if (options.forbidOutputAliasingInput && options.outputPath !== undefined && options.sourcePaths[0]) {
            if (sameFileSync(options.sourcePaths[0], options.outputPath)) {
                throw new PdfPageOpsNativeError('invalid-request', 'Output path must not overwrite the input PDF');
            }
        }
        const source0Path = options.sourcePaths[0];
        const source0Witness = options.verifyWitness && source0Path ? captureFileWitness(source0Path) : null;
        const outputWitness =
            options.verifyWitness &&
            options.outputPath !== undefined &&
            !options.inPlace &&
            (!source0Path || !sameFileSync(source0Path, options.outputPath))
                ? captureFileWitness(options.outputPath)
                : null;

        for (let i = 0; i < options.sourcePaths.length; i += 1) {
            const sourcePath = options.sourcePaths[i]!;
            if (i === 0 && options.appendExtents !== undefined) {
                const chain = openAppendExtentChain(options.appendExtents.input);
                const base = options.appendExtents.input.segments[0]!.witness;
                sources.push({
                    fd: chain.baseFd,
                    len: chain.length,
                    dev: BigInt(base.dev),
                    ino: BigInt(base.ino),
                    path: sourcePath,
                    chain,
                });
            } else if (i === 0) {
                let fd: number;
                try {
                    fd = openSync(sourcePath, 'r');
                } catch (error) {
                    throw new PdfPageOpsNativeError(
                        'io',
                        `Failed to open PDF source "${sourcePath}": ${error instanceof Error ? error.message : String(error)}`,
                    );
                }
                try {
                    const st = fstatSync(fd, {bigint: true});
                    if (!st.isFile()) {
                        throw new PdfPageOpsNativeError('invalid-request', `PDF source is not a regular file: ${sourcePath}`);
                    }
                    sources.push({
                        fd,
                        len: Number(st.size),
                        fdIdentity: `${st.dev}:${st.ino}:${st.size}:${st.mtimeNs}:${st.ctimeNs}`,
                        dev: st.dev,
                        ino: st.ino,
                        path: sourcePath,
                    });
                } catch (error) {
                    if (!sources.some((entry) => entry.fd === fd)) {
                        try {
                            closeSync(fd);
                        } catch {
                            // Ignore close error on failed stat.
                        }
                    }
                    throw error;
                }
            } else {
                // Extra sources (e.g. hundreds of OCR page PDFs or placed image
                // sidecars) open lazily through the bounded LRU cache so FD usage
                // stays O(1) regardless of page count.
                sources.push({
                    fd: null,
                    len: null,
                    path: sourcePath,
                });
            }
        }

        if (options.outputPath !== undefined) {
            const inPlace = options.inPlace === true;
            const targetPath = inPlace ? options.outputPath : (options.stagedOutputPath ?? createTempSiblingPath(options.outputPath));
            const source0Len = sources[0]?.len ?? 0;
            sink = {
                fd: inPlace ? openSync(targetPath, 'r+') : null,
                path: targetPath,
                openGeneration: inPlace ? 1 : 0,
                mutationGeneration: 0,
                inPlace,
                exclusive: options.exclusive === true || options.appendExtents !== undefined,
                createdBySink: false,
                originalLen: inPlace ? source0Len : 0,
                baseSourceLen: options.lazyAppendBase ? source0Len : 0,
                baseCopied: inPlace,
                writtenAny: false,
                maxLen: inPlace ? source0Len : 0,
                maxBytes: options.maxSinkBytes,
                limitExceeded: false,
                extent: options.appendExtents?.state,
            };
            if (sink.fd !== null) {
                ensureFdIdentitySync(sink);
            }
        }

        const io: IHostIoContext = {
            sources,
            extraOpenOrder,
            sink,
            memory: null,
        };
        const {result, commitOutput} = work(io);
        if (sink?.limitExceeded) {
            throw new PdfPageOpsNativeError('too-large', `evb-pdf-page-ops sink output exceeded ${sink.maxBytes} bytes`);
        }
        const extent = sink?.extent;
        if (extent?.fault) {
            throw extent.fault.error;
        }
        if (extent?.replay) {
            throw extent.replay;
        }

        if (sink && sink.fd !== null) {
            if (commitOutput && sink.writtenAny) {
                if (!options.skipFsync) {
                    fsyncSync(sink.fd);
                }
            } else if (sink.inPlace) {
                ftruncateSync(sink.fd, sink.originalLen);
            }
            closeSync(sink.fd);
            sink.fd = null;
        }

        const extentSink = extent?.sink ?? null;
        if (extentSink !== null) {
            if (commitOutput && sink!.writtenAny) {
                extent!.sealed = extentSink.seal();
            } else {
                extentSink.discard();
            }
        }
        sources[0]?.chain?.assertUnchanged();

        // Close all open source descriptors BEFORE renaming so Windows permits
        // replacing an output path that aliases one of the inputs.
        for (const entry of sources.splice(0)) {
            closeHostSource(entry);
        }
        extraOpenOrder.length = 0;

        if (extentSink !== null) {
            committed = extent!.sealed !== null;
        } else if (sink && !sink.inPlace) {
            if (commitOutput && sink.writtenAny && options.outputPath !== undefined) {
                if (source0Witness && source0Path) {
                    assertFileWitnessUnchanged(source0Path, source0Witness, 'Input PDF');
                }
                if (options.keepPartialOutput) {
                    committed = true;
                } else {
                    if (outputWitness) {
                        assertFileWitnessUnchanged(options.outputPath, outputWitness, 'Output PDF');
                    }
                    renameWithRetrySync(sink.path, options.outputPath);
                    committed = true;
                }
            } else if (sink.createdBySink) {
                unlinkBestEffortSync(sink.path);
            }
        } else {
            if (!sink && source0Witness && source0Path) {
                assertFileWitnessUnchanged(source0Path, source0Witness, 'Input PDF');
            }
            committed = true;
        }
        return result;
    } catch (error) {
        if (sink && sink.fd !== null) {
            if (sink.inPlace) {
                try {
                    ftruncateSync(sink.fd, sink.originalLen);
                } catch {
                    // Best-effort rollback of in-place append.
                }
            }
            try {
                closeSync(sink.fd);
            } catch {
                // Ignore close error during rollback.
            }
            sink.fd = null;
        }
        for (const entry of sources.splice(0)) {
            try {
                closeHostSource(entry);
            } catch {
                // Ignore close error during rollback.
            }
        }
        extraOpenOrder.length = 0;
        if (sink && !sink.inPlace && !committed && sink.createdBySink) {
            unlinkBestEffortSync(sink.path);
        }
        if (sink?.limitExceeded && !(error instanceof PdfPageOpsNativeError && error.code === 'panic')) {
            throw new PdfPageOpsNativeError('too-large', `evb-pdf-page-ops sink output exceeded ${sink.maxBytes} bytes`);
        }
        const extent = sink?.extent;
        if (extent) {
            extent.sealed = null;
            // A failed removal replaces the outcome, so an unproven cleanup never replays.
            extent.sink?.discard();
            if (extent.fault) {
                throw extent.fault.error;
            }
            if (extent.replay && !(error instanceof PdfPageOpsNativeError && error.code === 'panic')) {
                // A replay must never start against changed bytes.
                const witnessed = openAppendExtentChain(options.appendExtents!.input);
                witnessed.close();
                throw extent.replay;
            }
        }
        throw error;
    }
}

function closeHostSource(entry: IHostSourceEntry) {
    if (entry.chain) {
        entry.chain.close();
    } else if (entry.fd !== null) {
        closeSync(entry.fd);
    }
}

function invalidRequest(message: string): never {
    throw new PdfPageOpsNativeError('invalid-request', message);
}

function checkU32(value: number, label: string, minimum: 0 | 1): number {
    if (!Number.isSafeInteger(value) || value < minimum || value > MAX_U32) {
        invalidRequest(`${label} must be ${minimum === 0 ? 'a non-negative' : 'a positive'} 32-bit integer`);
    }
    return value;
}

/**
 * A 1-based page selection in caller order, duplicates kept, bounded by the
 * collection or path-selection ceiling.
 */
function checkPages(pages: readonly number[] | undefined, maxItems: number, required: boolean): number[] {
    const selected = pages ?? [];
    if (selected.length > maxItems) {
        throw new PdfPageOpsNativeError('too-large', `Page selection exceeds the ${maxItems}-item admission ceiling`);
    }
    if (required && selected.length === 0) {
        invalidRequest('At least one page must be selected');
    }
    return selected.map((page) => checkU32(page, 'Page number', 1));
}

function checkSessionId(sessionId: number | undefined): number | undefined {
    return sessionId === undefined ? undefined : checkU32(sessionId, 'Session ID', 1);
}

function encodeJsonTail(value: unknown): Uint8Array {
    return textEncoder.encode(JSON.stringify(value));
}

const utf8FatalDecoder = new TextDecoder('utf-8', {fatal: true});

/** Decodes guest JSON once, after checking its byte length against the caller's cap. */
function parseGuestJson(bytes: Uint8Array, host: IDesktopPageOpsHostOptions, label: string): unknown {
    const maxResponseBytes = host.maxResponseBytes ?? MAX_SIDECAR_BYTES;
    if (bytes.byteLength > maxResponseBytes) {
        throw new PdfPageOpsNativeError('too-large', `evb-pdf-page-ops ${label} response exceeded ${maxResponseBytes} bytes`);
    }
    try {
        return JSON.parse(utf8FatalDecoder.decode(bytes)) as unknown;
    } catch (error) {
        throw new PdfPageOpsNativeError(
            'invalid-request',
            `evb-pdf-page-ops returned an invalid ${label} response: ${error instanceof Error ? error.message : String(error)}`,
        );
    }
}

function decodeGuestOutput<TSchema extends v.GenericSchema>(schema: TSchema, value: unknown, label: string): v.InferOutput<TSchema> {
    const result = v.safeParse(schema, value, {abortEarly: true});
    if (!result.success) {
        throw new PdfPageOpsNativeError('invalid-request', `evb-pdf-page-ops returned an invalid ${label} report`);
    }
    return result.output;
}

function decodeGuestRecord(value: unknown, label: string): Readonly<Record<string, unknown>> {
    if (!isRecord(value)) {
        throw new PdfPageOpsNativeError('invalid-request', `evb-pdf-page-ops returned a non-object ${label} report`);
    }
    return value;
}

function runJsonRequest(
    runner: IPdfPageOpsWasmRunner,
    request: Uint8Array,
    io: IHostIoContext,
    host: IDesktopPageOpsHostOptions,
    label: string,
) {
    return parseGuestJson(readJsonResponseBytes(runner.runFileRequest(request, io)), host, label);
}

function resolveBoundedJsonMaxBytes(host: IDesktopPageOpsHostOptions, ceilingBytes: number): number {
    if (host.maxResponseBytes === undefined) {
        return ceilingBytes;
    }
    if (!Number.isSafeInteger(host.maxResponseBytes) || host.maxResponseBytes < 0) {
        invalidRequest('maxResponseBytes must be a non-negative safe integer');
    }
    return Math.min(ceilingBytes, host.maxResponseBytes);
}

const strictUtf8Decoder = new TextDecoder('utf-8', {fatal: true});

function readBoundedJsonResponseBytes(rawResponse: Uint8Array, maxJsonBytes: number, label: string): Uint8Array {
    const maxOutputBytes = maxJsonBytes + BYTES_HEADER.bytes;
    if (rawResponse.byteLength > maxOutputBytes) {
        throw new PdfPageOpsNativeError('too-large', `evb-pdf-page-ops ${label} response exceeded ${maxOutputBytes} bytes`);
    }
    const jsonBytes = readJsonResponseBytes(rawResponse);
    if (jsonBytes.byteLength > maxJsonBytes) {
        throw new PdfPageOpsNativeError('too-large', `evb-pdf-page-ops ${label} response exceeded ${maxJsonBytes} bytes`);
    }
    return jsonBytes;
}

function decodeBoundedUtf8JsonText(jsonBytes: Uint8Array, label: string): string {
    try {
        return strictUtf8Decoder.decode(jsonBytes);
    } catch {
        throw new PdfPageOpsNativeError('invalid-request', `evb-pdf-page-ops returned invalid UTF-8 JSON for ${label}`);
    }
}

const DECRYPT_OUTCOME_SCHEMA = v.variant('outcome', [
    v.object({
        format: v.literal(PDF_DECRYPT_OUTCOME_FORMAT),
        schemaVersion: v.literal(PDF_DECRYPT_OUTCOME_SCHEMA_VERSION),
        outcome: v.literal('opened'),
        wasEncrypted: v.literal(false),
        revision: v.null(),
    }),
    v.object({
        format: v.literal(PDF_DECRYPT_OUTCOME_FORMAT),
        schemaVersion: v.literal(PDF_DECRYPT_OUTCOME_SCHEMA_VERSION),
        outcome: v.literal('rewritten'),
        wasEncrypted: v.literal(true),
        revision: v.nullable(v.pipe(v.number(), v.safeInteger(), v.minValue(1))),
    }),
]);

const EMPTY_PRINT_LAYOUT_REPORT = {omittedAnnotationCount: 0, warnings: []};
const TEXT_BOX_APPEARANCE_METADATA_MAX_BYTES = 1024 * 1024;
const PDF_PAGE_DISPLAY_LIST_RESPONSE_SCHEMA = v.nullable(PDF_PAGE_DISPLAY_LIST_SCHEMA);

/**
 * Projects a placed-image byte path to an out-of-band host source so raw
 * bytes bypass base64 inflation and the 256 MiB JSON ceiling; Rust checks
 * per-image and aggregate limits before reading.
 */
function buildSaveMutationsPayloadBytes(
    mutations: TDesktopPageOpsMutations,
    modifiedAt: string,
    firstImageSourceIndex: number,
): {
    payloadBytes: Uint8Array;
    placedImageSources: string[];
} {
    if (!isRecord(mutations)) {
        invalidRequest('Native mutations payload must be an object');
    }
    const placedImageSources: string[] = [];
    const placedImages = mutations.placedImages?.map((image) => {
        if ('bytesPath' in image && typeof image.bytesPath === 'string' && image.bytesPath.length > 0 && image.bytesBase64 === undefined) {
            const {bytesPath, ...rest} = image;
            const bytesSourceIndex = firstImageSourceIndex + placedImageSources.length;
            placedImageSources.push(bytesPath);
            return {...rest, bytesSourceIndex};
        }
        return image;
    });
    return {
        payloadBytes: encodeJsonTail({
            ...mutations,
            ...(placedImages === undefined ? {} : {placedImages}),
            modifiedAt,
        }),
        placedImageSources,
    };
}

const EMPTY_HOST_IO = (): IHostIoContext => ({sources: [], extraOpenOrder: [], sink: null, memory: null});

type TRunnerSessionKind = 'scanCleanup' | 'visibility';

function closeRunnerSession(runner: IPdfPageOpsWasmRunner, kind: TRunnerSessionKind, id: number) {
    return runner.runFileRequest(
        encodeFileRequest({
            operation: kind === 'scanCleanup' ? OPERATION_CODES.inspectScanCleanupPdfFile : OPERATION_CODES.ocrTextVisibility,
            sourceCount: 0,
            afterPage: id,
            tail: textEncoder.encode('close'),
        }),
        EMPTY_HOST_IO(),
    );
}

function getRunnerSessionIdentity(runner: IPdfPageOpsWasmRunner, kind: TRunnerSessionKind, id: number): string | undefined {
    return kind === 'scanCleanup' ? runner.getScanCleanupSessionIdentity?.(id) : runner.getVisibilitySessionIdentity?.(id);
}

function setRunnerSessionIdentity(runner: IPdfPageOpsWasmRunner, kind: TRunnerSessionKind, id: number, identity: string | null): void {
    if (kind === 'scanCleanup') {
        runner.setScanCleanupSessionIdentity?.(id, identity);
    } else {
        runner.setVisibilitySessionIdentity?.(id, identity);
    }
}

function evictRunnerSession(runner: IPdfPageOpsWasmRunner, kind: TRunnerSessionKind, id: number): void {
    try {
        closeRunnerSession(runner, kind, id);
    } catch {
        runner.dispose();
    } finally {
        setRunnerSessionIdentity(runner, kind, id, null);
    }
}

function runWithRunnerSession<T>(
    runner: IPdfPageOpsWasmRunner,
    kind: TRunnerSessionKind,
    sessionId: number | undefined,
    fdIdentity: string | null,
    execute: () => T,
): T {
    if (sessionId !== undefined) {
        const cachedIdentity = getRunnerSessionIdentity(runner, kind, sessionId);
        if (cachedIdentity !== undefined && cachedIdentity !== fdIdentity) {
            evictRunnerSession(runner, kind, sessionId);
        }
    }
    try {
        const result = execute();
        if (sessionId !== undefined) {
            setRunnerSessionIdentity(runner, kind, sessionId, fdIdentity);
        }
        return result;
    } catch (error) {
        if (sessionId !== undefined) {
            evictRunnerSession(runner, kind, sessionId);
        }
        throw error;
    }
}

/**
 * Projects page attachments named by path to deduplicated source indices,
 * in first-use order after the input PDF.
 */
function projectIndexedSources<TPage extends object, TField extends keyof TPage>(
    pages: readonly TPage[],
    pagePathField: TField,
): {
    extraSources: string[];
    pages: Array<Omit<TPage, TField> & Record<TField, number>>;
} {
    const extraSources: string[] = [];
    const pathToIndex = new Map<string, number>();
    const projected = pages.map((page) => {
        const filePath = page[pagePathField];
        if (typeof filePath !== 'string') {
            invalidRequest(`Page attachment ${String(pagePathField)} must be a path`);
        }
        let index = pathToIndex.get(filePath);
        if (index === undefined) {
            index = extraSources.length;
            pathToIndex.set(filePath, index);
            extraSources.push(filePath);
        }
        return {...page, [pagePathField]: index} as Omit<TPage, TField> & Record<TField, number>;
    });
    return {extraSources, pages: projected};
}

type TAnyDesktopPageOpsReply = IDesktopPageOpsReplyMap[TDesktopPageOpsKind];

function runPageStructureEdit(
    runner: IPdfPageOpsWasmRunner,
    request: TDesktopPageOpsRequest<'deletePages' | 'extractPages' | 'reorderPages' | 'insertPages' | 'mergePages'>,
    host: IDesktopPageOpsHostOptions,
): TAnyDesktopPageOpsReply {
    const pages =
        request.kind === 'deletePages' || request.kind === 'extractPages' || request.kind === 'reorderPages'
            ? checkPages(request.pages, MAX_PATH_INPUT_PDF_PAGES, true)
            : [];
    const afterPage = request.kind === 'insertPages' ? checkU32(request.afterPage, 'Insert position', 0) : 0;
    const sourcePaths = [
        request.inputPath,
        ...(request.kind === 'insertPages' || request.kind === 'mergePages' ? request.sourcePaths : []),
    ];
    withHostFiles(
        {
            sourcePaths,
            outputPath: request.outputPath,
            ...(host.stagedOutputPath === undefined ? {} : {stagedOutputPath: host.stagedOutputPath}),
        },
        (io) => {
            decodeWrittenResponse(
                runner.runFileRequest(
                    encodeFileRequest({operation: OPERATION_CODES[request.kind], sourceCount: sourcePaths.length, afterPage, pages}),
                    io,
                ),
            );
            // Verify the staged output immediately on the same WASM instance.
            decodeWrittenResponse(runner.runFileRequest(encodeFileRequest({operation: OPERATION_CODES.verifyWritten, sourceCount: 0}), io));
            return {result: undefined, commitOutput: true};
        },
    );
    return {written: true};
}

function runWrittenSidecar(
    runner: IPdfPageOpsWasmRunner,
    request: TDesktopPageOpsRequest<'pageSizes' | 'annotationNameIndex' | 'embeddedShapeIndex'>,
    host: IDesktopPageOpsHostOptions,
): TAnyDesktopPageOpsReply {
    const operation =
        request.kind === 'pageSizes'
            ? OPERATION_CODES.readPageSizesSidecar
            : request.kind === 'annotationNameIndex'
              ? OPERATION_CODES.annotationNameIndex
              : OPERATION_CODES.embeddedShapeIndex;
    const afterPage = request.kind === 'pageSizes' && request.metadataOnly === true ? 1 : 0;
    withHostFiles(
        {
            sourcePaths: [request.inputPath],
            outputPath: request.outputPath,
            ...(host.stagedOutputPath === undefined ? {} : {stagedOutputPath: host.stagedOutputPath}),
            forbidOutputAliasingInput: true,
        },
        (io) => {
            decodeWrittenResponse(runner.runFileRequest(encodeFileRequest({operation, sourceCount: 1, afterPage}), io));
            return {result: undefined, commitOutput: true};
        },
    );
    return {written: true};
}

/**
 * Runs one Scan Cleanup raster or decoded-layer extraction into an exclusive
 * staged file. A kept partial reports its path; otherwise the staged file is
 * renamed over `outputPath` after the source witness.
 */
function runScanCleanupRasterWrite(
    runner: IPdfPageOpsWasmRunner,
    request: TDesktopPageOpsRequest<'renderScanCleanupRaster' | 'extractMrcDecoded'>,
    host: IDesktopPageOpsHostOptions,
): TAnyDesktopPageOpsReply {
    const label = request.kind === 'renderScanCleanupRaster' ? 'render-scan-cleanup-raster' : 'extract-mrc-decoded';
    if (sameFileSync(request.inputPath, request.outputPath)) {
        invalidRequest(`${label} requires a distinct output path`);
    }
    const sessionId = checkSessionId(request.sessionId);
    const keepPartials = request.keepPartials === true;
    const tail = encodeJsonTail(request.instructions);
    return withHostFiles(
        {
            sourcePaths: [request.inputPath],
            outputPath: request.outputPath,
            ...(host.stagedOutputPath === undefined ? {} : {stagedOutputPath: host.stagedOutputPath}),
            forbidOutputAliasingInput: true,
            verifyWitness: true,
            exclusive: true,
            keepPartialOutput: keepPartials,
            rejectSymlinkOutput: true,
        },
        (io) => {
            const fdIdentity = io.sources[0]?.fdIdentity ?? null;
            const guestRequest = encodeFileRequest({
                operation:
                    request.kind === 'renderScanCleanupRaster'
                        ? OPERATION_CODES.renderScanCleanupRasterFile
                        : OPERATION_CODES.extractMrcDecodedFile,
                sourceCount: 1,
                ...(sessionId === undefined ? {} : {afterPage: sessionId}),
                tail,
            });
            const written = runWithRunnerSession(runner, 'scanCleanup', sessionId, fdIdentity, () =>
                decodeWrittenResponse(runner.runFileRequest(guestRequest, io)),
            );
            const committed = written.length > 0 && io.sink?.writtenAny === true;
            const report = decodeGuestRecord(parseGuestJson(written.trailing, host, label), label);
            return {
                result: {
                    written: committed,
                    report,
                    ...(committed && keepPartials && io.sink ? {partialPath: io.sink.path} : {}),
                },
                commitOutput: committed,
            };
        },
    );
}

/**
 * Extracts all three decoded MRC layers (`selectionMask`, `foreground`,
 * `background`) into private exclusive 0o600 partial files and returns
 * verified partial receipts. Publishing the tuple over the caller's
 * destinations is the caller's job: nothing here renames or overwrites them.
 */
function runExtractMrcDecodedTuple(
    runner: IPdfPageOpsWasmRunner,
    request: TDesktopPageOpsRequest<'extractMrcDecodedTuple'>,
    host: IDesktopPageOpsHostOptions,
): TAnyDesktopPageOpsReply {
    const {backgroundOutputPath: bgOut, foregroundOutputPath: fgOut, selectionMaskOutputPath: maskOut} = request;
    for (const target of [bgOut, fgOut, maskOut]) {
        assertValidTupleOutputTarget(target, 'MRC output path');
        if (sameFileSync(request.inputPath, target)) {
            invalidRequest('MRC output path must not overwrite the input PDF');
        }
    }
    if (sameFileSync(bgOut, fgOut) || sameFileSync(bgOut, maskOut) || sameFileSync(fgOut, maskOut)) {
        invalidRequest('MRC tuple outputs must be three distinct paths');
    }
    const pageNumber = checkU32(request.pageNumber, 'extract-mrc-decoded page number', 1);
    const backgroundFormat = request.backgroundFormat ?? 'png';
    const {maxPixels, maxMemoryBytes} = request.instructions ?? {};
    const sessionId = checkSessionId(request.sessionId);
    const [stagedBg, stagedFg, stagedMask] = host.stagedOutputPaths ?? [
        createTempSiblingPath(bgOut),
        createTempSiblingPath(fgOut),
        createTempSiblingPath(maskOut),
    ];
    const sourceWitness = captureFileWitness(request.inputPath);
    // Reuse a pinned session across the three layer calls so xref and I1 parse once.
    const ephemeralSessionId = sessionId ?? 0x7fff_fffe;
    const ownsSession = sessionId === undefined;
    const receipts: Partial<Record<'selectionMask' | 'foreground' | 'background', Readonly<Record<string, unknown>>>> = {};
    const createdPartials: string[] = [];
    try {
        const layerPlan = [
            {layer: 'selectionMask', targetPath: maskOut, partialPath: stagedMask},
            {layer: 'foreground', targetPath: fgOut, partialPath: stagedFg},
            {layer: 'background', targetPath: bgOut, partialPath: stagedBg},
        ] as const;
        for (const item of layerPlan) {
            const tail = encodeJsonTail({
                pageNumber,
                layer: item.layer,
                backgroundFormat,
                ...(maxPixels === undefined ? {} : {maxPixels}),
                ...(maxMemoryBytes === undefined ? {} : {maxMemoryBytes}),
            });
            let layerCreatedPartial = false;
            const outcome = withHostFiles(
                {
                    sourcePaths: [request.inputPath],
                    outputPath: item.targetPath,
                    stagedOutputPath: item.partialPath,
                    forbidOutputAliasingInput: true,
                    verifyWitness: true,
                    exclusive: true,
                    keepPartialOutput: true,
                    rejectSymlinkOutput: true,
                },
                (io) => {
                    const fdIdentity = io.sources[0]?.fdIdentity ?? null;
                    const guestRequest = encodeFileRequest({
                        operation: OPERATION_CODES.extractMrcDecodedFile,
                        sourceCount: 1,
                        afterPage: ephemeralSessionId,
                        tail,
                    });
                    const written = runWithRunnerSession(runner, 'scanCleanup', ephemeralSessionId, fdIdentity, () =>
                        decodeWrittenResponse(runner.runFileRequest(guestRequest, io)),
                    );
                    const ok = written.length > 0 && io.sink?.writtenAny === true;
                    layerCreatedPartial = ok && io.sink?.createdBySink === true;
                    return {
                        result: decodeGuestRecord(parseGuestJson(written.trailing, host, 'extract-mrc-decoded'), 'extract-mrc-decoded'),
                        commitOutput: ok,
                    };
                },
            );
            if (layerCreatedPartial) {
                createdPartials.push(item.partialPath);
            }
            if (outcome.status !== 'extracted') {
                for (const partial of createdPartials) {
                    unlinkBestEffortSync(partial);
                }
                return {report: outcome};
            }
            const expectedLen = Number(outcome.byteLength);
            const st = statSync(item.partialPath);
            if (!st.isFile() || !Number.isSafeInteger(expectedLen) || expectedLen <= 0 || st.size !== expectedLen) {
                throw new PdfPageOpsNativeError('io', `Extracted MRC ${item.layer} partial file size did not match receipt`);
            }
            receipts[item.layer] = outcome;
        }
        if (sourceWitness) {
            assertFileWitnessUnchanged(request.inputPath, sourceWitness, 'Input PDF');
        }
        const maskReceipt = receipts.selectionMask!;
        return {
            report: {
                status: 'extracted',
                pageNumber,
                userUnit: maskReceipt.userUnit,
                selectionMaskDecode: 'default',
                sourceDecodePolarity: maskReceipt.sourceDecodePolarity,
                background: {...receipts.background, path: stagedBg, partialPath: stagedBg, targetPath: bgOut},
                foreground: {...receipts.foreground, path: stagedFg, partialPath: stagedFg, targetPath: fgOut},
                selectionMask: {...maskReceipt, path: stagedMask, partialPath: stagedMask, targetPath: maskOut},
            },
        };
    } catch (error) {
        // Clean up only the runner-created private exclusive partial files;
        // caller destination paths and unowned pre-existing files are never unlinked here.
        for (const partial of createdPartials) {
            unlinkBestEffortSync(partial);
        }
        throw error;
    } finally {
        if (ownsSession) {
            try {
                closeRunnerSession(runner, 'scanCleanup', ephemeralSessionId);
            } catch {
                runner.dispose();
            }
        }
    }
}

export interface IStagedPageImageOutcome {
    written: boolean;
    byteLength: number;
}

function parseDecodePageImageRequest(raw: unknown): {
    request: TPdfPageImageRequest;
    maxPixels: number;
    expectedByteLength: number;
} {
    const parsed = v.safeParse(PDF_PAGE_IMAGE_REQUEST_SCHEMA, raw, {abortEarly: true});
    if (!parsed.success) {
        invalidRequest('Invalid decode-page-image request');
    }
    const maxPixels = parsed.output.width * parsed.output.height;
    const expectedByteLength = maxPixels * 4;
    if (
        !Number.isSafeInteger(maxPixels) ||
        maxPixels < 1 ||
        maxPixels > PDF_PAGE_IMAGE_MAX_PIXELS ||
        !Number.isSafeInteger(expectedByteLength) ||
        expectedByteLength < 4 ||
        expectedByteLength > PDF_PAGE_IMAGE_MAX_PIXELS * 4
    ) {
        invalidRequest('decode-page-image pixel budget is out of bounds');
    }
    return {request: parsed.output, maxPixels, expectedByteLength};
}

function readExactPrivateFileSync(filePath: string, expectedByteLength: number, label: string): Uint8Array<ArrayBuffer> {
    const noFollow = typeof fsConstants.O_NOFOLLOW === 'number' ? fsConstants.O_NOFOLLOW : 0;
    const fd = openSync(filePath, fsConstants.O_RDONLY | noFollow);
    try {
        const st = fstatSync(fd);
        if (!st.isFile() || st.size !== expectedByteLength) {
            throw new PdfPageOpsNativeError('io', `${label} size did not match expected byte length`);
        }
        const output = new Uint8Array(new ArrayBuffer(expectedByteLength));
        let offset = 0;
        while (offset < expectedByteLength) {
            const read = readSync(fd, output, offset, expectedByteLength - offset, offset);
            if (read <= 0) {
                throw new PdfPageOpsNativeError('io', `Short read while reading ${label}`);
            }
            offset += read;
        }
        const probe = new Uint8Array(1);
        if (readSync(fd, probe, 0, 1, offset) > 0) {
            throw new PdfPageOpsNativeError('io', `${label} grew past expected byte length`);
        }
        return output;
    } finally {
        try {
            closeSync(fd);
        } catch {
            // Best-effort close.
        }
    }
}

function writeExclusivePrivateFileSync(filePath: string, bytes: Uint8Array, label: string): void {
    const noFollow = typeof fsConstants.O_NOFOLLOW === 'number' ? fsConstants.O_NOFOLLOW : 0;
    const fd = openSync(filePath, fsConstants.O_CREAT | fsConstants.O_EXCL | fsConstants.O_RDWR | noFollow, 0o600);
    let open = true;
    try {
        if (!writeExactSync(fd, bytes, 0, null)) {
            throw new PdfPageOpsNativeError('io', `Short write while staging ${label}: ${filePath}`);
        }
        closeSync(fd);
        open = false;
        const st = lstatSync(filePath);
        if (st.isSymbolicLink() || !st.isFile() || st.size !== bytes.byteLength) {
            throw new PdfPageOpsNativeError('io', `${label} staged file size did not match expected byte length`);
        }
    } catch (error) {
        if (open) {
            try {
                closeSync(fd);
            } catch {
                // Best-effort close on unwind.
            }
        }
        unlinkBestEffortSync(filePath);
        throw error;
    }
}

function invokeViewerSessionFileRequest(
    runner: IPdfPageOpsWasmRunner,
    io: IHostIoContext,
    buildRequest: (afterPage: number) => Uint8Array,
    runOptions?: {maxOutputBytes?: number},
): Uint8Array<ArrayBuffer> {
    if (runner.runViewerSessionFileRequest) {
        return runner.runViewerSessionFileRequest(io, buildRequest, runOptions);
    }
    return runner.runFileRequest(buildRequest(0), io, runOptions);
}

function runReadViewerSlice(
    runner: IPdfPageOpsWasmRunner,
    inputPath: string,
    request: TPdfPageTileRequest,
    host: IDesktopPageOpsHostOptions,
): Uint8Array {
    const maxSliceBytes = resolveBoundedJsonMaxBytes(host, PDF_VIEWER_SLICE_MAX_BYTES);
    const maxOutputBytes = maxSliceBytes + BYTES_HEADER.bytes;
    const tail = encodePdfViewerSliceOptions(request);
    return withHostFiles(
        {
            sourcePaths: [inputPath],
            verifyWitness: true,
        },
        (io) => {
            const rawResponse = invokeViewerSessionFileRequest(
                runner,
                io,
                (afterPage) =>
                    encodeFileRequest({
                        operation: OPERATION_CODES.readViewerSlice,
                        sourceCount: 1,
                        afterPage,
                        pages: [request.pageNumber],
                        tail,
                    }),
                {maxOutputBytes},
            );
            if (rawResponse.byteLength > maxOutputBytes) {
                throw new PdfPageOpsNativeError(
                    'too-large',
                    `evb-pdf-page-ops read-viewer-slice response exceeded ${maxOutputBytes} bytes`,
                );
            }
            let slice: Uint8Array;
            try {
                slice = decodePdfViewerSliceResponse(rawResponse);
            } catch (error) {
                throw new PdfPageOpsNativeError(
                    'invalid-request',
                    error instanceof Error ? error.message : 'evb-pdf-page-ops returned an invalid viewer slice response',
                );
            }
            if (slice.byteLength === 0 || slice.byteLength > maxSliceBytes) {
                throw new PdfPageOpsNativeError(
                    slice.byteLength > maxSliceBytes ? 'too-large' : 'invalid-request',
                    slice.byteLength > maxSliceBytes
                        ? `evb-pdf-page-ops read-viewer-slice payload exceeded ${maxSliceBytes} bytes`
                        : 'evb-pdf-page-ops read-viewer-slice returned an empty viewer slice',
                );
            }
            return {result: slice, commitOutput: false};
        },
    );
}

function buildTileSessionCacheKey(inputPath: string, request: TPdfPageTileRequest): string | null {
    try {
        const st = statSync(inputPath, {bigint: true});
        if (!st.isFile()) {
            return null;
        }
        const sliceOptionsKey = JSON.stringify({
            intent: request.intent,
            box: request.box,
            layerPolicy: request.layerPolicy,
            layerIntent: request.layerIntent,
            hiddenAnnotationIds: request.hiddenAnnotationIds,
            annotationId: request.annotationId,
            stamp: request.stamp,
            edits: request.edits,
        });
        return `${inputPath}\0${st.dev}:${st.ino}:${st.size}:${st.mtimeNs}:${st.ctimeNs}\0${request.pageNumber}\0${sliceOptionsKey}`;
    } catch {
        return null;
    }
}

function runRenderPageTile(
    runner: IPdfPageOpsWasmRunner,
    inputPath: string,
    request: TPdfPageTileRequest,
    expectedByteLength: number,
    host: IDesktopPageOpsHostOptions,
): Uint8Array<ArrayBuffer> {
    const tileModule = host.tileWasmModule ?? loadPdfTileWasmModuleSync({wasmPath: host.tileWasmPath});
    let pixels: Uint8Array<ArrayBuffer>;
    const cacheKey = runner.getOrOpenTileSession ? buildTileSessionCacheKey(inputPath, request) : null;
    if (runner.getOrOpenTileSession && cacheKey !== null) {
        const session = runner.getOrOpenTileSession(cacheKey, tileModule, () => runReadViewerSlice(runner, inputPath, request, host));
        try {
            pixels = session.render({
                width: request.width,
                height: request.height,
                opaque: request.opaque,
                matrix: request.matrix,
            });
            runner.refreshTileSessionMemory?.(cacheKey);
        } catch (error) {
            runner.evictTileSession?.(cacheKey);
            throw error;
        }
    } else {
        const slice = runReadViewerSlice(runner, inputPath, request, host);
        pixels = renderPdfPageTile(tileModule, slice, request);
    }
    if (!(pixels instanceof Uint8Array) || !(pixels.buffer instanceof ArrayBuffer) || pixels.byteLength !== expectedByteLength) {
        throw new PdfPageOpsNativeError(
            'native-failure',
            `evb-pdf-tile returned ${pixels instanceof Uint8Array ? pixels.byteLength : 'non-binary'} bytes for expected ${expectedByteLength}-byte tile`,
        );
    }
    return pixels;
}

function runRenderPageTileStaged(
    runner: IPdfPageOpsWasmRunner,
    inputPath: string,
    request: TPdfPageTileRequest,
    expectedByteLength: number,
    host: IDesktopPageOpsHostOptions,
    stagedOutputPath: string,
): IStagedPageImageOutcome {
    if (sameFileSync(inputPath, stagedOutputPath)) {
        invalidRequest('Output path must not overwrite the input PDF');
    }
    assertNotSymlinkTarget(stagedOutputPath, 'Output path');
    const pixels = runRenderPageTile(runner, inputPath, request, expectedByteLength, host);
    writeExclusivePrivateFileSync(stagedOutputPath, pixels, 'decoded page tile');
    return {written: true, byteLength: expectedByteLength};
}

function runDecodePageImageStaged(
    runner: IPdfPageOpsWasmRunner,
    request: TDesktopPageOpsRequest<'decodePageImage'>,
    host: IDesktopPageOpsHostOptions,
    stagedOutputPath: string,
): IStagedPageImageOutcome {
    const {request: validated, maxPixels, expectedByteLength} = parseDecodePageImageRequest(request.request);
    if (stagedOutputPath.length === 0) {
        invalidRequest('decode-page-image requires a staged output path');
    }
    if (lstatExists(stagedOutputPath)) {
        invalidRequest(`decode-page-image staged output path already exists: ${stagedOutputPath}`);
    }
    if (!('resource' in validated)) {
        return runRenderPageTileStaged(runner, request.inputPath, validated, expectedByteLength, host, stagedOutputPath);
    }
    const maxReportBytes =
        host.maxResponseBytes === undefined
            ? PDF_PAGE_IMAGE_MAX_REPORT_BYTES
            : !Number.isSafeInteger(host.maxResponseBytes) || host.maxResponseBytes < 0
              ? invalidRequest('maxResponseBytes must be a non-negative safe integer')
              : Math.min(PDF_PAGE_IMAGE_MAX_REPORT_BYTES, host.maxResponseBytes);
    const maxOutputBytes = maxReportBytes + WRITTEN_HEADER.bytes;
    const tail = encodeJsonTail({
        pageNumber: validated.pageNumber,
        resource: validated.resource,
        maxPixels,
    });
    try {
        const outcome = withHostFiles(
            {
                sourcePaths: [request.inputPath],
                outputPath: stagedOutputPath,
                stagedOutputPath,
                forbidOutputAliasingInput: true,
                verifyWitness: true,
                exclusive: true,
                keepPartialOutput: true,
                rejectSymlinkOutput: true,
                maxSinkBytes: expectedByteLength,
                skipFsync: true,
            },
            (io) => {
                const rawResponse = invokeViewerSessionFileRequest(
                    runner,
                    io,
                    (afterPage) =>
                        encodeFileRequest({
                            operation: OPERATION_CODES.decodePageImageFile,
                            sourceCount: 1,
                            afterPage,
                            pages: [],
                            tail,
                        }),
                    {maxOutputBytes},
                );
                if (rawResponse.byteLength > maxOutputBytes) {
                    throw new PdfPageOpsNativeError(
                        'too-large',
                        `evb-pdf-page-ops decode-page-image response exceeded ${maxOutputBytes} bytes`,
                    );
                }
                const written = decodeWrittenResponse(rawResponse);
                if (!Number.isSafeInteger(written.length) || written.length < 0) {
                    throw new PdfPageOpsNativeError(
                        'invalid-request',
                        'evb-pdf-page-ops decode-page-image returned an invalid written byte length',
                    );
                }
                const report = decodeGuestOutput(
                    PDF_PAGE_IMAGE_REPORT_SCHEMA,
                    parseGuestJson(written.trailing, {...host, maxResponseBytes: maxReportBytes}, 'decode-page-image'),
                    'decode-page-image',
                );
                if (report.status === 'unsupported') {
                    if (
                        written.pageCount !== 0 ||
                        written.length !== 0 ||
                        io.sink?.writtenAny === true ||
                        (io.sink?.maxLen ?? 0) !== 0 ||
                        io.sink?.createdBySink === true
                    ) {
                        throw new PdfPageOpsNativeError(
                            'invalid-request',
                            'evb-pdf-page-ops decode-page-image unsupported report had non-zero output',
                        );
                    }
                    return {
                        result: {written: false, byteLength: 0},
                        commitOutput: false,
                    };
                }
                if (
                    report.format !== 'rgba8' ||
                    (report.compatibility !== 'exact' && report.compatibility !== 'near') ||
                    report.width !== validated.width ||
                    report.height !== validated.height ||
                    report.byteLength !== expectedByteLength ||
                    written.pageCount !== 1 ||
                    written.length !== expectedByteLength ||
                    io.sink?.writtenAny !== true ||
                    io.sink.maxLen !== expectedByteLength
                ) {
                    throw new PdfPageOpsNativeError(
                        'invalid-request',
                        'evb-pdf-page-ops decode-page-image report did not match requested dimensions or written bytes',
                    );
                }
                return {
                    result: {written: true, byteLength: expectedByteLength},
                    commitOutput: true,
                };
            },
        );
        if (!outcome.written) {
            if (lstatExists(stagedOutputPath)) {
                throw new PdfPageOpsNativeError(
                    'invalid-request',
                    'evb-pdf-page-ops decode-page-image unsupported report left staged output on disk',
                );
            }
            return outcome;
        }
        const st = lstatSync(stagedOutputPath);
        if (st.isSymbolicLink() || !st.isFile() || st.size !== expectedByteLength) {
            throw new PdfPageOpsNativeError('io', 'Decoded page image staged file size did not match report');
        }
        return outcome;
    } catch (error) {
        unlinkBestEffortSync(stagedOutputPath);
        throw error;
    }
}

/**
 * Executes `decodePageImage` directly into an exclusive private staged file so
 * utility workers stream RGBA8 rows to disk without buffering a duplicate copy
 * or sending binary payloads over utility IPC.
 */
export function executeDesktopPageOpsDecodePageImageStaged(
    runner: IPdfPageOpsWasmRunner,
    request: TDesktopPageOpsRequest<'decodePageImage'>,
    host: IDesktopPageOpsHostOptions,
    stagedOutputPath: string,
): IStagedPageImageOutcome {
    try {
        return runDecodePageImageStaged(runner, request, host, stagedOutputPath);
    } finally {
        runner.maybeRecycle();
    }
}

function dispatchDesktopPageOpsRequest(
    runner: IPdfPageOpsWasmRunner,
    request: TDesktopPageOpsRequest,
    host: IDesktopPageOpsHostOptions,
    appendOutcome: IDesktopPageOpsAppendOutcome | undefined,
): TAnyDesktopPageOpsReply {
    const stagedOutputPath = host.stagedOutputPath;
    const staged = stagedOutputPath === undefined ? {} : {stagedOutputPath};
    switch (request.kind) {
        case 'deletePages':
        case 'extractPages':
        case 'reorderPages':
        case 'insertPages':
        case 'mergePages':
            return runPageStructureEdit(runner, request, host);

        case 'saveMutations': {
            const inPlace = request.mode === 'in-place';
            if (inPlace && request.inputPath !== request.outputPath) {
                invalidRequest('In-place native mutation append requires identical input and output paths');
            }
            const hasAppearanceSource = request.appearanceSourcePath !== undefined;
            const {payloadBytes, placedImageSources} = buildSaveMutationsPayloadBytes(
                request.mutations,
                request.modifiedAt,
                hasAppearanceSource ? 2 : 1,
            );
            const sourcePaths = [
                request.inputPath,
                ...(request.appearanceSourcePath === undefined ? [] : [request.appearanceSourcePath]),
                ...placedImageSources,
            ];
            const report = withHostFiles(
                {
                    sourcePaths,
                    outputPath: request.outputPath,
                    ...staged,
                    inPlace,
                    lazyAppendBase: !inPlace,
                    verifyWitness: true,
                },
                (io) => {
                    const written = decodeWrittenResponse(
                        runner.runFileRequest(
                            encodeFileRequest({
                                operation: OPERATION_CODES.saveMutationsReported,
                                sourceCount: sourcePaths.length,
                                afterPage: hasAppearanceSource ? 1 : 0,
                                tail: payloadBytes,
                            }),
                            io,
                        ),
                    );
                    return {result: parseGuestJson(written.trailing, host, 'save-mutations'), commitOutput: true};
                },
            );
            if (!Array.isArray(report) && !isRecord(report)) {
                throw new PdfPageOpsNativeError('invalid-request', 'evb-pdf-page-ops returned an invalid save report');
            }
            return {report: report as TPdfNativeSaveReportWire};
        }

        case 'parseAnnotations': {
            const pages = checkPages(request.pages, MAX_COLLECTION_ITEMS, false);
            withHostFiles(
                {sourcePaths: [request.inputPath], outputPath: request.outputPath, ...staged, forbidOutputAliasingInput: true},
                (io) => {
                    decodeWrittenResponse(
                        runner.runFileRequest(
                            encodeFileRequest({
                                operation: OPERATION_CODES.parseAnnotationsToSink,
                                sourceCount: 1,
                                pages,
                                tail: textEncoder.encode(request.modifiedAt),
                            }),
                            io,
                        ),
                    );
                    return {result: undefined, commitOutput: true};
                },
            );
            return {written: true};
        }

        case 'pageSizes':
        case 'annotationNameIndex':
        case 'embeddedShapeIndex':
            return runWrittenSidecar(runner, request, host);

        case 'crop':
        case 'removeCrop': {
            const pages = checkPages(request.pages, MAX_PATH_INPUT_PDF_PAGES, true);
            let tail: Uint8Array | undefined;
            if (request.kind === 'crop') {
                const {top, bottom, left, right} = request.margins;
                if (![top, bottom, left, right].every((margin) => Number.isFinite(margin) && margin >= 0)) {
                    invalidRequest('Crop margins must be finite non-negative numbers');
                }
                tail = encodeJsonTail({top, bottom, left, right});
            }
            withHostFiles(
                {sourcePaths: [request.inputPath], outputPath: request.outputPath, ...staged, lazyAppendBase: true, verifyWitness: true},
                (io) => {
                    decodeWrittenResponse(
                        runner.runFileRequest(
                            encodeFileRequest({
                                operation: request.kind === 'crop' ? OPERATION_CODES.cropFile : OPERATION_CODES.removeCropFile,
                                sourceCount: 1,
                                afterPage: request.kind === 'crop' && request.physical === true ? 1 : 0,
                                pages,
                                ...(tail === undefined ? {} : {tail}),
                            }),
                            io,
                        ),
                    );
                    return {result: undefined, commitOutput: true};
                },
            );
            return {written: true};
        }

        case 'pageGeometry': {
            const pageNumber = checkU32(request.pageNumber, 'Page number', 1);
            return withHostFiles({sourcePaths: [request.inputPath]}, (io) => {
                const geometry = decodePageGeometry(
                    runJsonRequest(
                        runner,
                        encodeFileRequest({operation: OPERATION_CODES.getPageGeometry, sourceCount: 1, pages: [pageNumber]}),
                        io,
                        host,
                        'page-geometry',
                    ),
                );
                if (geometry === null) {
                    throw new PdfPageOpsNativeError('invalid-request', 'evb-pdf-page-ops returned an invalid page geometry');
                }
                return {result: geometry, commitOutput: false};
            });
        }

        case 'readPageDisplayList': {
            const pageNumber = checkU32(request.pageNumber, 'Page number', 1);
            const maxJsonBytes = resolveBoundedJsonMaxBytes(host, PDF_PAGE_DISPLAY_LIST_MAX_JSON_BYTES);
            return withHostFiles({sourcePaths: [request.inputPath]}, (io) => ({
                result: {
                    commands: decodeGuestOutput(
                        PDF_PAGE_DISPLAY_LIST_RESPONSE_SCHEMA,
                        parseGuestJson(
                            readBoundedJsonResponseBytes(
                                invokeViewerSessionFileRequest(
                                    runner,
                                    io,
                                    (afterPage) =>
                                        encodeFileRequest({
                                            operation: OPERATION_CODES.readPageDisplayList,
                                            sourceCount: 1,
                                            afterPage,
                                            pages: [pageNumber],
                                        }),
                                    {maxOutputBytes: maxJsonBytes + BYTES_HEADER.bytes},
                                ),
                                maxJsonBytes,
                                'read-page-display-list',
                            ),
                            {...host, maxResponseBytes: maxJsonBytes},
                            'read-page-display-list',
                        ),
                        'read-page-display-list',
                    ),
                },
                commitOutput: false,
            }));
        }

        case 'readViewerData': {
            const parsedQuery = v.safeParse(PDF_VIEWER_QUERY_SCHEMA, request.query, {abortEarly: true});
            if (!parsedQuery.success) {
                invalidRequest('Invalid read-viewer-data query');
            }
            const query = parsedQuery.output;
            const maxJsonBytes = resolveBoundedJsonMaxBytes(host, PDF_VIEWER_DATA_MAX_JSON_BYTES);
            const tail = encodeJsonTail(query);
            return withHostFiles({sourcePaths: [request.inputPath]}, (io) => ({
                result: assertPdfViewerDataMatchesQuery(
                    query,
                    decodeGuestOutput(
                        PDF_VIEWER_DATA_SCHEMA,
                        parseGuestJson(
                            readBoundedJsonResponseBytes(
                                invokeViewerSessionFileRequest(
                                    runner,
                                    io,
                                    (afterPage) =>
                                        encodeFileRequest({
                                            operation: OPERATION_CODES.readViewerData,
                                            sourceCount: 1,
                                            afterPage,
                                            pages: [],
                                            tail,
                                        }),
                                    {maxOutputBytes: maxJsonBytes + BYTES_HEADER.bytes},
                                ),
                                maxJsonBytes,
                                'read-viewer-data',
                            ),
                            {...host, maxResponseBytes: maxJsonBytes},
                            'read-viewer-data',
                        ),
                        'read-viewer-data',
                    ),
                ),
                commitOutput: false,
            }));
        }

        case 'decodePageImage': {
            const {request: validated, expectedByteLength} = parseDecodePageImageRequest(request.request);
            if (!('resource' in validated)) {
                return {pixels: runRenderPageTile(runner, request.inputPath, validated, expectedByteLength, host)};
            }
            const tempDir = mkdtempSync(join(tmpdir(), 'evb-page-image-'));
            try {
                if (process.platform !== 'win32') {
                    chmodSync(tempDir, 0o700);
                }
                const stagedPath = join(tempDir, `page-image-${randomUUID()}.rgba`);
                const staged = runDecodePageImageStaged(runner, request, host, stagedPath);
                if (!staged.written) {
                    return {pixels: null};
                }
                return {pixels: readExactPrivateFileSync(stagedPath, expectedByteLength, 'decoded page image')};
            } finally {
                try {
                    rmSync(tempDir, {recursive: true, force: true});
                } catch {
                    // Best-effort cleanup of private decode temp directory.
                }
            }
        }

        case 'readCatalog':
        case 'readCatalogWithMutations': {
            const tail = request.kind === 'readCatalogWithMutations' ? encodeJsonTail(request.mutations) : undefined;
            if (tail !== undefined && tail.byteLength > MAX_SIDECAR_BYTES) {
                throw new PdfPageOpsNativeError('too-large', 'Native mutations exceed the byte admission ceiling');
            }
            return withHostFiles({sourcePaths: [request.inputPath]}, (io) => ({
                result: decodeGuestRecord(
                    runJsonRequest(
                        runner,
                        encodeFileRequest({operation: OPERATION_CODES.readCatalog, sourceCount: 1, ...(tail === undefined ? {} : {tail})}),
                        io,
                        host,
                        'read-document-catalog',
                    ),
                    'read-document-catalog',
                ),
                commitOutput: false,
            }));
        }

        case 'conformance':
        case 'conformanceMarkers': {
            const flags =
                request.kind === 'conformanceMarkers'
                    ? CONFORMANCE_FLAG_MARKERS_ONLY
                    : (request.strict === true ? CONFORMANCE_FLAG_STRICT : 0) |
                      (request.withMarkers === true ? CONFORMANCE_FLAG_WITH_MARKERS : 0);
            return withHostFiles({sourcePaths: [request.inputPath]}, (io) => {
                const value = runJsonRequest(
                    runner,
                    encodeFileRequest({operation: OPERATION_CODES.conformance, afterPage: flags, sourceCount: 1}),
                    io,
                    host,
                    'pdf-conformance',
                );
                return {
                    result:
                        request.kind === 'conformanceMarkers'
                            ? decodeGuestRecord(value, 'pdf-conformance markers')
                            : decodeGuestOutput(PDF_CONFORMANCE_FACTS_SCHEMA, value, 'pdf-conformance'),
                    commitOutput: false,
                };
            });
        }

        case 'appendAdmission':
            return withHostFiles({sourcePaths: [request.inputPath]}, (io) => ({
                result: decodeGuestOutput(
                    PDF_APPEND_ADMISSION_SCHEMA,
                    runJsonRequest(
                        runner,
                        // `afterPage: 1` selects desktop append-admission policy (with `reason`).
                        encodeFileRequest({operation: OPERATION_CODES.appendAdmission, sourceCount: 1, afterPage: 1}),
                        io,
                        host,
                        'append-admission',
                    ),
                    'append-admission',
                ),
                commitOutput: false,
            }));

        case 'repairPageTree': {
            if (sameFileSync(request.inputPath, request.outputPath)) {
                invalidRequest('repair-page-tree requires a distinct output path');
            }
            withHostFiles(
                {sourcePaths: [request.inputPath], outputPath: request.outputPath, ...staged, lazyAppendBase: true, verifyWitness: true},
                (io) => {
                    decodeWrittenResponse(
                        runner.runFileRequest(encodeFileRequest({operation: OPERATION_CODES.repairPageTreeFile, sourceCount: 1}), io),
                    );
                    return {result: undefined, commitOutput: true};
                },
            );
            return {written: true};
        }

        case 'decrypt': {
            const password = request.passwordBytes;
            if (password !== undefined && password.byteLength > PDF_DECRYPT_PASSWORD_MAX_BYTES) {
                invalidRequest(`PDF password exceeds the ${PDF_DECRYPT_PASSWORD_MAX_BYTES}-byte limit`);
            }
            // The frame holds the password bytes: zero it, and its guest copy, once the guest has read it.
            const frame = encodeFileRequest({
                operation: OPERATION_CODES.decryptFile,
                sourceCount: 1,
                ...(password === undefined ? {} : {tail: password}),
            });
            try {
                return withHostFiles({sourcePaths: [request.inputPath], outputPath: request.outputPath, ...staged}, (io) => {
                    const outcome = decodeGuestOutput(
                        DECRYPT_OUTCOME_SCHEMA,
                        parseGuestJson(readJsonResponseBytes(runner.runFileRequest(frame, io, {wipeInput: true})), host, 'decrypt'),
                        'decrypt',
                    );
                    return {result: outcome, commitOutput: outcome.outcome === 'rewritten'};
                });
            } finally {
                frame.fill(0);
            }
        }

        case 'ocrTextVisibility': {
            const sessionId = checkSessionId(request.sessionId);
            const pages = checkPages(request.pages, MAX_COLLECTION_ITEMS, true);
            return withHostFiles({sourcePaths: [request.inputPath]}, (io) => {
                const fdIdentity = io.sources[0]?.fdIdentity ?? null;
                const tail = encodeOcrTextVisibilityTail(request);
                const guestRequest = encodeFileRequest({
                    operation: OPERATION_CODES.ocrTextVisibility,
                    sourceCount: 1,
                    ...(sessionId === undefined ? {} : {afterPage: sessionId}),
                    pages,
                    ...(tail ? {tail} : {}),
                });
                const report = runWithRunnerSession(runner, 'visibility', sessionId, fdIdentity, () =>
                    decodeGuestOutput(
                        PDF_OCR_TEXT_VISIBILITY_REPORT_SCHEMA,
                        runJsonRequest(runner, guestRequest, io, host, 'ocr-text-visibility'),
                        'ocr-text-visibility',
                    ),
                );
                return {result: report, commitOutput: false};
            });
        }

        case 'closeOcrTextVisibilitySession':
        case 'closeScanCleanupSession': {
            const sessionId = checkU32(request.sessionId, 'Session ID', 1);
            const kind: TRunnerSessionKind = request.kind === 'closeScanCleanupSession' ? 'scanCleanup' : 'visibility';
            try {
                readJsonResponseBytes(closeRunnerSession(runner, kind, sessionId));
                return {closed: true};
            } finally {
                setRunnerSessionIdentity(runner, kind, sessionId, null);
            }
        }

        case 'ocrTextLayer': {
            if (request.instructions.pages.length === 0) {
                invalidRequest('ocr-text-layer requires at least one page');
            }
            const {extraSources, pages} = projectIndexedSources(request.instructions.pages, 'source');
            const tail = encodeJsonTail({pages});
            const sourcePaths = [request.inputPath, ...extraSources];
            withHostFiles({sourcePaths, outputPath: request.outputPath, ...staged, lazyAppendBase: true, verifyWitness: true}, (io) => {
                decodeWrittenResponse(
                    runner.runFileRequest(
                        encodeFileRequest({
                            operation: OPERATION_CODES.ocrTextLayer,
                            sourceCount: sourcePaths.length,
                            // `afterPage: 1` selects desktop 64-page batched streaming onto HostSink.
                            afterPage: 1,
                            tail,
                        }),
                        io,
                    ),
                );
                return {result: undefined, commitOutput: true};
            });
            return {written: true};
        }

        case 'recompressImages':
        case 'replacePageImages': {
            let tail: Uint8Array;
            let sourcePaths: string[];
            if (request.kind === 'replacePageImages') {
                const {extraSources, pages} = projectIndexedSources(request.instructions.pages, 'replacement');
                tail = encodeJsonTail({...request.instructions, pages});
                sourcePaths = [request.inputPath, ...extraSources];
            } else {
                tail = encodeJsonTail(request.instructions);
                sourcePaths = [request.inputPath];
            }
            const label = request.kind === 'replacePageImages' ? 'replace-page-images' : 'recompress-images';
            const run = (appendExtents?: {input: IAppendExtentManifest; state: IHostExtentState}) =>
                withHostFiles(
                    {
                        sourcePaths,
                        outputPath: request.outputPath,
                        ...staged,
                        lazyAppendBase: true,
                        verifyWitness: true,
                        ...(appendExtents === undefined ? {} : {appendExtents}),
                    },
                    (io) => {
                        const written = decodeWrittenResponse(
                            runner.runFileRequest(
                                encodeFileRequest({
                                    operation:
                                        request.kind === 'replacePageImages'
                                            ? OPERATION_CODES.replacePageImagesFile
                                            : OPERATION_CODES.recompressImagesFile,
                                    sourceCount: sourcePaths.length,
                                    tail,
                                }),
                                io,
                            ),
                        );
                        const value = parseGuestJson(written.trailing, host, label);
                        const writtenAny = io.sink?.writtenAny === true;
                        return {
                            result:
                                request.kind === 'replacePageImages'
                                    ? {written: writtenAny, report: decodeGuestOutput(REPLACE_PAGE_IMAGES_REPORT_SCHEMA, value, label)}
                                    : {written: writtenAny, report: decodeGuestOutput(RECOMPRESS_IMAGES_REPORT_SCHEMA, value, label)},
                            commitOutput: writtenAny,
                        };
                    },
                );
            const pilot = host.appendExtents;
            if (pilot === undefined) {
                return run();
            }
            if (pilot.input.segments[0]?.path !== request.inputPath) {
                invalidRequest('The append extent chain must start at the request input');
            }
            if (pilot.input.segments.some((segment) => sameFileSync(segment.path, request.outputPath))) {
                invalidRequest('Append output must not overwrite an input extent');
            }
            const attempt = (allowTail: boolean) => {
                const state: IHostExtentState = {
                    pilot: allowTail,
                    simulateCloneMiss: pilot.simulateCloneMiss === true,
                    sink: null,
                    replay: null,
                    fault: null,
                    sealed: null,
                };
                const reply = run({input: pilot.input, state});
                if (appendOutcome) {
                    appendOutcome.sealed = state.sealed;
                }
                return reply;
            };
            try {
                return attempt(pilot.allowTail);
            } catch (error) {
                // The abandoned tail is proven removed before an unsupported write is rethrown; replay the whole pass once.
                if (host.deferAppendReplay || !(error instanceof AppendExtentUnsupportedError)) {
                    throw error;
                }
                return attempt(false);
            }
        }

        case 'classifyPageImages': {
            const pages = checkPages(request.pages, MAX_COLLECTION_ITEMS, false);
            return withHostFiles({sourcePaths: [request.inputPath]}, (io) => ({
                result: decodeGuestOutput(
                    CLASSIFY_PAGE_IMAGES_REPORT_SCHEMA,
                    runJsonRequest(
                        runner,
                        encodeFileRequest({operation: OPERATION_CODES.classifyPageImages, sourceCount: 1, pages}),
                        io,
                        host,
                        'classify-page-images',
                    ),
                    'classify-page-images',
                ),
                commitOutput: false,
            }));
        }

        case 'inspectPdfOptimize':
            return withHostFiles({sourcePaths: [request.inputPath]}, (io) => ({
                result: decodeGuestOutput(
                    INSPECT_PDF_OPTIMIZE_REPORT_SCHEMA,
                    runJsonRequest(
                        runner,
                        encodeFileRequest({operation: OPERATION_CODES.inspectPdfOptimize, sourceCount: 1}),
                        io,
                        host,
                        'inspect-pdf-optimize',
                    ),
                    'inspect-pdf-optimize',
                ),
                commitOutput: false,
            }));

        case 'splitPages':
        case 'overlayText': {
            const sourcePaths = request.kind === 'overlayText' ? [request.inputPath, request.sourcePath] : [request.inputPath];
            const label = request.kind === 'overlayText' ? 'overlay-text' : 'split-pages';
            const tail = encodeJsonTail(request.instructions);
            return withHostFiles(
                {sourcePaths, outputPath: request.outputPath, ...staged, lazyAppendBase: true, verifyWitness: true},
                (io) => {
                    const written = decodeWrittenResponse(
                        runner.runFileRequest(
                            encodeFileRequest({
                                operation:
                                    request.kind === 'overlayText' ? OPERATION_CODES.overlayTextFile : OPERATION_CODES.splitPagesFile,
                                sourceCount: sourcePaths.length,
                                tail,
                            }),
                            io,
                        ),
                    );
                    return {
                        result: {
                            written: io.sink?.writtenAny === true,
                            report: decodeGuestOutput(
                                SCAN_CLEANUP_PAGE_OPS_REPORT_SCHEMA,
                                written.trailing.byteLength === 0 ? {} : parseGuestJson(written.trailing, host, label),
                                label,
                            ),
                        },
                        commitOutput: true,
                    };
                },
            );
        }

        case 'printLayout':
            return withHostFiles(
                {sourcePaths: [request.inputPath], outputPath: request.outputPath, ...staged, lazyAppendBase: true},
                (io) => {
                    const written = decodeWrittenResponse(
                        runner.runFileRequest(
                            encodeFileRequest({
                                operation: OPERATION_CODES.printLayoutFile,
                                sourceCount: 1,
                                tail: textEncoder.encode(`${request.viewMode} ${request.orientation}`),
                            }),
                            io,
                        ),
                    );
                    const committed = written.length > 0 && io.sink?.writtenAny === true;
                    return {
                        result: {
                            written: committed,
                            report:
                                written.trailing.byteLength === 0
                                    ? EMPTY_PRINT_LAYOUT_REPORT
                                    : decodeGuestOutput(
                                          PDF_PRINT_LAYOUT_REPORT_SCHEMA,
                                          parseGuestJson(written.trailing, host, 'print-layout'),
                                          'print-layout',
                                      ),
                        },
                        commitOutput: committed,
                    };
                },
            );

        case 'textBoxAppearance': {
            const {pdfBytes, metadataBytes} = decodeTextBoxAppearanceResponse(
                runner.runRawRequest(
                    encodeStandardRequest({operation: OPERATION_CODES.textBoxAppearance, insertionData: encodeJsonTail(request.request)}),
                ),
            );
            if (
                pdfBytes.byteLength <= 0 ||
                pdfBytes.byteLength > PDF_NATIVE_TEXT_BOX_APPEARANCE_LIMITS.outputBytes ||
                metadataBytes.byteLength > TEXT_BOX_APPEARANCE_METADATA_MAX_BYTES
            ) {
                throw new RangeError('Native text appearance exceeds the output budget');
            }
            return {
                pdfBytes: pdfBytes.slice(),
                metadata: normalizePdfNativeTextBoxAppearanceMetadata(parseGuestJson(metadataBytes, host, 'text-box-appearance'), {
                    errorKind: 'error',
                }),
            };
        }

        case 'inspectScanCleanupPdf': {
            const sessionId = checkSessionId(request.sessionId);
            const {selector} = request;
            let pages: number[] = [];
            let tail: Uint8Array | undefined;
            if (selector.kind === 'pages') {
                pages = checkPages(selector.pages, MAX_COLLECTION_ITEMS, true);
            } else if (selector.kind === 'range') {
                const first = checkU32(selector.first, 'Inspection range start', 1);
                const last = checkU32(selector.last, 'Inspection range end', 1);
                if (last < first) {
                    invalidRequest(`Invalid inspection range: ${first}:${last}`);
                }
                tail = textEncoder.encode(`range:${String(first)}:${String(last)}`);
            }
            return withHostFiles({sourcePaths: [request.inputPath]}, (io) => {
                const fdIdentity = io.sources[0]?.fdIdentity ?? null;
                const guestRequest = encodeFileRequest({
                    operation: OPERATION_CODES.inspectScanCleanupPdfFile,
                    sourceCount: 1,
                    ...(sessionId === undefined ? {} : {afterPage: sessionId}),
                    pages,
                    ...(tail === undefined ? {} : {tail}),
                });
                const report = runWithRunnerSession(runner, 'scanCleanup', sessionId, fdIdentity, () =>
                    decodeGuestRecord(
                        runJsonRequest(runner, guestRequest, io, host, 'inspect-scan-cleanup-pdf'),
                        'inspect-scan-cleanup-pdf',
                    ),
                );
                return {result: report, commitOutput: false};
            });
        }

        case 'extractMrcLayer': {
            if (sameFileSync(request.inputPath, request.outputPath)) {
                invalidRequest('extract-mrc-layer requires a distinct output path');
            }
            const tail = encodeJsonTail(request.instructions);
            return withHostFiles(
                {
                    sourcePaths: [request.inputPath],
                    outputPath: request.outputPath,
                    ...staged,
                    verifyWitness: true,
                    rejectSymlinkOutput: true,
                },
                (io) => {
                    const written = decodeWrittenResponse(
                        runner.runFileRequest(
                            encodeFileRequest({operation: OPERATION_CODES.extractMrcLayerFile, sourceCount: 1, tail}),
                            io,
                        ),
                    );
                    const committed = written.length > 0 && io.sink?.writtenAny === true;
                    return {
                        result: {
                            written: committed,
                            report: decodeGuestRecord(parseGuestJson(written.trailing, host, 'extract-mrc-layer'), 'extract-mrc-layer'),
                        },
                        commitOutput: committed,
                    };
                },
            );
        }

        case 'renderScanCleanupRaster':
        case 'extractMrcDecoded':
            return runScanCleanupRasterWrite(runner, request, host);

        case 'extractMrcDecodedTuple':
            return runExtractMrcDecodedTuple(runner, request, host);

        default:
            return assertNever(request, 'Unknown Desktop PageOps request kind');
    }
}

/**
 * Executes one typed Desktop PageOps request directly against the compiled
 * WASM module using host-file streaming, and returns the decoded result.
 */
export function executeDesktopPageOpsRequest<K extends TDesktopPageOpsKind>(
    runner: IPdfPageOpsWasmRunner,
    request: TDesktopPageOpsRequest<K>,
    host: IDesktopPageOpsHostOptions = {},
    appendOutcome?: IDesktopPageOpsAppendOutcome,
): IDesktopPageOpsReplyMap[K] {
    try {
        return dispatchDesktopPageOpsRequest(runner, request as TDesktopPageOpsRequest, host, appendOutcome) as IDesktopPageOpsReplyMap[K];
    } finally {
        runner.maybeRecycle();
    }
}

export async function loadPdfPageOpsWasmModule(
    wasmPath?: string,
    expectedIdentity?: string,
    expectedSha256?: string,
): Promise<WebAssembly.Module> {
    const filePath = wasmPath ?? resolvePdfPageOpsWasmPath();
    if (!filePath) {
        throw new PdfPageOpsNativeError('native-failure', `${PDF_PAGE_OPS_WASM_FILE_NAME} was not found`);
    }
    const {module} = await loadVerifiedWasmModule({role: 'page-ops', filePath, expectedSha256, expectedFileIdentity: expectedIdentity});
    return module;
}

/**
 * Executes `readViewerData` and returns the raw UTF-8 JSON payload from WASM
 * without parsing, schema-validating, or re-serializing inside the utility
 * worker. The client trust boundary parses and validates the payload once.
 */
export function executeDesktopPageOpsReadViewerDataRawJson(
    runner: IPdfPageOpsWasmRunner,
    request: TDesktopPageOpsRequest<'readViewerData'>,
    host: IDesktopPageOpsHostOptions = {},
): string {
    try {
        const parsedQuery = v.safeParse(PDF_VIEWER_QUERY_SCHEMA, request.query, {abortEarly: true});
        if (!parsedQuery.success) {
            invalidRequest('Invalid read-viewer-data query');
        }
        const maxJsonBytes = resolveBoundedJsonMaxBytes(host, PDF_VIEWER_DATA_MAX_JSON_BYTES);
        const tail = encodeJsonTail(parsedQuery.output);
        return withHostFiles({sourcePaths: [request.inputPath]}, (io) => {
            const rawResponse = invokeViewerSessionFileRequest(
                runner,
                io,
                (afterPage) =>
                    encodeFileRequest({
                        operation: OPERATION_CODES.readViewerData,
                        sourceCount: 1,
                        afterPage,
                        pages: [],
                        tail,
                    }),
                {maxOutputBytes: maxJsonBytes + BYTES_HEADER.bytes},
            );
            const jsonBytes = readBoundedJsonResponseBytes(rawResponse, maxJsonBytes, 'read-viewer-data');
            return {
                result: decodeBoundedUtf8JsonText(jsonBytes, 'read-viewer-data'),
                commitOutput: false,
            };
        });
    } finally {
        runner.maybeRecycle();
    }
}

/**
 * Executes `readPageDisplayList` and returns the raw UTF-8 JSON payload from
 * WASM so the utility worker can forward chunks directly to main without
 * parsing and re-serializing the display list twice.
 */
export function executeDesktopPageOpsReadPageDisplayListRawJson(
    runner: IPdfPageOpsWasmRunner,
    request: TDesktopPageOpsRequest<'readPageDisplayList'>,
    host: IDesktopPageOpsHostOptions = {},
): string {
    try {
        const pageNumber = checkU32(request.pageNumber, 'Page number', 1);
        const maxJsonBytes = resolveBoundedJsonMaxBytes(host, PDF_PAGE_DISPLAY_LIST_MAX_JSON_BYTES);
        return withHostFiles({sourcePaths: [request.inputPath]}, (io) => {
            const rawResponse = invokeViewerSessionFileRequest(
                runner,
                io,
                (afterPage) =>
                    encodeFileRequest({
                        operation: OPERATION_CODES.readPageDisplayList,
                        sourceCount: 1,
                        afterPage,
                        pages: [pageNumber],
                    }),
                {maxOutputBytes: maxJsonBytes + BYTES_HEADER.bytes},
            );
            const jsonBytes = readBoundedJsonResponseBytes(rawResponse, maxJsonBytes, 'read-page-display-list');
            return {
                result: decodeBoundedUtf8JsonText(jsonBytes, 'read-page-display-list'),
                commitOutput: false,
            };
        });
    } finally {
        runner.maybeRecycle();
    }
}

export interface IRenderPageToNetpbmRequest {
    inputPath: string;
    outputPath: string;
    pageNumber: number;
    width: number;
    height: number;
    channels: 1 | 3;
    matrix: readonly [number, number, number, number, number, number];
    intent: 'none' | 'display' | 'print';
    layerIntent?: 'print' | undefined;
    layerPolicy?: TPdfPageTileRequest['layerPolicy'];
    box?: TPdfPageTileRequest['box'];
    tileSizePx?: number | undefined;
}

export interface IRenderPageToNetpbmResult {
    width: number;
    height: number;
    format: 'pgm' | 'ppm';
    byteLength: number;
    tileCount: number;
}

function packRgbaTileIntoBand(
    rgba: Uint8Array,
    tileWidth: number,
    tileHeight: number,
    left: number,
    bandWidth: number,
    channels: 1 | 3,
    bandBuffer: Uint8Array,
) {
    if (channels === 1) {
        for (let row = 0; row < tileHeight; row += 1) {
            let src = row * tileWidth * 4;
            let dst = row * bandWidth + left;
            for (let col = 0; col < tileWidth; col += 1) {
                const r = rgba[src++]!;
                const g = rgba[src++]!;
                const b = rgba[src++]!;
                src += 1;
                bandBuffer[dst++] = (77 * r + 150 * g + 29 * b + 128) >> 8;
            }
        }
        return;
    }
    for (let row = 0; row < tileHeight; row += 1) {
        let src = row * tileWidth * 4;
        let dst = (row * bandWidth + left) * 3;
        for (let col = 0; col < tileWidth; col += 1) {
            bandBuffer[dst++] = rgba[src++]!;
            bandBuffer[dst++] = rgba[src++]!;
            bandBuffer[dst++] = rgba[src++]!;
            src += 1;
        }
    }
}

/**
 * Renders one PDF page directly to an exclusive binary Netpbm (`P5`/`P6`) file
 * band-by-band inside the utility worker: opens/reuses one cached
 * `evb-pdf-tile.wasm` session for the page, renders horizontal tile bands into
 * a reusable packed band buffer, and performs one synchronous `writeSync` per
 * horizontal band.
 */
export function executeDesktopPageOpsRenderPageToNetpbm(
    runner: IPdfPageOpsWasmRunner,
    request: IRenderPageToNetpbmRequest,
    host: IDesktopPageOpsHostOptions = {},
): IRenderPageToNetpbmResult {
    try {
        const pageNumber = checkU32(request.pageNumber, 'Page number', 1);
        const {width, height, channels, matrix, inputPath, outputPath} = request;
        if (
            !Number.isSafeInteger(width) ||
            !Number.isSafeInteger(height) ||
            width < 1 ||
            height < 1 ||
            width > NETPBM_MAX_DIMENSION ||
            height > NETPBM_MAX_DIMENSION
        ) {
            invalidRequest(`Invalid Netpbm raster dimensions: ${String(width)}x${String(height)}`);
        }
        if (channels !== 1 && channels !== 3) {
            invalidRequest(`Invalid Netpbm channel count: ${String(channels)}`);
        }
        if (
            !Array.isArray(matrix) ||
            matrix.length !== 6 ||
            !matrix.every((value) => typeof value === 'number' && Number.isFinite(value))
        ) {
            invalidRequest('Invalid Netpbm transform matrix');
        }
        if (outputPath.length === 0) {
            invalidRequest('renderPageToNetpbm requires an outputPath');
        }
        if (sameFileSync(inputPath, outputPath)) {
            invalidRequest('Output path must not overwrite the input PDF');
        }
        assertNotSymlinkTarget(outputPath, 'Output path');
        if (lstatExists(outputPath)) {
            invalidRequest(`Netpbm staged output path already exists: ${outputPath}`);
        }
        const headerBytes = textEncoder.encode(`${channels === 1 ? 'P5' : 'P6'}\n${width} ${height}\n255\n`);
        const pixelBytes = width * height * channels;
        const expectedTotalBytes = headerBytes.byteLength + pixelBytes;
        if (!Number.isSafeInteger(pixelBytes) || !Number.isSafeInteger(expectedTotalBytes)) {
            throw new PdfPageOpsNativeError('too-large', `Netpbm byte length exceeds safe integer range for ${width}x${height}`);
        }
        const sourceWitness = captureFileWitness(inputPath);
        if (sourceWitness === null) {
            throw new PdfPageOpsNativeError('io', `PDF source does not exist or is not a regular file: ${inputPath}`);
        }
        const tileCapPx =
            request.tileSizePx !== undefined && Number.isSafeInteger(request.tileSizePx) && request.tileSizePx >= 64
                ? Math.min(request.tileSizePx, 2048)
                : NETPBM_DEFAULT_TILE_PX;
        const tileWidthCap = Math.min(width, tileCapPx);
        const bandHeightCap = Math.min(height, tileCapPx, Math.max(1, Math.floor(PDF_PAGE_IMAGE_MAX_PIXELS / tileWidthCap)));

        const sliceTemplate: TPdfPageTileRequest = {
            pageNumber,
            width: Math.min(tileWidthCap, width),
            height: Math.min(bandHeightCap, height),
            matrix: [matrix[0], matrix[1], matrix[2], matrix[3], matrix[4], matrix[5]],
            opaque: true,
            intent: request.intent,
            ...(request.layerIntent === undefined ? {} : {layerIntent: request.layerIntent}),
            ...(request.layerPolicy === undefined ? {} : {layerPolicy: request.layerPolicy}),
            ...(request.box === undefined ? {} : {box: request.box}),
        };

        const tileModule = host.tileWasmModule ?? loadPdfTileWasmModuleSync({wasmPath: host.tileWasmPath});
        const cacheKey = runner.getOrOpenTileSession ? buildTileSessionCacheKey(inputPath, sliceTemplate) : null;
        let ownedSession: IPdfPageTileSession | null = null;
        const session =
            runner.getOrOpenTileSession && cacheKey !== null
                ? runner.getOrOpenTileSession(cacheKey, tileModule, () => runReadViewerSlice(runner, inputPath, sliceTemplate, host))
                : (ownedSession = openPdfPageTileSession(tileModule, runReadViewerSlice(runner, inputPath, sliceTemplate, host)));

        const noFollow = typeof fsConstants.O_NOFOLLOW === 'number' ? fsConstants.O_NOFOLLOW : 0;
        const fd = openSync(outputPath, fsConstants.O_CREAT | fsConstants.O_EXCL | fsConstants.O_RDWR | noFollow, 0o600);
        let fdOpen = true;
        let tileCount = 0;
        try {
            if (!writeExactSync(fd, headerBytes, 0, null)) {
                throw new PdfPageOpsNativeError('io', `Short write while writing Netpbm header: ${outputPath}`);
            }
            let fileOffset = headerBytes.byteLength;
            const bandBuffer = new Uint8Array(width * bandHeightCap * channels);
            for (let top = 0; top < height; top += bandHeightCap) {
                const bandHeight = Math.min(bandHeightCap, height - top);
                const bandBytes = width * bandHeight * channels;
                for (let left = 0; left < width; left += tileWidthCap) {
                    const tileWidth = Math.min(tileWidthCap, width - left);
                    const expectedTileRgbaBytes = tileWidth * bandHeight * 4;
                    let rgba: Uint8Array<ArrayBuffer>;
                    try {
                        rgba = session.render({
                            width: tileWidth,
                            height: bandHeight,
                            opaque: true,
                            matrix: [matrix[0], matrix[1], matrix[2], matrix[3], matrix[4] - left, matrix[5] - top],
                        });
                    } catch (error) {
                        if (cacheKey !== null) {
                            runner.evictTileSession?.(cacheKey);
                        }
                        throw error;
                    }
                    if (!(rgba instanceof Uint8Array) || rgba.byteLength !== expectedTileRgbaBytes) {
                        throw new PdfPageOpsNativeError(
                            'native-failure',
                            `evb-pdf-tile returned ${rgba instanceof Uint8Array ? rgba.byteLength : 'non-binary'} bytes for expected ${expectedTileRgbaBytes}-byte tile`,
                        );
                    }
                    packRgbaTileIntoBand(rgba, tileWidth, bandHeight, left, width, channels, bandBuffer);
                    tileCount += 1;
                }
                const bandSlice = bandBytes === bandBuffer.byteLength ? bandBuffer : bandBuffer.subarray(0, bandBytes);
                if (!writeExactSync(fd, bandSlice, fileOffset, null)) {
                    throw new PdfPageOpsNativeError('io', `Short write while writing Netpbm band: ${outputPath}`);
                }
                fileOffset += bandBytes;
            }
            if (cacheKey !== null) {
                runner.refreshTileSessionMemory?.(cacheKey);
            }
            closeSync(fd);
            fdOpen = false;
            assertFileWitnessUnchanged(inputPath, sourceWitness, 'PDF source');
            const st = lstatSync(outputPath);
            if (st.isSymbolicLink() || !st.isFile() || st.size !== expectedTotalBytes) {
                throw new PdfPageOpsNativeError('io', 'Staged Netpbm file size did not match expected byte length');
            }
            return {
                width,
                height,
                format: channels === 1 ? 'pgm' : 'ppm',
                byteLength: expectedTotalBytes,
                tileCount,
            };
        } catch (error) {
            if (fdOpen) {
                try {
                    closeSync(fd);
                } catch {
                    // Best-effort close on unwind.
                }
            }
            unlinkBestEffortSync(outputPath);
            throw error;
        } finally {
            if (ownedSession !== null) {
                try {
                    ownedSession.close();
                } catch {
                    // Best-effort close of uncached tile session.
                }
            }
        }
    } finally {
        runner.maybeRecycle();
    }
}

export async function loadPdfTileWasmModule(
    options: {
        wasmPath?: string | undefined;
        pageOpsWasmPath?: string | undefined;
        expectedIdentity?: string | undefined;
        expectedSha256?: string | undefined;
    } = {},
): Promise<WebAssembly.Module> {
    const filePath = options.wasmPath ?? resolvePdfTileWasmPath({pageOpsWasmPath: options.pageOpsWasmPath});
    if (!filePath) {
        throw new PdfPageOpsNativeError('native-failure', `${PDF_TILE_WASM_FILE_NAME} was not found`);
    }
    const expectedSha256 = readExpectedDesktopWasmSha256('pdf-tile', {
        explicit: options.expectedSha256,
        stagedArtifactId: 'pdf-tile',
    });
    const {module} = await loadVerifiedWasmModule({
        role: 'pdf-tile',
        filePath,
        expectedSha256,
        expectedFileIdentity: options.expectedIdentity,
    });
    return module;
}

interface ICachedSyncTileModule {
    identity: string;
    sha256: string;
    module: WebAssembly.Module;
}

const cachedSyncTileModules = new Map<string, ICachedSyncTileModule>();

function loadPdfTileWasmModuleSync(
    options: {
        wasmPath?: string | undefined;
        pageOpsWasmPath?: string | undefined;
        expectedSha256?: string | undefined;
    } = {},
): WebAssembly.Module {
    const filePath = options.wasmPath ?? resolvePdfTileWasmPath({pageOpsWasmPath: options.pageOpsWasmPath});
    if (!filePath) {
        throw new PdfPageOpsNativeError('native-failure', `${PDF_TILE_WASM_FILE_NAME} was not found`);
    }
    const resolvedPath = resolve(filePath);
    const expectedSha256 = readExpectedDesktopWasmSha256('pdf-tile', {
        explicit: options.expectedSha256,
        stagedArtifactId: 'pdf-tile',
    });
    const identity = readWasmFileIdentitySync(resolvedPath);
    const existing = identity === null ? undefined : cachedSyncTileModules.get(resolvedPath);
    if (existing && existing.identity === identity && existing.sha256 === expectedSha256) {
        return existing.module;
    }
    const {module, sha256} = loadVerifiedWasmModuleSync({
        role: 'pdf-tile',
        filePath: resolvedPath,
        expectedSha256,
        ...(identity === null ? {} : {expectedFileIdentity: identity}),
    });
    if (identity !== null) {
        cachedSyncTileModules.set(resolvedPath, {identity, sha256, module});
    }
    return module;
}
