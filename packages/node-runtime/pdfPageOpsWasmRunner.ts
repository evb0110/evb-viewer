import {execFileSync} from 'node:child_process';
import {encodeOcrTextVisibilityTail} from '@contracts/pdfOcrTextVisibility';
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
    openSync,
    readSync,
    realpathSync,
    renameSync,
    rmSync,
    statSync,
    unlinkSync,
    writeFileSync,
    writeSync,
} from 'node:fs';
import {readFile, stat} from 'node:fs/promises';
import {totalmem} from 'node:os';
import {basename, dirname, join, resolve} from 'node:path';
import {fileURLToPath} from 'node:url';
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
import {getCheckedWasmMemoryView, WASM_REQUEST_ALLOCATION_ABI_VERSION} from '@contracts/getCheckedWasmMemoryView';
import {NATIVE_ERROR_ENVELOPE_SCHEMA, type INativeErrorEnvelope, type TNativeErrorCode} from '@contracts/nativeErrors';
import {decodeSerializableErrorEnvelope} from '@contracts/serializableError';

export interface IPageOpsProcessResult {
    stdout: string;
    stderr: string;
    exitCode: number;
}

const __dirname = dirname(fileURLToPath(import.meta.url));
const MIB = 1024 * 1024;
const FOUR_GIB = 4 * 1024 * MIB;
const COPY_CHUNK_BYTES = 4 * MIB;
const MAX_COLLECTION_ITEMS = 100_000;
const MAX_PATH_INPUT_PDF_PAGES = 1_000_000;
export const MAX_SIDECAR_BYTES = 256 * MIB;
const MAX_PASSWORD_FILE_BYTES = 16 * 1024;
const MAX_OPEN_EXTRA_SOURCE_FDS = 16;
const MAX_U32 = 0xffff_ffff;
const CONFORMANCE_FLAG_STRICT = 1 << 0;
const CONFORMANCE_FLAG_WITH_MARKERS = 1 << 1;
const CONFORMANCE_FLAG_MARKERS_ONLY = 1 << 2;
export const HOST_SOURCE_READ_CACHE_BLOCK_BYTES = 128 * 1024;
export const HOST_SOURCE_READ_CACHE_MAX_BLOCKS = 16;

const textEncoder = new TextEncoder();
const textDecoder = new TextDecoder();
const requestMagicBytes = textEncoder.encode(REQUEST_MAGIC);

export const PDF_PAGE_OPS_WASM_FILE_NAME = 'evb-pdf-page-ops.wasm';

export function isPdfPageOpsWasmPath(command: string) {
    return basename(command).toLowerCase() === PDF_PAGE_OPS_WASM_FILE_NAME;
}

export function defaultDesktopPageOpsWasmHighWaterBytes() {
    return totalmem() > FOUR_GIB ? 256 * MIB : 128 * MIB;
}

export class PdfPageOpsNativeError extends Error {
    readonly code: TNativeErrorCode;

    constructor(code: TNativeErrorCode, message: string) {
        super(message);
        this.name = 'PdfPageOpsNativeError';
        this.code = code;
    }
}

interface IPdfPageOpsWasmExports {
    memory: WebAssembly.Memory;
    alloc(byteLength: number): number;
    free(pointer: number, byteLength: number): void;
    run(pointer: number, byteLength: number): number;
    outputPtr(): number;
    outputLen(): number;
    errorPtr(): number;
    errorLen(): number;
}

interface IHostSourceEntry {
    fd: number | null;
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

function isWasmFn(value: WebAssembly.ExportValue | undefined): value is (...args: number[]) => number {
    return typeof value === 'function';
}

function readExports(exports: WebAssembly.Exports): IPdfPageOpsWasmExports {
    const memory = exports.memory;
    const abiVersion = exports.evb_wasm_request_allocation_abi_version;
    const alloc = exports.evb_pdf_page_ops_alloc;
    const free = exports.evb_pdf_page_ops_free;
    const run = exports.evb_pdf_page_ops_run;
    const outputPtr = exports.evb_pdf_page_ops_output_ptr;
    const outputLen = exports.evb_pdf_page_ops_output_len;
    const errorPtr = exports.evb_pdf_page_ops_error_ptr;
    const errorLen = exports.evb_pdf_page_ops_error_len;
    if (
        !(memory instanceof WebAssembly.Memory) ||
        !isWasmFn(abiVersion) ||
        abiVersion() !== WASM_REQUEST_ALLOCATION_ABI_VERSION ||
        !isWasmFn(alloc) ||
        !isWasmFn(free) ||
        !isWasmFn(run) ||
        !isWasmFn(outputPtr) ||
        !isWasmFn(outputLen) ||
        !isWasmFn(errorPtr) ||
        !isWasmFn(errorLen)
    ) {
        throw new PdfPageOpsNativeError('native-failure', 'evb-pdf-page-ops.wasm does not match this version of the app');
    }
    return {
        memory,
        alloc,
        free,
        run,
        outputPtr,
        outputLen,
        errorPtr,
        errorLen,
    };
}

function readErrorEnvelope(tool: IPdfPageOpsWasmExports, resultCode: number): INativeErrorEnvelope {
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

function readExactSync(fd: number, target: Uint8Array, offset: number): boolean {
    let total = 0;
    while (total < target.byteLength) {
        const read = readSync(fd, target, total, target.byteLength - total, offset + total);
        if (read <= 0) {
            return false;
        }
        total += read;
    }
    return true;
}

interface IReadCacheEntry {
    sourceIndex: number;
    blockIndex: number;
    blockStart: number;
    validLen: number;
    data: Uint8Array;
}

/**
 * Command-local fixed-size LRU read block cache for positional `evb_host_source_read`
 * calls. Created fresh per command execution and discarded in `finally` so cached
 * bytes never leak across commands.
 */
export class HostSourceReadCache {
    readonly blockBytes: number;
    readonly maxBlocks: number;
    private readonly entries = new Map<string, IReadCacheEntry>();
    private readonly freeBuffers: Uint8Array[] = [];

    constructor(blockBytes = HOST_SOURCE_READ_CACHE_BLOCK_BYTES, maxBlocks = HOST_SOURCE_READ_CACHE_MAX_BLOCKS) {
        this.blockBytes = blockBytes;
        this.maxBlocks = maxBlocks;
    }

    readExact(sourceIndex: number, fd: number, target: Uint8Array, offset: number): boolean {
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
            return readExactSync(fd, target, offset);
        }

        let written = 0;
        while (written < len) {
            const pos = offset + written;
            const blockIndex = Math.floor(pos / this.blockBytes);
            const blockStart = blockIndex * this.blockBytes;
            const offsetInBlock = pos - blockStart;
            const sliceLen = Math.min(len - written, this.blockBytes - offsetInBlock);
            const entry = this.getOrFillBlock(sourceIndex, fd, blockIndex, blockStart, offsetInBlock + sliceLen);
            if (!entry || offsetInBlock + sliceLen > entry.validLen) {
                return false;
            }
            target.set(entry.data.subarray(offsetInBlock, offsetInBlock + sliceLen), written);
            written += sliceLen;
        }
        return true;
    }

    private getOrFillBlock(
        sourceIndex: number,
        fd: number,
        blockIndex: number,
        blockStart: number,
        minRequiredLen: number,
    ): IReadCacheEntry | null {
        const key = `${sourceIndex}:${blockIndex}`;
        const cached = this.entries.get(key);
        if (cached) {
            this.entries.delete(key);
            this.entries.set(key, cached);
            if (minRequiredLen <= cached.validLen) {
                return cached;
            }
            try {
                const refreshedLen = this.fillBufferFromFd(fd, cached.data, blockStart);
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
            validLen = this.fillBufferFromFd(fd, buffer, blockStart);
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
            blockIndex,
            blockStart,
            validLen,
            data: buffer,
        };
        this.entries.set(key, entry);
        return entry;
    }

    private fillBufferFromFd(fd: number, buffer: Uint8Array, blockStart: number): number {
        let total = 0;
        while (total < this.blockBytes) {
            const read = readSync(fd, buffer, total, this.blockBytes - total, blockStart + total);
            if (read <= 0) {
                break;
            }
            total += read;
        }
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
        if (this.entries.size === 0) {
            return;
        }
        const cutoff = Math.max(0, fromOffset);
        for (const [key, entry] of this.entries) {
            if (entry.sourceIndex !== sourceIndex) {
                continue;
            }
            if (entry.blockStart + this.blockBytes > cutoff) {
                this.entries.delete(key);
                this.releaseBuffer(entry.data);
            }
        }
    }

    invalidateSource(sourceIndex: number) {
        if (this.entries.size === 0) {
            return;
        }
        for (const [key, entry] of this.entries) {
            if (entry.sourceIndex === sourceIndex) {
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
        this.entries.clear();
        this.freeBuffers.length = 0;
    }

    get size(): number {
        return this.entries.size;
    }
}

function writeExactSync(fd: number, source: Uint8Array, offset: number): boolean {
    let total = 0;
    while (total < source.byteLength) {
        const written = writeSync(fd, source, total, source.byteLength - total, offset + total);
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

function streamCopyFdRangeSync(
    srcFd: number,
    srcOffset: number,
    length: number,
    dstFd: number,
    dstOffset: number,
    scratch: Uint8Array,
    preserveHoles = false,
): boolean {
    let remaining = length;
    let readPos = srcOffset;
    let writePos = dstOffset;
    let skippedTrailingZero = false;
    while (remaining > 0) {
        const chunkLen = Math.min(remaining, scratch.byteLength);
        const chunk = chunkLen === scratch.byteLength ? scratch : scratch.subarray(0, chunkLen);
        if (!readExactSync(srcFd, chunk, readPos)) {
            return false;
        }
        if (preserveHoles && isAllZero(chunk)) {
            skippedTrailingZero = true;
        } else {
            if (!writeExactSync(dstFd, chunk, writePos)) {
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

/**
 * Deterministic private clone-staging directory paired with `stagedPath` so the
 * main-thread worker owner can remove it if a worker is terminated mid-clone.
 */
export function getCloneStagingDirPath(stagedPath: string) {
    return `${stagedPath}.clone-dir`;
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

/**
 * Copies `source0` into a fresh staging file while preserving sparse holes:
 * tries a copy-on-write reflink (`/bin/cp -c` on macOS APFS, `COPYFILE_FICLONE_FORCE`
 * elsewhere) first, then falls back to zero-skipping chunked copy so multi-GiB
 * sparse PDFs never exhaust space.
 */
function copyBasePreservingSparseSync(srcPath: string, srcFd: number, srcLen: number, dstPath: string, scratch: Uint8Array): number {
    let dstCreated = false;
    try {
        if (tryReflinkBaseSync(srcPath, srcFd, dstPath)) {
            dstCreated = true;
            const fd = openSync(dstPath, 'r+');
            const st = fstatSync(fd);
            if (st.size === srcLen) {
                return fd;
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
    const fd = openSync(dstPath, 'w+');
    try {
        if (!streamCopyFdRangeSync(srcFd, 0, srcLen, fd, 0, scratch, true)) {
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

export function createTempSiblingPath(targetPath: string) {
    return join(dirname(targetPath), `.${basename(targetPath)}.evb-wasm-${process.pid}-${randomUUID()}.tmp`);
}

export type TDesktopPageOpsWriteTarget =
    | {
          kind: 'in-place';
          path: string;
      }
    | {
          kind: 'staged';
          outputPath: string;
      }
    | {
          kind: 'staged-multi';
          outputPaths: string[];
      };

/**
 * Inspects a CLI argument vector to identify the file-write target so the
 * main-thread worker owner can deterministically roll back or remove staging
 * files if a worker is forcibly terminated.
 */
export function inspectDesktopPageOpsWriteTarget(args: readonly string[]): TDesktopPageOpsWriteTarget | null {
    const command = args[0];
    if (!command) {
        return null;
    }
    let inputPath: string | undefined;
    let outputPath: string | undefined;
    let backgroundOutputPath: string | undefined;
    let foregroundOutputPath: string | undefined;
    let selectionMaskOutputPath: string | undefined;
    let append = false;
    let appendInPlace = false;
    for (let i = 1; i < args.length; i += 1) {
        const arg = args[i]!;
        if (arg === '--input' && i + 1 < args.length) {
            inputPath = args[i + 1];
            i += 1;
        } else if (arg === '--output' && i + 1 < args.length) {
            outputPath = args[i + 1];
            i += 1;
        } else if (arg === '--background-output' && i + 1 < args.length) {
            backgroundOutputPath = args[i + 1];
            i += 1;
        } else if (arg === '--foreground-output' && i + 1 < args.length) {
            foregroundOutputPath = args[i + 1];
            i += 1;
        } else if (arg === '--selection-mask-output' && i + 1 < args.length) {
            selectionMaskOutputPath = args[i + 1];
            i += 1;
        } else if (arg === '--append') {
            append = true;
        } else if (arg === '--append-in-place') {
            appendInPlace = true;
        }
    }
    if (command === 'save-mutations' && append && appendInPlace && inputPath && outputPath && inputPath === outputPath) {
        return {
            kind: 'in-place',
            path: inputPath,
        };
    }
    if (command === 'extract-mrc-decoded' && backgroundOutputPath && foregroundOutputPath && selectionMaskOutputPath) {
        return {
            kind: 'staged-multi',
            outputPaths: [backgroundOutputPath, foregroundOutputPath, selectionMaskOutputPath],
        };
    }
    if (outputPath && command !== 'text-box-appearance') {
        return {
            kind: 'staged',
            outputPath,
        };
    }
    return null;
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

function atomicWriteFileSync(targetPath: string, data: Uint8Array | string) {
    const tempPath = createTempSiblingPath(targetPath);
    try {
        writeFileSync(tempPath, data);
        const fd = openSync(tempPath, 'r+');
        try {
            fsyncSync(fd);
        } finally {
            closeSync(fd);
        }
        renameWithRetrySync(tempPath, targetPath);
    } catch (error) {
        unlinkBestEffortSync(tempPath);
        throw error;
    }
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
    runFileRequest(request: Uint8Array, io: IHostIoContext): Uint8Array<ArrayBuffer>;
    runRawRequest(request: Uint8Array): Uint8Array<ArrayBuffer>;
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
}

/**
 * Reusable single-threaded runner over one compiled `evb-pdf-page-ops.wasm`
 * module with synchronous positional Node `fs` host imports (`evb_host`).
 */
export function createPdfPageOpsWasmRunner(
    wasmModule: WebAssembly.Module,
    options: {
        highWaterBytes?: number;
        readCacheBlockBytes?: number;
        readCacheMaxBlocks?: number;
    } = {},
): IPdfPageOpsWasmRunner {
    const highWaterBytes = options.highWaterBytes ?? defaultDesktopPageOpsWasmHighWaterBytes();
    const readCacheBlockBytes = options.readCacheBlockBytes ?? HOST_SOURCE_READ_CACHE_BLOCK_BYTES;
    const readCacheMaxBlocks = options.readCacheMaxBlocks ?? HOST_SOURCE_READ_CACHE_MAX_BLOCKS;
    const copyBuffer = new Uint8Array(COPY_CHUNK_BYTES);
    let tool: IPdfPageOpsWasmExports | null = null;
    let activeIo: IHostIoContext | null = null;
    let activeOpenSources: Set<number> = new Set();
    let activeReadCache: HostSourceReadCache | null = null;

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
            }
        } else {
            ensureFdIdentitySync(sink);
        }
        return sink;
    }

    const checkedView = (pointer: number, len: number, label: string, memory = activeIo?.memory ?? tool?.memory) =>
        memory ? getCheckedWasmMemoryView(memory, pointer, len, label) : null;

    const hostImports: WebAssembly.Imports = {
        evb_host: {
            evb_host_source_len(index: number): number {
                return activeIo ? ensureSourceLenSync(activeIo, index) : -1;
            },
            evb_host_source_read(index: number, offset: number, pointer: number, len: number): number {
                if (!activeIo?.memory || !Number.isFinite(offset) || offset < 0 || len < 0) {
                    return -1;
                }
                if (len === 0) {
                    return 0;
                }
                try {
                    const fd = ensureSourceFdSync(activeIo, index, activeOpenSources, activeReadCache);
                    if (fd < 0) {
                        return -1;
                    }
                    const view = checkedView(pointer, len, 'evb_host_source_read', activeIo.memory)!;
                    const ok = activeReadCache ? activeReadCache.readExact(index, fd, view, offset) : readExactSync(fd, view, offset);
                    return ok ? 0 : -1;
                } catch {
                    return -1;
                }
            },
            evb_host_source_copy(index: number, offset: number, len: number, at: number): number {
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
                    const srcFd = ensureSourceFdSync(activeIo, index, activeOpenSources, activeReadCache);
                    const sink = srcFd >= 0 ? ensureSinkOpen(activeIo) : null;
                    if (!sink || sink.fd === null) {
                        return -1;
                    }
                    const prevMaxLen = sink.maxLen;
                    let copied = true;
                    try {
                        if (len > 0) {
                            copied = streamCopyFdRangeSync(srcFd, offset, len, sink.fd, at, copyBuffer);
                        }
                    } finally {
                        if (len > 0) {
                            invalidateAliasedSourcesAfterSinkMutation(
                                activeIo,
                                activeOpenSources,
                                activeReadCache,
                                prevMaxLen,
                                at,
                                at + len,
                            );
                        }
                    }
                    if (!copied) {
                        return -1;
                    }
                    sink.writtenAny = true;
                    sink.maxLen = Math.max(sink.maxLen, at + len);
                    return 0;
                } catch {
                    return -1;
                }
            },
            evb_host_sink_write(at: number, pointer: number, len: number): number {
                if (!activeIo?.memory || !Number.isFinite(at) || at < 0 || len < 0) {
                    return -1;
                }
                try {
                    const sink = activeIo.sink;
                    if (!sink) {
                        return -1;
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
                            sink.fd = copyBasePreservingSparseSync(source0.path, source0Fd, sink.baseSourceLen, sink.path, copyBuffer);
                            sink.createdBySink = true;
                        } finally {
                            sink.dev = undefined;
                            sink.ino = undefined;
                            sink.openGeneration = (sink.openGeneration ?? 0) + 1;
                            ensureFdIdentitySync(sink);
                            invalidateAliasedSourcesFrom(activeIo, activeOpenSources, activeReadCache, 0);
                        }
                        sink.baseCopied = true;
                        sink.maxLen = Math.max(sink.maxLen, sink.baseSourceLen);
                    } else if (sink.fd === null) {
                        ensureSinkOpen(activeIo);
                    }
                    if (sink.fd === null) {
                        return -1;
                    }
                    const prevMaxLen = sink.maxLen;
                    if (len > 0) {
                        const view = checkedView(pointer, len, 'evb_host_sink_write', activeIo.memory)!;
                        let written = false;
                        try {
                            written = writeExactSync(sink.fd, view, at);
                        } finally {
                            invalidateAliasedSourcesAfterSinkMutation(
                                activeIo,
                                activeOpenSources,
                                activeReadCache,
                                prevMaxLen,
                                at,
                                at + len,
                            );
                        }
                        if (!written) {
                            return -1;
                        }
                        sink.maxLen = Math.max(sink.maxLen, at + len);
                    }
                    sink.writtenAny = true;
                    return 0;
                } catch {
                    return -1;
                }
            },
            evb_host_sink_read(offset: number, pointer: number, len: number): number {
                // Post-write readback validation MUST always read real bytes directly
                // from the OS descriptor, never from any cached source blocks.
                const sink = activeIo?.sink;
                if (!activeIo?.memory || !sink || sink.fd === null || !Number.isFinite(offset) || offset < 0 || len < 0) {
                    return -1;
                }
                if (len === 0) {
                    return 0;
                }
                try {
                    const view = checkedView(pointer, len, 'evb_host_sink_read', activeIo.memory)!;
                    return readExactSync(sink.fd, view, offset) ? 0 : -1;
                } catch {
                    return -1;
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
    let peakLinearMemoryBytes = 0;
    let requestPeakLinearBytes = 0;
    let generation = 0;

    function recordLinearMemoryBytes() {
        const current = tool?.memory.buffer.byteLength ?? 0;
        if (current > peakLinearMemoryBytes) {
            peakLinearMemoryBytes = current;
        }
        requestPeakLinearBytes = Math.max(requestPeakLinearBytes, current);
    }

    function getTool() {
        if (tool === null) {
            tool = readExports(new WebAssembly.Instance(wasmModule, hostImports).exports);
            generation++;
        }
        recordLinearMemoryBytes();
        return tool;
    }

    function dispose() {
        recordLinearMemoryBytes();
        tool = null;
        visibilitySessionIdentities.clear();
        scanCleanupSessionIdentities.clear();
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

    function maybeRecycle() {
        const hasSessions = visibilitySessionIdentities.size > 0 || scanCleanupSessionIdentities.size > 0;
        const limit = hasSessions ? highWaterBytes * 2 : highWaterBytes;
        if (tool && tool.memory.buffer.byteLength > limit) {
            dispose();
        }
    }

    function runInternal(request: Uint8Array, io: IHostIoContext | null): Uint8Array<ArrayBuffer> {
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
                if (io.sources[i]?.fd !== null) {
                    activeOpenSources.add(i);
                }
            }
        }
        activeReadCache = io ? new HostSourceReadCache(readCacheBlockBytes, readCacheMaxBlocks) : null;
        let resultCode: number;
        try {
            getCheckedWasmMemoryView(active.memory, pointer, byteLength, 'evb-pdf-page-ops allocation').set(request);
            resultCode = active.run(pointer, byteLength);
        } catch (error) {
            dispose();
            throw new PdfPageOpsNativeError(
                error instanceof WebAssembly.RuntimeError ? 'panic' : 'native-failure',
                error instanceof Error ? error.message : String(error),
            );
        } finally {
            recordLinearMemoryBytes();
            activeReadCache?.clear();
            activeReadCache = null;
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
                if (outputLength === 0 || outputLength > MAX_BUFFER_BYTES) {
                    envelope = {
                        code: outputLength > MAX_BUFFER_BYTES ? 'too-large' : 'invalid-request',
                        message: 'evb-pdf-page-ops returned an invalid output envelope',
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
        runFileRequest: (request, io) => runInternal(request, io),
        runRawRequest: (request) => runInternal(request, null),
        getVisibilitySessionIdentity,
        setVisibilitySessionIdentity,
        getScanCleanupSessionIdentity,
        setScanCleanupSessionIdentity,
        maybeRecycle,
        dispose,
        memoryBytes: () => tool?.memory.buffer.byteLength ?? 0,
        peakMemoryBytes: () => Math.max(peakLinearMemoryBytes, tool?.memory.buffer.byteLength ?? 0),
        beginRequestMemorySample: () => {
            requestPeakLinearBytes = tool?.memory.buffer.byteLength ?? 0;
        },
        readRequestMemorySample: () => {
            const retainedLinearBytes = tool?.memory.buffer.byteLength ?? 0;
            return {
                peakLinearBytes: Math.max(requestPeakLinearBytes, retainedLinearBytes),
                retainedLinearBytes,
                generation,
                scope: 'page-ops',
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

function decodeJsonResponse(bytes: Uint8Array): string {
    if (bytes.byteLength < BYTES_HEADER.bytes) {
        throw new PdfPageOpsNativeError('invalid-request', 'evb-pdf-page-ops returned a truncated JSON response');
    }
    const view = new DataView(bytes.buffer, bytes.byteOffset, bytes.byteLength);
    const kind = view.getUint32(BYTES_HEADER.kind, true);
    const dataLength = view.getUint32(BYTES_HEADER.dataLength, true);
    if (kind !== RESPONSE_JSON || BYTES_HEADER.bytes + dataLength !== bytes.byteLength) {
        throw new PdfPageOpsNativeError('invalid-request', 'evb-pdf-page-ops returned an unexpected response kind');
    }
    return textDecoder.decode(bytes.subarray(BYTES_HEADER.bytes, BYTES_HEADER.bytes + dataLength));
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

function readPagesFile(filePath: string, maxItems: number): number[] {
    const raw = readBoundedSidecarBytes(filePath, 'page selection file');
    const text = textDecoder.decode(raw);
    const pages: number[] = [];
    const lines = text.split(/\r?\n/u);
    for (let index = 0; index < lines.length; index += 1) {
        const trimmed = lines[index]!.trim();
        if (trimmed.length === 0) {
            continue;
        }
        const dashIndex = trimmed.indexOf('-');
        const firstText = dashIndex >= 0 ? trimmed.slice(0, dashIndex).trim() : trimmed;
        const lastText = dashIndex >= 0 ? trimmed.slice(dashIndex + 1).trim() : trimmed;
        if (!/^\d+$/u.test(firstText) || !/^\d+$/u.test(lastText)) {
            throw new PdfPageOpsNativeError('invalid-request', `Invalid page number on line ${index + 1}`);
        }
        const first = Number(firstText);
        const last = Number(lastText);
        if (!Number.isSafeInteger(first) || !Number.isSafeInteger(last) || first <= 0 || last < first || last > 0xffff_ffff) {
            throw new PdfPageOpsNativeError('invalid-request', `Invalid page number on line ${index + 1}`);
        }
        for (let page = first; page <= last; page += 1) {
            if (pages.length >= maxItems) {
                throw new PdfPageOpsNativeError('too-large', `Page selection exceeds the ${maxItems}-item admission ceiling`);
            }
            pages.push(page);
        }
    }
    if (pages.length === 0) {
        throw new PdfPageOpsNativeError('invalid-request', 'At least one page must be selected');
    }
    return pages;
}

function readPasswordFileBytes(filePath: string): Uint8Array {
    const raw = readBoundedSidecarBytes(filePath, 'PDF password', MAX_PASSWORD_FILE_BYTES);
    let text = textDecoder.decode(raw);
    if (text.endsWith('\n')) {
        text = text.slice(0, -1);
        if (text.endsWith('\r')) {
            text = text.slice(0, -1);
        }
    }
    return textEncoder.encode(text);
}

interface IParsedCliArgs {
    command: string;
    inputPath: string;
    outputPath?: string;
    sources: string[];
    afterPage?: number;
    pagesFile?: string;
    pagesCsv?: string;
    pagesRange?: string;
    requestJson?: string;
    mutationsFile?: string;
    identityBindingsFile?: string;
    passwordFile?: string;
    metadataFile?: string;
    instructionsFile?: string;
    modifiedAt?: string;
    pageNumber?: number;
    top?: number;
    bottom?: number;
    left?: number;
    right?: number;
    physical: boolean;
    append: boolean;
    appendInPlace: boolean;
    metadataOnly: boolean;
    strict: boolean;
    withMarkers: boolean;
    markersOnly: boolean;
    withEvbOcrText: boolean;
    stripEvbOcrIncrement: boolean;
    sessionId?: number;
    closeSession?: number;
    viewMode?: string;
    orientation?: string;
    backgroundOutputPath?: string;
    foregroundOutputPath?: string;
    selectionMaskOutputPath?: string;
    backgroundFormat?: 'png' | 'ppm';
    keepPartials: boolean;
}

function parseNonNegativeFloatFlag(flag: string, raw: string): number {
    const value = Number(raw);
    if (!Number.isFinite(value) || value < 0) {
        throw new PdfPageOpsNativeError('invalid-request', `Invalid ${flag} value: ${raw}`);
    }
    return value;
}

function parseDesktopPageOpsCliArgs(args: readonly string[]): IParsedCliArgs {
    if (args.length === 0) {
        throw new PdfPageOpsNativeError('invalid-request', 'Missing command');
    }
    const command = args[0]!;
    let inputPath: string | undefined;
    let outputPath: string | undefined;
    const sources: string[] = [];
    let afterPage: number | undefined;
    let pagesFile: string | undefined;
    let pagesCsv: string | undefined;
    let pagesRange: string | undefined;
    let requestJson: string | undefined;
    let mutationsFile: string | undefined;
    let identityBindingsFile: string | undefined;
    let passwordFile: string | undefined;
    let metadataFile: string | undefined;
    let instructionsFile: string | undefined;
    let modifiedAt: string | undefined;
    let pageNumber: number | undefined;
    let top: number | undefined;
    let bottom: number | undefined;
    let left: number | undefined;
    let right: number | undefined;
    let physical = false;
    let append = false;
    let appendInPlace = false;
    let metadataOnly = false;
    let strict = false;
    let withMarkers = false;
    let markersOnly = false;
    let withEvbOcrText = false;
    let stripEvbOcrIncrement = false;
    let sessionId: number | undefined;
    let closeSession: number | undefined;
    let viewMode: string | undefined;
    let orientation: string | undefined;
    let backgroundOutputPath: string | undefined;
    let foregroundOutputPath: string | undefined;
    let selectionMaskOutputPath: string | undefined;
    let backgroundFormat: 'png' | 'ppm' | undefined;
    let keepPartials = false;

    const nextValue = (flag: string, index: number) => {
        if (index + 1 >= args.length) {
            throw new PdfPageOpsNativeError('invalid-request', `Missing ${flag} value`);
        }
        return args[index + 1]!;
    };

    for (let i = 1; i < args.length; i += 1) {
        const arg = args[i]!;
        switch (arg) {
            case '--input':
                inputPath = nextValue(arg, i);
                i += 1;
                break;
            case '--output':
                outputPath = nextValue(arg, i);
                i += 1;
                break;
            case '--source':
                sources.push(nextValue(arg, i));
                i += 1;
                break;
            case '--after-page': {
                const raw = nextValue(arg, i);
                const parsedValue = Number(raw);
                if (!/^\d+$/u.test(raw) || !Number.isSafeInteger(parsedValue) || parsedValue < 0 || parsedValue > MAX_U32) {
                    throw new PdfPageOpsNativeError('invalid-request', `Invalid --after-page value: ${raw}`);
                }
                afterPage = parsedValue;
                i += 1;
                break;
            }
            case '--pages-file':
                pagesFile = nextValue(arg, i);
                i += 1;
                break;
            case '--pages':
                if (command !== 'inspect-scan-cleanup-pdf') {
                    throw new PdfPageOpsNativeError('invalid-request', '--pages is only valid for inspect-scan-cleanup-pdf');
                }
                pagesCsv = nextValue(arg, i);
                i += 1;
                break;
            case '--pages-range':
                if (command !== 'inspect-scan-cleanup-pdf') {
                    throw new PdfPageOpsNativeError('invalid-request', '--pages-range is only valid for inspect-scan-cleanup-pdf');
                }
                pagesRange = nextValue(arg, i);
                i += 1;
                break;
            case '--request-json':
                if (command !== 'extract-mrc-layer' && command !== 'render-scan-cleanup-raster' && command !== 'extract-mrc-decoded') {
                    throw new PdfPageOpsNativeError(
                        'invalid-request',
                        '--request-json is only valid for extract-mrc-layer, render-scan-cleanup-raster, and extract-mrc-decoded',
                    );
                }
                requestJson = nextValue(arg, i);
                i += 1;
                break;
            case '--background-output':
                if (command !== 'extract-mrc-decoded') {
                    throw new PdfPageOpsNativeError('invalid-request', '--background-output is only valid for extract-mrc-decoded');
                }
                backgroundOutputPath = nextValue(arg, i);
                i += 1;
                break;
            case '--foreground-output':
                if (command !== 'extract-mrc-decoded') {
                    throw new PdfPageOpsNativeError('invalid-request', '--foreground-output is only valid for extract-mrc-decoded');
                }
                foregroundOutputPath = nextValue(arg, i);
                i += 1;
                break;
            case '--selection-mask-output':
                if (command !== 'extract-mrc-decoded') {
                    throw new PdfPageOpsNativeError('invalid-request', '--selection-mask-output is only valid for extract-mrc-decoded');
                }
                selectionMaskOutputPath = nextValue(arg, i);
                i += 1;
                break;
            case '--background-format': {
                if (command !== 'extract-mrc-decoded') {
                    throw new PdfPageOpsNativeError('invalid-request', '--background-format is only valid for extract-mrc-decoded');
                }
                const rawFormat = nextValue(arg, i);
                if (rawFormat !== 'png' && rawFormat !== 'ppm') {
                    throw new PdfPageOpsNativeError('invalid-request', `Invalid --background-format value: ${rawFormat}`);
                }
                backgroundFormat = rawFormat;
                i += 1;
                break;
            }
            case '--keep-partials':
                if (command !== 'extract-mrc-decoded' && command !== 'render-scan-cleanup-raster') {
                    throw new PdfPageOpsNativeError(
                        'invalid-request',
                        '--keep-partials is only valid for render-scan-cleanup-raster and extract-mrc-decoded',
                    );
                }
                keepPartials = true;
                break;
            case '--mutations-file':
                mutationsFile = nextValue(arg, i);
                i += 1;
                break;
            case '--identity-bindings-file':
                identityBindingsFile = nextValue(arg, i);
                i += 1;
                break;
            case '--password-file':
                if (command !== 'decrypt') {
                    throw new PdfPageOpsNativeError('invalid-request', '--password-file is only valid for decrypt');
                }
                passwordFile = nextValue(arg, i);
                i += 1;
                break;
            case '--metadata-file':
                metadataFile = nextValue(arg, i);
                i += 1;
                break;
            case '--instructions-file':
                instructionsFile = nextValue(arg, i);
                i += 1;
                break;
            case '--modified-at':
                modifiedAt = nextValue(arg, i);
                i += 1;
                break;
            case '--page':
            case '--page-number': {
                const raw = nextValue(arg, i);
                const parsedValue = Number(raw);
                if (!/^\d+$/u.test(raw) || !Number.isSafeInteger(parsedValue) || parsedValue <= 0 || parsedValue > MAX_U32) {
                    throw new PdfPageOpsNativeError('invalid-request', 'Page number must be a positive 32-bit integer');
                }
                pageNumber = parsedValue;
                i += 1;
                break;
            }
            case '--top':
                top = parseNonNegativeFloatFlag(arg, nextValue(arg, i));
                i += 1;
                break;
            case '--bottom':
                bottom = parseNonNegativeFloatFlag(arg, nextValue(arg, i));
                i += 1;
                break;
            case '--left':
                left = parseNonNegativeFloatFlag(arg, nextValue(arg, i));
                i += 1;
                break;
            case '--right':
                right = parseNonNegativeFloatFlag(arg, nextValue(arg, i));
                i += 1;
                break;
            case '--physical':
                physical = true;
                break;
            case '--annotation-ownership-cache':
                if (command !== 'save-mutations') {
                    throw new PdfPageOpsNativeError('invalid-request', `Unknown argument: ${arg}`);
                }
                nextValue(arg, i);
                i += 1;
                break;
            case '--qpdf':
            case '--qpdf-path':
                // Accepted for CLI compatibility; WASM does not invoke native qpdf.
                nextValue(arg, i);
                i += 1;
                break;
            case '--with-evb-ocr-text':
                withEvbOcrText = true;
                break;
            case '--strip-evb-ocr-increment':
                stripEvbOcrIncrement = true;
                break;
            case '--session-id': {
                if (
                    command !== 'ocr-text-visibility' &&
                    command !== 'inspect-scan-cleanup-pdf' &&
                    command !== 'render-scan-cleanup-raster' &&
                    command !== 'extract-mrc-decoded'
                ) {
                    throw new PdfPageOpsNativeError(
                        'invalid-request',
                        '--session-id is only valid for ocr-text-visibility, inspect-scan-cleanup-pdf, render-scan-cleanup-raster, and extract-mrc-decoded',
                    );
                }
                const raw = nextValue(arg, i);
                const parsedValue = Number(raw);
                if (!/^\d+$/u.test(raw) || !Number.isSafeInteger(parsedValue) || parsedValue <= 0 || parsedValue > MAX_U32) {
                    throw new PdfPageOpsNativeError('invalid-request', `Invalid --session-id value: ${raw}`);
                }
                sessionId = parsedValue;
                i += 1;
                break;
            }
            case '--close-session': {
                if (
                    command !== 'ocr-text-visibility' &&
                    command !== 'inspect-scan-cleanup-pdf' &&
                    command !== 'render-scan-cleanup-raster' &&
                    command !== 'extract-mrc-decoded'
                ) {
                    throw new PdfPageOpsNativeError(
                        'invalid-request',
                        '--close-session is only valid for ocr-text-visibility, inspect-scan-cleanup-pdf, render-scan-cleanup-raster, and extract-mrc-decoded',
                    );
                }
                const raw = nextValue(arg, i);
                const parsedValue = Number(raw);
                if (!/^\d+$/u.test(raw) || !Number.isSafeInteger(parsedValue) || parsedValue <= 0 || parsedValue > MAX_U32) {
                    throw new PdfPageOpsNativeError('invalid-request', `Invalid --close-session value: ${raw}`);
                }
                closeSession = parsedValue;
                i += 1;
                break;
            }
            case '--append':
                append = true;
                break;
            case '--append-in-place':
                appendInPlace = true;
                break;
            case '--metadata-only':
                metadataOnly = true;
                break;
            case '--strict':
                strict = true;
                break;
            case '--with-markers':
                withMarkers = true;
                break;
            case '--markers-only':
                markersOnly = true;
                break;
            case '--view-mode':
                viewMode = nextValue(arg, i);
                i += 1;
                break;
            case '--orientation':
                orientation = nextValue(arg, i);
                i += 1;
                break;
            default:
                throw new PdfPageOpsNativeError('invalid-request', `Unknown argument: ${arg}`);
        }
    }

    if (metadataOnly && command !== 'page-sizes') {
        throw new PdfPageOpsNativeError('invalid-request', '--metadata-only is only valid for page-sizes');
    }
    if (strict && command !== 'pdf-conformance' && command !== 'conformance') {
        throw new PdfPageOpsNativeError('invalid-request', '--strict is only valid for pdf-conformance');
    }
    if (withMarkers && command !== 'pdf-conformance' && command !== 'conformance') {
        throw new PdfPageOpsNativeError('invalid-request', '--with-markers is only valid for pdf-conformance');
    }
    if (markersOnly && command !== 'pdf-conformance' && command !== 'conformance') {
        throw new PdfPageOpsNativeError('invalid-request', '--markers-only is only valid for pdf-conformance');
    }
    if (markersOnly && (strict || withMarkers)) {
        throw new PdfPageOpsNativeError('invalid-request', '--markers-only cannot be combined with --strict or --with-markers');
    }
    if (appendInPlace && (!append || command !== 'save-mutations')) {
        throw new PdfPageOpsNativeError('invalid-request', '--append-in-place requires --append on save-mutations');
    }
    if (sources.length > 1 && command !== 'merge-pages') {
        throw new PdfPageOpsNativeError('invalid-request', '--source is repeatable only for merge-pages');
    }
    if (identityBindingsFile !== undefined && command !== 'save-mutations') {
        throw new PdfPageOpsNativeError('invalid-request', '--identity-bindings-file is only valid for save-mutations');
    }
    if (!inputPath && closeSession === undefined) {
        throw new PdfPageOpsNativeError('invalid-request', 'Missing --input value');
    }

    return {
        command,
        inputPath: inputPath ?? '',
        ...(outputPath === undefined ? {} : {outputPath}),
        sources,
        ...(afterPage === undefined ? {} : {afterPage}),
        ...(pagesFile === undefined ? {} : {pagesFile}),
        ...(pagesCsv === undefined ? {} : {pagesCsv}),
        ...(pagesRange === undefined ? {} : {pagesRange}),
        ...(requestJson === undefined ? {} : {requestJson}),
        ...(mutationsFile === undefined ? {} : {mutationsFile}),
        ...(identityBindingsFile === undefined ? {} : {identityBindingsFile}),
        ...(passwordFile === undefined ? {} : {passwordFile}),
        ...(metadataFile === undefined ? {} : {metadataFile}),
        ...(instructionsFile === undefined ? {} : {instructionsFile}),
        ...(modifiedAt === undefined ? {} : {modifiedAt}),
        ...(pageNumber === undefined ? {} : {pageNumber}),
        ...(top === undefined ? {} : {top}),
        ...(bottom === undefined ? {} : {bottom}),
        ...(left === undefined ? {} : {left}),
        ...(right === undefined ? {} : {right}),
        physical,
        append,
        appendInPlace,
        metadataOnly,
        strict,
        withMarkers,
        markersOnly,
        withEvbOcrText,
        stripEvbOcrIncrement,
        ...(sessionId === undefined ? {} : {sessionId}),
        ...(closeSession === undefined ? {} : {closeSession}),
        ...(viewMode === undefined ? {} : {viewMode}),
        ...(orientation === undefined ? {} : {orientation}),
        ...(backgroundOutputPath === undefined ? {} : {backgroundOutputPath}),
        ...(foregroundOutputPath === undefined ? {} : {foregroundOutputPath}),
        ...(selectionMaskOutputPath === undefined ? {} : {selectionMaskOutputPath}),
        ...(backgroundFormat === undefined ? {} : {backgroundFormat}),
        keepPartials,
    };
}

function requireOutputPath(parsed: IParsedCliArgs): string {
    if (!parsed.outputPath) {
        throw new PdfPageOpsNativeError('invalid-request', 'Missing --output value');
    }
    return parsed.outputPath;
}

function requireFlag(value: string | undefined, flag: string): string {
    if (value === undefined) {
        throw new PdfPageOpsNativeError('invalid-request', `Missing ${flag} value`);
    }
    return value;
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
            if (i === 0) {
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
                exclusive: options.exclusive === true,
                createdBySink: false,
                originalLen: inPlace ? source0Len : 0,
                baseSourceLen: options.lazyAppendBase ? source0Len : 0,
                baseCopied: inPlace,
                writtenAny: false,
                maxLen: inPlace ? source0Len : 0,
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

        if (sink && sink.fd !== null) {
            if (commitOutput && sink.writtenAny) {
                fsyncSync(sink.fd);
            } else if (sink.inPlace) {
                ftruncateSync(sink.fd, sink.originalLen);
            }
            closeSync(sink.fd);
            sink.fd = null;
        }

        // Close all open source descriptors BEFORE renaming so Windows permits
        // replacing an output path that aliases one of the inputs.
        for (const entry of sources.splice(0)) {
            if (entry.fd !== null) {
                closeSync(entry.fd);
            }
        }
        extraOpenOrder.length = 0;

        if (sink && !sink.inPlace) {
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
            if (entry.fd !== null) {
                try {
                    closeSync(entry.fd);
                } catch {
                    // Ignore close error during rollback.
                }
            }
        }
        extraOpenOrder.length = 0;
        if (sink && !sink.inPlace && !committed && sink.createdBySink) {
            unlinkBestEffortSync(sink.path);
        }
        throw error;
    }
}

function buildSaveMutationsPayloadBytes(
    mutationsFilePath: string,
    modifiedAt: string,
    firstImageSourceIndex: number,
): {
    payloadBytes: Uint8Array;
    placedImageSources: string[];
} {
    const raw = readBoundedSidecarBytes(mutationsFilePath, 'native mutations');
    let parsed: unknown;
    try {
        parsed = JSON.parse(textDecoder.decode(raw));
    } catch (error) {
        throw new PdfPageOpsNativeError(
            'invalid-request',
            `Invalid native mutations JSON: ${error instanceof Error ? error.message : String(error)}`,
        );
    }
    if (!parsed || typeof parsed !== 'object' || Array.isArray(parsed)) {
        throw new PdfPageOpsNativeError('invalid-request', 'Native mutations payload must be a JSON object');
    }
    const payload = {...(parsed as Record<string, unknown>)};
    const placedImageSources: string[] = [];
    if (Array.isArray(payload.placedImages)) {
        payload.placedImages = payload.placedImages.map((entry: unknown) => {
            if (!entry || typeof entry !== 'object' || Array.isArray(entry)) {
                return entry;
            }
            const record = {...(entry as Record<string, unknown>)};
            if (typeof record.bytesPath === 'string' && record.bytesPath.length > 0 && record.bytesBase64 === undefined) {
                // Pass placed-image sidecars as out-of-band host sources so raw
                // bytes bypass base64 inflation and the 256 MiB JSON ceiling;
                // Rust checks per-image and aggregate limits before reading.
                const sourceIndex = firstImageSourceIndex + placedImageSources.length;
                placedImageSources.push(record.bytesPath);
                record.bytesSourceIndex = sourceIndex;
                delete record.bytesPath;
            }
            return record;
        });
    }
    payload.modifiedAt = modifiedAt;
    return {
        payloadBytes: textEncoder.encode(JSON.stringify(payload)),
        placedImageSources,
    };
}

function evictScanCleanupSession(runner: IPdfPageOpsWasmRunner, id: number): void {
    const evictRequest = encodeFileRequest({
        operation: OPERATION_CODES.inspectScanCleanupPdfFile,
        sourceCount: 0,
        afterPage: id,
        tail: textEncoder.encode('close'),
    });
    const emptyIo: IHostIoContext = {
        sources: [],
        extraOpenOrder: [],
        sink: null,
        memory: null,
    };
    try {
        runner.runFileRequest(evictRequest, emptyIo);
    } catch {
        runner.dispose();
    } finally {
        runner.setScanCleanupSessionIdentity?.(id, null);
    }
}

function ensureScanCleanupSessionFresh(runner: IPdfPageOpsWasmRunner, sessionId: number | undefined, fdIdentity: string | null): void {
    if (sessionId === undefined) {
        return;
    }
    const cachedIdentity = runner.getScanCleanupSessionIdentity?.(sessionId);
    if (cachedIdentity !== undefined && cachedIdentity !== fdIdentity) {
        evictScanCleanupSession(runner, sessionId);
    }
}

function rewriteIndexedSourceInstructions(
    instructionsFilePath: string,
    label: string,
    pagePathField: 'source' | 'replacement',
): {
    extraSources: string[];
    payloadBytes: Uint8Array;
} {
    const raw = readBoundedSidecarBytes(instructionsFilePath, label);
    let parsed: unknown;
    try {
        parsed = JSON.parse(textDecoder.decode(raw));
    } catch (error) {
        throw new PdfPageOpsNativeError(
            'invalid-request',
            `Invalid ${label} JSON: ${error instanceof Error ? error.message : String(error)}`,
        );
    }
    if (!parsed || typeof parsed !== 'object' || Array.isArray(parsed)) {
        throw new PdfPageOpsNativeError('invalid-request', `${label} must be a JSON object`);
    }
    const obj = {...(parsed as Record<string, unknown>)};
    const extraSources: string[] = [];
    const pathToIndex = new Map<string, number>();
    if (Array.isArray(obj.pages)) {
        obj.pages = obj.pages.map((entry: unknown) => {
            if (!entry || typeof entry !== 'object' || Array.isArray(entry)) {
                return entry;
            }
            const record = {...(entry as Record<string, unknown>)};
            const filePath = record[pagePathField];
            if (typeof filePath === 'string') {
                let index = pathToIndex.get(filePath);
                if (index === undefined) {
                    index = extraSources.length;
                    pathToIndex.set(filePath, index);
                    extraSources.push(filePath);
                }
                record[pagePathField] = index;
            }
            return record;
        });
    }
    return {
        extraSources,
        payloadBytes: textEncoder.encode(JSON.stringify(obj)),
    };
}

function okResult(stdout = ''): IPageOpsProcessResult {
    return {
        stdout,
        stderr: '',
        exitCode: 0,
    };
}

function writeDecryptReceiptSync(outputPath: string, reportJson: string, rewritten: boolean) {
    try {
        atomicWriteFileSync(`${outputPath}.decrypt.json`, reportJson);
    } catch (error) {
        // The plaintext PDF and its receipt form one result; do not leave a
        // published plaintext working copy behind when writing its receipt fails.
        if (rewritten) {
            unlinkBestEffortSync(outputPath);
        }
        throw error;
    }
}

export interface IExecuteDesktopPageOpsOptions {
    stagedOutputPath?: string;
    stagedOutputPaths?: string[];
}

function dispatchDesktopPageOpsCommand(
    runner: IPdfPageOpsWasmRunner,
    args: readonly string[],
    hostOptions: IExecuteDesktopPageOpsOptions,
): IPageOpsProcessResult {
    const parsed = parseDesktopPageOpsCliArgs(args);
    const stagedOutputPath = hostOptions.stagedOutputPath;
    switch (parsed.command) {
        case 'delete-pages':
        case 'extract-pages':
        case 'reorder-pages':
        case 'insert-pages':
        case 'merge-pages': {
            const outputPath = requireOutputPath(parsed);
            const pages =
                parsed.command === 'delete-pages' || parsed.command === 'extract-pages' || parsed.command === 'reorder-pages'
                    ? readPagesFile(requireFlag(parsed.pagesFile, '--pages-file'), MAX_PATH_INPUT_PDF_PAGES)
                    : [];
            if (parsed.command === 'insert-pages' && parsed.afterPage === undefined) {
                throw new PdfPageOpsNativeError('invalid-request', 'Missing --after-page value');
            }
            const afterPage = parsed.command === 'insert-pages' ? parsed.afterPage! : 0;
            const operation =
                parsed.command === 'delete-pages'
                    ? OPERATION_CODES.deletePages
                    : parsed.command === 'extract-pages'
                      ? OPERATION_CODES.extractPages
                      : parsed.command === 'reorder-pages'
                        ? OPERATION_CODES.reorderPages
                        : parsed.command === 'insert-pages'
                          ? OPERATION_CODES.insertPages
                          : OPERATION_CODES.mergePages;
            const sourcePaths = [parsed.inputPath, ...parsed.sources];
            return withHostFiles(
                {
                    sourcePaths,
                    outputPath,
                    ...(stagedOutputPath === undefined ? {} : {stagedOutputPath}),
                },
                (io) => {
                    const editRequest = encodeFileRequest({
                        operation,
                        sourceCount: sourcePaths.length,
                        afterPage,
                        pages,
                    });
                    decodeWrittenResponse(runner.runFileRequest(editRequest, io));
                    // Verify the staged output immediately on the same WASM instance.
                    const verifyRequest = encodeFileRequest({
                        operation: OPERATION_CODES.verifyWritten,
                        sourceCount: 0,
                    });
                    decodeWrittenResponse(runner.runFileRequest(verifyRequest, io));
                    return {
                        result: okResult(),
                        commitOutput: true,
                    };
                },
            );
        }

        case 'save-mutations': {
            const outputPath = requireOutputPath(parsed);
            if (parsed.appendInPlace && parsed.inputPath !== outputPath) {
                throw new PdfPageOpsNativeError(
                    'invalid-request',
                    'In-place native mutation append requires identical input and output paths',
                );
            }
            const mutationsFile = requireFlag(parsed.mutationsFile, '--mutations-file');
            const modifiedAt = requireFlag(parsed.modifiedAt, '--modified-at');
            const hasAppearanceSource = parsed.sources.length > 0;
            const firstImageSourceIndex = hasAppearanceSource ? 2 : 1;
            const {payloadBytes: tail, placedImageSources} = buildSaveMutationsPayloadBytes(
                mutationsFile,
                modifiedAt,
                firstImageSourceIndex,
            );
            const sourcePaths = [parsed.inputPath, ...parsed.sources, ...placedImageSources];
            const inPlace = parsed.appendInPlace;
            const reportText = withHostFiles(
                {
                    sourcePaths,
                    outputPath,
                    ...(stagedOutputPath === undefined ? {} : {stagedOutputPath}),
                    inPlace,
                    lazyAppendBase: !inPlace,
                    verifyWitness: true,
                },
                (io) => {
                    const request = encodeFileRequest({
                        operation: OPERATION_CODES.saveMutationsReported,
                        sourceCount: sourcePaths.length,
                        afterPage: hasAppearanceSource ? 1 : 0,
                        tail,
                    });
                    const written = decodeWrittenResponse(runner.runFileRequest(request, io));
                    return {
                        result: textDecoder.decode(written.trailing),
                        commitOutput: true,
                    };
                },
            );
            if (parsed.identityBindingsFile !== undefined) {
                atomicWriteFileSync(parsed.identityBindingsFile, reportText);
            }
            return okResult();
        }

        case 'parse-annotations': {
            const outputPath = requireOutputPath(parsed);
            const modifiedAt = requireFlag(parsed.modifiedAt, '--modified-at');
            const pages = parsed.pagesFile === undefined ? [] : readPagesFile(parsed.pagesFile, MAX_COLLECTION_ITEMS);
            return withHostFiles(
                {
                    sourcePaths: [parsed.inputPath],
                    outputPath,
                    ...(stagedOutputPath === undefined ? {} : {stagedOutputPath}),
                    forbidOutputAliasingInput: true,
                },
                (io) => {
                    const request = encodeFileRequest({
                        operation: OPERATION_CODES.parseAnnotationsToSink,
                        sourceCount: 1,
                        pages,
                        tail: textEncoder.encode(modifiedAt),
                    });
                    decodeWrittenResponse(runner.runFileRequest(request, io));
                    return {
                        result: okResult(),
                        commitOutput: true,
                    };
                },
            );
        }

        case 'annotation-index':
        case 'annotation-name-index': {
            const outputPath = requireOutputPath(parsed);
            return withHostFiles(
                {
                    sourcePaths: [parsed.inputPath],
                    outputPath,
                    ...(stagedOutputPath === undefined ? {} : {stagedOutputPath}),
                    forbidOutputAliasingInput: true,
                },
                (io) => {
                    const request = encodeFileRequest({
                        operation: OPERATION_CODES.annotationNameIndex,
                        sourceCount: 1,
                    });
                    decodeWrittenResponse(runner.runFileRequest(request, io));
                    return {
                        result: okResult(),
                        commitOutput: true,
                    };
                },
            );
        }

        case 'embedded-shape-index':
        case 'shape-index': {
            const outputPath = requireOutputPath(parsed);
            return withHostFiles(
                {
                    sourcePaths: [parsed.inputPath],
                    outputPath,
                    ...(stagedOutputPath === undefined ? {} : {stagedOutputPath}),
                    forbidOutputAliasingInput: true,
                },
                (io) => {
                    const request = encodeFileRequest({
                        operation: OPERATION_CODES.embeddedShapeIndex,
                        sourceCount: 1,
                    });
                    decodeWrittenResponse(runner.runFileRequest(request, io));
                    return {
                        result: okResult(),
                        commitOutput: true,
                    };
                },
            );
        }

        case 'page-sizes': {
            const outputPath = requireOutputPath(parsed);
            return withHostFiles(
                {
                    sourcePaths: [parsed.inputPath],
                    outputPath,
                    ...(stagedOutputPath === undefined ? {} : {stagedOutputPath}),
                    forbidOutputAliasingInput: true,
                },
                (io) => {
                    const request = encodeFileRequest({
                        operation: OPERATION_CODES.readPageSizesSidecar,
                        sourceCount: 1,
                        afterPage: parsed.metadataOnly ? 1 : 0,
                    });
                    decodeWrittenResponse(runner.runFileRequest(request, io));
                    return {
                        result: okResult(),
                        commitOutput: true,
                    };
                },
            );
        }

        case 'crop': {
            const outputPath = requireOutputPath(parsed);
            const pages = readPagesFile(requireFlag(parsed.pagesFile, '--pages-file'), MAX_PATH_INPUT_PDF_PAGES);
            if (parsed.top === undefined || parsed.bottom === undefined || parsed.left === undefined || parsed.right === undefined) {
                throw new PdfPageOpsNativeError('invalid-request', 'crop requires --top, --bottom, --left, and --right');
            }
            const tail = textEncoder.encode(
                JSON.stringify({
                    top: parsed.top,
                    bottom: parsed.bottom,
                    left: parsed.left,
                    right: parsed.right,
                }),
            );
            return withHostFiles(
                {
                    sourcePaths: [parsed.inputPath],
                    outputPath,
                    ...(stagedOutputPath === undefined ? {} : {stagedOutputPath}),
                    lazyAppendBase: true,
                    verifyWitness: true,
                },
                (io) => {
                    const request = encodeFileRequest({
                        operation: OPERATION_CODES.cropFile,
                        sourceCount: 1,
                        afterPage: parsed.physical ? 1 : 0,
                        pages,
                        tail,
                    });
                    decodeWrittenResponse(runner.runFileRequest(request, io));
                    return {
                        result: okResult(),
                        commitOutput: true,
                    };
                },
            );
        }

        case 'remove-crop': {
            const outputPath = requireOutputPath(parsed);
            const pages = readPagesFile(requireFlag(parsed.pagesFile, '--pages-file'), MAX_PATH_INPUT_PDF_PAGES);
            return withHostFiles(
                {
                    sourcePaths: [parsed.inputPath],
                    outputPath,
                    ...(stagedOutputPath === undefined ? {} : {stagedOutputPath}),
                    lazyAppendBase: true,
                    verifyWitness: true,
                },
                (io) => {
                    const request = encodeFileRequest({
                        operation: OPERATION_CODES.removeCropFile,
                        sourceCount: 1,
                        pages,
                    });
                    decodeWrittenResponse(runner.runFileRequest(request, io));
                    return {
                        result: okResult(),
                        commitOutput: true,
                    };
                },
            );
        }

        case 'page-geometry':
        case 'get-page-geometry': {
            if (parsed.outputPath !== undefined) {
                throw new PdfPageOpsNativeError('invalid-request', `${parsed.command} prints its result on stdout and takes no --output`);
            }
            if (parsed.pageNumber === undefined) {
                throw new PdfPageOpsNativeError('invalid-request', 'Missing --page value');
            }
            return withHostFiles({sourcePaths: [parsed.inputPath]}, (io) => {
                const request = encodeFileRequest({
                    operation: OPERATION_CODES.getPageGeometry,
                    sourceCount: 1,
                    pages: [parsed.pageNumber!],
                });
                return {
                    result: okResult(decodeJsonResponse(runner.runFileRequest(request, io))),
                    commitOutput: false,
                };
            });
        }

        case 'read-document-catalog': {
            if (parsed.outputPath !== undefined) {
                throw new PdfPageOpsNativeError(
                    'invalid-request',
                    'read-document-catalog prints its result on stdout and takes no --output',
                );
            }
            const tail = parsed.mutationsFile === undefined ? undefined : readBoundedSidecarBytes(parsed.mutationsFile, 'native mutations');
            return withHostFiles({sourcePaths: [parsed.inputPath]}, (io) => {
                const request = encodeFileRequest({
                    operation: OPERATION_CODES.readCatalog,
                    sourceCount: 1,
                    ...(tail === undefined ? {} : {tail}),
                });
                return {
                    result: okResult(decodeJsonResponse(runner.runFileRequest(request, io))),
                    commitOutput: false,
                };
            });
        }

        case 'pdf-conformance':
        case 'conformance': {
            if (parsed.outputPath !== undefined) {
                throw new PdfPageOpsNativeError('invalid-request', `${parsed.command} prints its result on stdout and takes no --output`);
            }
            return withHostFiles({sourcePaths: [parsed.inputPath]}, (io) => {
                const flags =
                    (parsed.strict ? CONFORMANCE_FLAG_STRICT : 0) |
                    (parsed.withMarkers ? CONFORMANCE_FLAG_WITH_MARKERS : 0) |
                    (parsed.markersOnly ? CONFORMANCE_FLAG_MARKERS_ONLY : 0);
                const request = encodeFileRequest({
                    operation: OPERATION_CODES.conformance,
                    afterPage: flags,
                    sourceCount: 1,
                });
                return {
                    result: okResult(decodeJsonResponse(runner.runFileRequest(request, io))),
                    commitOutput: false,
                };
            });
        }

        case 'append-admission': {
            if (parsed.outputPath !== undefined) {
                throw new PdfPageOpsNativeError('invalid-request', 'append-admission prints its result on stdout and takes no --output');
            }
            return withHostFiles({sourcePaths: [parsed.inputPath]}, (io) => {
                const request = encodeFileRequest({
                    operation: OPERATION_CODES.appendAdmission,
                    sourceCount: 1,
                    // `afterPage: 1` selects desktop append-admission policy (with `reason`).
                    afterPage: 1,
                });
                return {
                    result: okResult(decodeJsonResponse(runner.runFileRequest(request, io))),
                    commitOutput: false,
                };
            });
        }

        case 'repair-page-tree': {
            const outputPath = requireOutputPath(parsed);
            if (sameFileSync(parsed.inputPath, outputPath)) {
                throw new PdfPageOpsNativeError('invalid-request', 'repair-page-tree requires a distinct --output path');
            }
            return withHostFiles(
                {
                    sourcePaths: [parsed.inputPath],
                    outputPath,
                    ...(stagedOutputPath === undefined ? {} : {stagedOutputPath}),
                    lazyAppendBase: true,
                    verifyWitness: true,
                },
                (io) => {
                    const request = encodeFileRequest({
                        operation: OPERATION_CODES.repairPageTreeFile,
                        sourceCount: 1,
                    });
                    decodeWrittenResponse(runner.runFileRequest(request, io));
                    return {
                        result: okResult(),
                        commitOutput: true,
                    };
                },
            );
        }

        case 'decrypt': {
            const outputPath = requireOutputPath(parsed);
            const tail = parsed.passwordFile === undefined ? undefined : readPasswordFileBytes(parsed.passwordFile);
            const {reportJson, rewritten} = withHostFiles(
                {
                    sourcePaths: [parsed.inputPath],
                    outputPath,
                    ...(stagedOutputPath === undefined ? {} : {stagedOutputPath}),
                },
                (io) => {
                    const request = encodeFileRequest({
                        operation: OPERATION_CODES.decryptFile,
                        sourceCount: 1,
                        ...(tail === undefined ? {} : {tail}),
                    });
                    const json = decodeJsonResponse(runner.runFileRequest(request, io));
                    const parsedReport = JSON.parse(json) as {outcome?: unknown};
                    const isRewritten = parsedReport.outcome === 'rewritten';
                    return {
                        result: {
                            reportJson: json,
                            rewritten: isRewritten,
                        },
                        commitOutput: isRewritten,
                    };
                },
            );
            writeDecryptReceiptSync(outputPath, reportJson, rewritten);
            return okResult();
        }

        case 'ocr-text-visibility': {
            if (parsed.outputPath !== undefined) {
                throw new PdfPageOpsNativeError('invalid-request', 'ocr-text-visibility prints its result on stdout and takes no --output');
            }
            if (parsed.sessionId !== undefined && parsed.closeSession !== undefined) {
                throw new PdfPageOpsNativeError('invalid-request', '--session-id and --close-session cannot be combined');
            }
            const closeSession = (id: number) =>
                runner.runFileRequest(
                    encodeFileRequest({
                        operation: OPERATION_CODES.ocrTextVisibility,
                        sourceCount: 0,
                        afterPage: id,
                        tail: textEncoder.encode('close'),
                    }),
                    {sources: [], extraOpenOrder: [], sink: null, memory: null},
                );
            if (parsed.closeSession !== undefined) {
                try {
                    return okResult(decodeJsonResponse(closeSession(parsed.closeSession)));
                } finally {
                    runner.setVisibilitySessionIdentity?.(parsed.closeSession, null);
                }
            }
            const pages = readPagesFile(requireFlag(parsed.pagesFile, '--pages-file'), MAX_COLLECTION_ITEMS);
            return withHostFiles({sourcePaths: [parsed.inputPath]}, (io) => {
                const fdIdentity = io.sources[0]?.fdIdentity ?? null;
                const evictVisibilitySession = (id: number) => {
                    try {
                        closeSession(id);
                    } catch {
                        runner.dispose();
                    } finally {
                        runner.setVisibilitySessionIdentity?.(id, null);
                    }
                };
                if (parsed.sessionId !== undefined) {
                    const cachedIdentity = runner.getVisibilitySessionIdentity?.(parsed.sessionId);
                    if (cachedIdentity !== undefined && cachedIdentity !== fdIdentity) {
                        evictVisibilitySession(parsed.sessionId);
                    }
                }
                const tail = encodeOcrTextVisibilityTail(parsed);
                const request = encodeFileRequest({
                    operation: OPERATION_CODES.ocrTextVisibility,
                    sourceCount: 1,
                    ...(parsed.sessionId === undefined ? {} : {afterPage: parsed.sessionId}),
                    pages,
                    ...(tail ? {tail} : {}),
                });
                try {
                    const result = okResult(decodeJsonResponse(runner.runFileRequest(request, io)));
                    if (parsed.sessionId !== undefined) {
                        runner.setVisibilitySessionIdentity?.(parsed.sessionId, fdIdentity);
                    }
                    return {
                        result,
                        commitOutput: false,
                    };
                } catch (error) {
                    if (parsed.sessionId !== undefined) {
                        evictVisibilitySession(parsed.sessionId);
                    }
                    throw error;
                }
            });
        }

        case 'ocr-text-layer': {
            const outputPath = requireOutputPath(parsed);
            const instructionsFile = requireFlag(parsed.instructionsFile, '--instructions-file');
            const {extraSources, payloadBytes} = rewriteIndexedSourceInstructions(
                instructionsFile,
                'ocr-text-layer instructions',
                'source',
            );
            const sourcePaths = [parsed.inputPath, ...extraSources];
            return withHostFiles(
                {
                    sourcePaths,
                    outputPath,
                    ...(stagedOutputPath === undefined ? {} : {stagedOutputPath}),
                    lazyAppendBase: true,
                    verifyWitness: true,
                },
                (io) => {
                    const request = encodeFileRequest({
                        operation: OPERATION_CODES.ocrTextLayer,
                        sourceCount: sourcePaths.length,
                        // `afterPage: 1` selects desktop 64-page batched streaming onto HostSink.
                        afterPage: 1,
                        tail: payloadBytes,
                    });
                    decodeWrittenResponse(runner.runFileRequest(request, io));
                    return {
                        result: okResult(),
                        commitOutput: true,
                    };
                },
            );
        }

        case 'recompress-images': {
            const outputPath = requireOutputPath(parsed);
            const instructionsFile = requireFlag(parsed.instructionsFile, '--instructions-file');
            const tail = readBoundedSidecarBytes(instructionsFile, 'recompress-images instructions');
            return withHostFiles(
                {
                    sourcePaths: [parsed.inputPath],
                    outputPath,
                    ...(stagedOutputPath === undefined ? {} : {stagedOutputPath}),
                    lazyAppendBase: true,
                    verifyWitness: true,
                },
                (io) => {
                    const request = encodeFileRequest({
                        operation: OPERATION_CODES.recompressImagesFile,
                        sourceCount: 1,
                        tail,
                    });
                    const written = decodeWrittenResponse(runner.runFileRequest(request, io));
                    return {
                        result: okResult(textDecoder.decode(written.trailing)),
                        commitOutput: io.sink?.writtenAny === true,
                    };
                },
            );
        }

        case 'classify-page-images': {
            if (parsed.outputPath !== undefined) {
                throw new PdfPageOpsNativeError(
                    'invalid-request',
                    'classify-page-images prints its result on stdout and takes no --output',
                );
            }
            const pages = parsed.pagesFile === undefined ? [] : readPagesFile(parsed.pagesFile, MAX_COLLECTION_ITEMS);
            return withHostFiles({sourcePaths: [parsed.inputPath]}, (io) => {
                const request = encodeFileRequest({
                    operation: OPERATION_CODES.classifyPageImages,
                    sourceCount: 1,
                    pages,
                });
                return {
                    result: okResult(decodeJsonResponse(runner.runFileRequest(request, io))),
                    commitOutput: false,
                };
            });
        }

        case 'inspect-pdf-optimize': {
            if (parsed.outputPath !== undefined) {
                throw new PdfPageOpsNativeError(
                    'invalid-request',
                    'inspect-pdf-optimize prints its result on stdout and takes no --output',
                );
            }
            return withHostFiles({sourcePaths: [parsed.inputPath]}, (io) => {
                const request = encodeFileRequest({
                    operation: OPERATION_CODES.inspectPdfOptimize,
                    sourceCount: 1,
                });
                return {
                    result: okResult(decodeJsonResponse(runner.runFileRequest(request, io))),
                    commitOutput: false,
                };
            });
        }

        case 'replace-page-images': {
            const outputPath = requireOutputPath(parsed);
            const instructionsFile = requireFlag(parsed.instructionsFile, '--instructions-file');
            const {extraSources, payloadBytes} = rewriteIndexedSourceInstructions(
                instructionsFile,
                'replace-page-images instructions',
                'replacement',
            );
            const sourcePaths = [parsed.inputPath, ...extraSources];
            return withHostFiles(
                {
                    sourcePaths,
                    outputPath,
                    ...(stagedOutputPath === undefined ? {} : {stagedOutputPath}),
                    lazyAppendBase: true,
                    verifyWitness: true,
                },
                (io) => {
                    const request = encodeFileRequest({
                        operation: OPERATION_CODES.replacePageImagesFile,
                        sourceCount: sourcePaths.length,
                        tail: payloadBytes,
                    });
                    const written = decodeWrittenResponse(runner.runFileRequest(request, io));
                    return {
                        result: okResult(textDecoder.decode(written.trailing)),
                        commitOutput: io.sink?.writtenAny === true,
                    };
                },
            );
        }

        case 'split-pages': {
            const outputPath = requireOutputPath(parsed);
            const instructionsFile = requireFlag(parsed.instructionsFile, '--instructions-file');
            const tail = readBoundedSidecarBytes(instructionsFile, 'split-pages instructions');
            return withHostFiles(
                {
                    sourcePaths: [parsed.inputPath],
                    outputPath,
                    ...(stagedOutputPath === undefined ? {} : {stagedOutputPath}),
                    lazyAppendBase: true,
                    verifyWitness: true,
                },
                (io) => {
                    const request = encodeFileRequest({
                        operation: OPERATION_CODES.splitPagesFile,
                        sourceCount: 1,
                        tail,
                    });
                    const written = decodeWrittenResponse(runner.runFileRequest(request, io));
                    return {
                        result: okResult(textDecoder.decode(written.trailing)),
                        commitOutput: true,
                    };
                },
            );
        }

        case 'overlay-text': {
            const outputPath = requireOutputPath(parsed);
            const instructionsFile = requireFlag(parsed.instructionsFile, '--instructions-file');
            const sourcePath = parsed.sources[0];
            if (!sourcePath) {
                throw new PdfPageOpsNativeError('invalid-request', 'Missing --source value');
            }
            const tail = readBoundedSidecarBytes(instructionsFile, 'overlay-text instructions');
            return withHostFiles(
                {
                    sourcePaths: [parsed.inputPath, sourcePath],
                    outputPath,
                    ...(stagedOutputPath === undefined ? {} : {stagedOutputPath}),
                    lazyAppendBase: true,
                    verifyWitness: true,
                },
                (io) => {
                    const request = encodeFileRequest({
                        operation: OPERATION_CODES.overlayTextFile,
                        sourceCount: 2,
                        tail,
                    });
                    const written = decodeWrittenResponse(runner.runFileRequest(request, io));
                    return {
                        result: okResult(textDecoder.decode(written.trailing)),
                        commitOutput: true,
                    };
                },
            );
        }

        case 'print-layout': {
            const outputPath = requireOutputPath(parsed);
            if (parsed.pagesFile !== undefined) {
                throw new PdfPageOpsNativeError('invalid-request', '--pages-file is not valid for print-layout');
            }
            const viewMode = requireFlag(parsed.viewMode, '--view-mode');
            const orientation = requireFlag(parsed.orientation, '--orientation');
            return withHostFiles(
                {
                    sourcePaths: [parsed.inputPath],
                    outputPath,
                    ...(stagedOutputPath === undefined ? {} : {stagedOutputPath}),
                    lazyAppendBase: true,
                },
                (io) => {
                    const request = encodeFileRequest({
                        operation: OPERATION_CODES.printLayoutFile,
                        sourceCount: 1,
                        tail: textEncoder.encode(`${viewMode} ${orientation}`),
                    });
                    const written = decodeWrittenResponse(runner.runFileRequest(request, io));
                    return {
                        result: okResult(textDecoder.decode(written.trailing)),
                        commitOutput: written.length > 0 && io.sink?.writtenAny === true,
                    };
                },
            );
        }

        case 'text-box-appearance': {
            const outputPath = requireOutputPath(parsed);
            const metadataFile = requireFlag(parsed.metadataFile, '--metadata-file');
            const requestBytes = readBoundedSidecarBytes(parsed.inputPath, 'text box appearance request');
            const encoded = encodeStandardRequest({
                operation: OPERATION_CODES.textBoxAppearance,
                insertionData: requestBytes,
            });
            const {pdfBytes, metadataBytes} = decodeTextBoxAppearanceResponse(runner.runRawRequest(encoded));
            atomicWriteFileSync(metadataFile, metadataBytes);
            atomicWriteFileSync(outputPath, pdfBytes);
            return okResult();
        }

        case 'inspect-scan-cleanup-pdf': {
            if (parsed.outputPath !== undefined) {
                throw new PdfPageOpsNativeError(
                    'invalid-request',
                    'inspect-scan-cleanup-pdf prints its result on stdout and takes no --output',
                );
            }
            if (parsed.sessionId !== undefined && parsed.closeSession !== undefined) {
                throw new PdfPageOpsNativeError('invalid-request', '--session-id and --close-session cannot be combined');
            }
            if (parsed.closeSession !== undefined) {
                const request = encodeFileRequest({
                    operation: OPERATION_CODES.inspectScanCleanupPdfFile,
                    sourceCount: 0,
                    afterPage: parsed.closeSession,
                    tail: textEncoder.encode('close'),
                });
                const emptyIo: IHostIoContext = {
                    sources: [],
                    extraOpenOrder: [],
                    sink: null,
                    memory: null,
                };
                try {
                    return okResult(decodeJsonResponse(runner.runFileRequest(request, emptyIo)));
                } finally {
                    runner.setScanCleanupSessionIdentity?.(parsed.closeSession, null);
                }
            }
            const selectorCount =
                (parsed.pagesFile !== undefined ? 1 : 0) +
                (parsed.pagesCsv !== undefined ? 1 : 0) +
                (parsed.pagesRange !== undefined ? 1 : 0);
            if (selectorCount > 1) {
                throw new PdfPageOpsNativeError(
                    'invalid-request',
                    'inspect-scan-cleanup-pdf accepts at most one of --pages-file, --pages, or --pages-range',
                );
            }
            let pages: number[] = [];
            let tail: Uint8Array | undefined;
            if (parsed.pagesFile !== undefined) {
                pages = readPagesFile(parsed.pagesFile, MAX_COLLECTION_ITEMS);
            } else if (parsed.pagesCsv !== undefined) {
                const rawItems = parsed.pagesCsv
                    .split(',')
                    .map((item) => item.trim())
                    .filter((item) => item.length > 0);
                if (rawItems.length === 0) {
                    throw new PdfPageOpsNativeError('invalid-request', 'At least one page must be selected in --pages');
                }
                if (rawItems.length > MAX_COLLECTION_ITEMS) {
                    throw new PdfPageOpsNativeError(
                        'too-large',
                        `Page selection exceeds the ${MAX_COLLECTION_ITEMS}-item admission ceiling`,
                    );
                }
                pages = rawItems.map((item) => {
                    const value = Number(item);
                    if (!/^\d+$/u.test(item) || !Number.isSafeInteger(value) || value <= 0 || value > MAX_U32) {
                        throw new PdfPageOpsNativeError('invalid-request', `Invalid page number in --pages: ${item}`);
                    }
                    return value;
                });
            } else if (parsed.pagesRange !== undefined) {
                const match = /^(\d+):(\d+)$/u.exec(parsed.pagesRange.trim());
                if (match === null) {
                    throw new PdfPageOpsNativeError('invalid-request', `Invalid --pages-range value: ${parsed.pagesRange}`);
                }
                const first = Number(match[1]!);
                const last = Number(match[2]!);
                if (!Number.isSafeInteger(first) || !Number.isSafeInteger(last) || first <= 0 || last < first || last > MAX_U32) {
                    throw new PdfPageOpsNativeError('invalid-request', `Invalid --pages-range bounds: ${parsed.pagesRange}`);
                }
                tail = textEncoder.encode(`range:${String(first)}:${String(last)}`);
            }
            return withHostFiles({sourcePaths: [parsed.inputPath]}, (io) => {
                const fdIdentity = io.sources[0]?.fdIdentity ?? null;
                ensureScanCleanupSessionFresh(runner, parsed.sessionId, fdIdentity);
                const request = encodeFileRequest({
                    operation: OPERATION_CODES.inspectScanCleanupPdfFile,
                    sourceCount: 1,
                    ...(parsed.sessionId === undefined ? {} : {afterPage: parsed.sessionId}),
                    pages,
                    ...(tail === undefined ? {} : {tail}),
                });
                try {
                    const result = okResult(decodeJsonResponse(runner.runFileRequest(request, io)));
                    if (parsed.sessionId !== undefined) {
                        runner.setScanCleanupSessionIdentity?.(parsed.sessionId, fdIdentity);
                    }
                    return {
                        result,
                        commitOutput: false,
                    };
                } catch (error) {
                    if (parsed.sessionId !== undefined) {
                        evictScanCleanupSession(runner, parsed.sessionId);
                    }
                    throw error;
                }
            });
        }

        case 'extract-mrc-layer': {
            const outputPath = requireOutputPath(parsed);
            if (sameFileSync(parsed.inputPath, outputPath)) {
                throw new PdfPageOpsNativeError('invalid-request', 'extract-mrc-layer requires a distinct --output path');
            }
            if (parsed.instructionsFile !== undefined && parsed.requestJson !== undefined) {
                throw new PdfPageOpsNativeError(
                    'invalid-request',
                    'extract-mrc-layer cannot combine --instructions-file and --request-json',
                );
            }
            const tail =
                parsed.requestJson !== undefined
                    ? textEncoder.encode(parsed.requestJson)
                    : readBoundedSidecarBytes(requireFlag(parsed.instructionsFile, '--instructions-file'), 'MRC layer extraction request');
            return withHostFiles(
                {
                    sourcePaths: [parsed.inputPath],
                    outputPath,
                    ...(stagedOutputPath === undefined ? {} : {stagedOutputPath}),
                    verifyWitness: true,
                    rejectSymlinkOutput: true,
                },
                (io) => {
                    const request = encodeFileRequest({
                        operation: OPERATION_CODES.extractMrcLayerFile,
                        sourceCount: 1,
                        tail,
                    });
                    const written = decodeWrittenResponse(runner.runFileRequest(request, io));
                    return {
                        result: okResult(textDecoder.decode(written.trailing)),
                        commitOutput: written.length > 0 && io.sink?.writtenAny === true,
                    };
                },
            );
        }

        case 'render-scan-cleanup-raster': {
            if (parsed.sessionId !== undefined && parsed.closeSession !== undefined) {
                throw new PdfPageOpsNativeError('invalid-request', '--session-id and --close-session cannot be combined');
            }
            if (parsed.closeSession !== undefined) {
                const closeReq = encodeFileRequest({
                    operation: OPERATION_CODES.inspectScanCleanupPdfFile,
                    sourceCount: 0,
                    afterPage: parsed.closeSession,
                    tail: textEncoder.encode('close'),
                });
                const emptyIo: IHostIoContext = {
                    sources: [],
                    extraOpenOrder: [],
                    sink: null,
                    memory: null,
                };
                try {
                    return okResult(decodeJsonResponse(runner.runFileRequest(closeReq, emptyIo)));
                } finally {
                    runner.setScanCleanupSessionIdentity?.(parsed.closeSession, null);
                }
            }
            const outputPath = requireOutputPath(parsed);
            if (sameFileSync(parsed.inputPath, outputPath)) {
                throw new PdfPageOpsNativeError('invalid-request', 'render-scan-cleanup-raster requires a distinct --output path');
            }
            if (parsed.instructionsFile !== undefined && parsed.requestJson !== undefined) {
                throw new PdfPageOpsNativeError(
                    'invalid-request',
                    'render-scan-cleanup-raster cannot combine --instructions-file and --request-json',
                );
            }
            const tail =
                parsed.requestJson !== undefined
                    ? textEncoder.encode(parsed.requestJson)
                    : readBoundedSidecarBytes(requireFlag(parsed.instructionsFile, '--instructions-file'), 'scan raster request');
            return withHostFiles(
                {
                    sourcePaths: [parsed.inputPath],
                    outputPath,
                    ...(stagedOutputPath === undefined ? {} : {stagedOutputPath}),
                    forbidOutputAliasingInput: true,
                    verifyWitness: true,
                    exclusive: true,
                    keepPartialOutput: parsed.keepPartials,
                    rejectSymlinkOutput: true,
                },
                (io) => {
                    const fdIdentity = io.sources[0]?.fdIdentity ?? null;
                    ensureScanCleanupSessionFresh(runner, parsed.sessionId, fdIdentity);
                    const request = encodeFileRequest({
                        operation: OPERATION_CODES.renderScanCleanupRasterFile,
                        sourceCount: 1,
                        ...(parsed.sessionId === undefined ? {} : {afterPage: parsed.sessionId}),
                        tail,
                    });
                    let written: ReturnType<typeof decodeWrittenResponse>;
                    try {
                        written = decodeWrittenResponse(runner.runFileRequest(request, io));
                        if (parsed.sessionId !== undefined) {
                            runner.setScanCleanupSessionIdentity?.(parsed.sessionId, fdIdentity);
                        }
                    } catch (error) {
                        if (parsed.sessionId !== undefined) {
                            evictScanCleanupSession(runner, parsed.sessionId);
                        }
                        throw error;
                    }
                    const committed = written.length > 0 && io.sink?.writtenAny === true;
                    let stdout = textDecoder.decode(written.trailing);
                    if (committed && parsed.keepPartials && io.sink) {
                        const report = JSON.parse(stdout) as Record<string, unknown>;
                        report.partialPath = io.sink.path;
                        stdout = JSON.stringify(report);
                    }
                    return {
                        result: okResult(stdout),
                        commitOutput: committed,
                    };
                },
            );
        }

        case 'extract-mrc-decoded': {
            if (parsed.sessionId !== undefined && parsed.closeSession !== undefined) {
                throw new PdfPageOpsNativeError('invalid-request', '--session-id and --close-session cannot be combined');
            }
            if (parsed.closeSession !== undefined) {
                const closeReq = encodeFileRequest({
                    operation: OPERATION_CODES.inspectScanCleanupPdfFile,
                    sourceCount: 0,
                    afterPage: parsed.closeSession,
                    tail: textEncoder.encode('close'),
                });
                const emptyIo: IHostIoContext = {
                    sources: [],
                    extraOpenOrder: [],
                    sink: null,
                    memory: null,
                };
                try {
                    return okResult(decodeJsonResponse(runner.runFileRequest(closeReq, emptyIo)));
                } finally {
                    runner.setScanCleanupSessionIdentity?.(parsed.closeSession, null);
                }
            }
            const hasTupleOutputs =
                parsed.backgroundOutputPath !== undefined ||
                parsed.foregroundOutputPath !== undefined ||
                parsed.selectionMaskOutputPath !== undefined;
            if (hasTupleOutputs && parsed.outputPath !== undefined) {
                throw new PdfPageOpsNativeError('invalid-request', 'extract-mrc-decoded cannot combine --output with tuple output flags');
            }
            if (parsed.instructionsFile !== undefined && parsed.requestJson !== undefined) {
                throw new PdfPageOpsNativeError(
                    'invalid-request',
                    'extract-mrc-decoded cannot combine --instructions-file and --request-json',
                );
            }

            // Single-layer mode: `--output <path>` + JSON request naming `layer`.
            if (!hasTupleOutputs) {
                const outputPath = requireOutputPath(parsed);
                if (sameFileSync(parsed.inputPath, outputPath)) {
                    throw new PdfPageOpsNativeError('invalid-request', 'extract-mrc-decoded requires a distinct --output path');
                }
                const tail =
                    parsed.requestJson !== undefined
                        ? textEncoder.encode(parsed.requestJson)
                        : readBoundedSidecarBytes(
                              requireFlag(parsed.instructionsFile, '--instructions-file'),
                              'MRC decoded extraction request',
                          );
                return withHostFiles(
                    {
                        sourcePaths: [parsed.inputPath],
                        outputPath,
                        ...(stagedOutputPath === undefined ? {} : {stagedOutputPath}),
                        forbidOutputAliasingInput: true,
                        verifyWitness: true,
                        exclusive: true,
                        keepPartialOutput: parsed.keepPartials,
                        rejectSymlinkOutput: true,
                    },
                    (io) => {
                        const fdIdentity = io.sources[0]?.fdIdentity ?? null;
                        ensureScanCleanupSessionFresh(runner, parsed.sessionId, fdIdentity);
                        const request = encodeFileRequest({
                            operation: OPERATION_CODES.extractMrcDecodedFile,
                            sourceCount: 1,
                            ...(parsed.sessionId === undefined ? {} : {afterPage: parsed.sessionId}),
                            tail,
                        });
                        let written: ReturnType<typeof decodeWrittenResponse>;
                        try {
                            written = decodeWrittenResponse(runner.runFileRequest(request, io));
                            if (parsed.sessionId !== undefined) {
                                runner.setScanCleanupSessionIdentity?.(parsed.sessionId, fdIdentity);
                            }
                        } catch (error) {
                            if (parsed.sessionId !== undefined) {
                                evictScanCleanupSession(runner, parsed.sessionId);
                            }
                            throw error;
                        }
                        const committed = written.length > 0 && io.sink?.writtenAny === true;
                        let stdout = textDecoder.decode(written.trailing);
                        if (committed && parsed.keepPartials && io.sink) {
                            const report = JSON.parse(stdout) as Record<string, unknown>;
                            report.partialPath = io.sink.path;
                            stdout = JSON.stringify(report);
                        }
                        return {
                            result: okResult(stdout),
                            commitOutput: committed,
                        };
                    },
                );
            }

            // Tuple mode: extracts all three layers (`selectionMask`, `foreground`, `background`)
            // into private exclusive 0o600 partial files inside the caller's staging directory
            // and returns verified partial-file receipts. Publication of a tuple over caller
            // destinations is always the caller's job (never renamed or overwritten here).
            const bgOut = requireFlag(parsed.backgroundOutputPath, '--background-output');
            const fgOut = requireFlag(parsed.foregroundOutputPath, '--foreground-output');
            const maskOut = requireFlag(parsed.selectionMaskOutputPath, '--selection-mask-output');
            const targets = [bgOut, fgOut, maskOut];
            for (const target of targets) {
                assertValidTupleOutputTarget(target, 'MRC output path');
                if (sameFileSync(parsed.inputPath, target)) {
                    throw new PdfPageOpsNativeError('invalid-request', 'MRC output path must not overwrite the input PDF');
                }
            }
            if (sameFileSync(bgOut, fgOut) || sameFileSync(bgOut, maskOut) || sameFileSync(fgOut, maskOut)) {
                throw new PdfPageOpsNativeError('invalid-request', 'MRC tuple outputs must be three distinct paths');
            }
            let baseRequest: Record<string, unknown> = {};
            if (parsed.requestJson !== undefined) {
                try {
                    const parsedObj = JSON.parse(parsed.requestJson) as unknown;
                    if (!parsedObj || typeof parsedObj !== 'object' || Array.isArray(parsedObj)) {
                        throw new Error('Request must be a JSON object');
                    }
                    baseRequest = {...(parsedObj as Record<string, unknown>)};
                } catch (error) {
                    throw new PdfPageOpsNativeError(
                        'invalid-request',
                        `Invalid MRC decoded extraction request JSON: ${error instanceof Error ? error.message : String(error)}`,
                    );
                }
            } else if (parsed.instructionsFile !== undefined) {
                const raw = readBoundedSidecarBytes(parsed.instructionsFile, 'MRC decoded extraction request');
                try {
                    const parsedObj = JSON.parse(textDecoder.decode(raw)) as unknown;
                    if (!parsedObj || typeof parsedObj !== 'object' || Array.isArray(parsedObj)) {
                        throw new Error('Request must be a JSON object');
                    }
                    baseRequest = {...(parsedObj as Record<string, unknown>)};
                } catch (error) {
                    throw new PdfPageOpsNativeError(
                        'invalid-request',
                        `Invalid MRC decoded extraction request JSON: ${error instanceof Error ? error.message : String(error)}`,
                    );
                }
            }
            const pageNumber = parsed.pageNumber ?? (typeof baseRequest.pageNumber === 'number' ? baseRequest.pageNumber : undefined);
            if (pageNumber === undefined || !Number.isSafeInteger(pageNumber) || pageNumber <= 0 || pageNumber > MAX_U32) {
                throw new PdfPageOpsNativeError('invalid-request', 'extract-mrc-decoded requires --page or pageNumber');
            }
            const backgroundFormat =
                parsed.backgroundFormat ??
                (baseRequest.backgroundFormat === 'png' || baseRequest.backgroundFormat === 'ppm' ? baseRequest.backgroundFormat : 'png');
            const maxPixels = typeof baseRequest.maxPixels === 'number' ? baseRequest.maxPixels : undefined;
            const maxMemoryBytes = typeof baseRequest.maxMemoryBytes === 'number' ? baseRequest.maxMemoryBytes : undefined;

            const stagedBg = hostOptions.stagedOutputPaths?.[0] ?? createTempSiblingPath(bgOut);
            const stagedFg = hostOptions.stagedOutputPaths?.[1] ?? createTempSiblingPath(fgOut);
            const stagedMask = hostOptions.stagedOutputPaths?.[2] ?? createTempSiblingPath(maskOut);
            const sourceWitness = captureFileWitness(parsed.inputPath);
            // Reuse a pinned session across the three layer calls so xref and I1 parse once.
            const ephemeralSessionId = parsed.sessionId ?? 0x7fff_fffe;
            const ownsSession = parsed.sessionId === undefined;
            const receipts: Record<string, Record<string, unknown>> = {};
            const createdPartials: string[] = [];
            try {
                const layerPlan: ReadonlyArray<{
                    layer: 'selectionMask' | 'foreground' | 'background';
                    targetPath: string;
                    partialPath: string;
                }> = [
                    {layer: 'selectionMask', targetPath: maskOut, partialPath: stagedMask},
                    {layer: 'foreground', targetPath: fgOut, partialPath: stagedFg},
                    {layer: 'background', targetPath: bgOut, partialPath: stagedBg},
                ];
                for (const item of layerPlan) {
                    const reqPayload = textEncoder.encode(
                        JSON.stringify({
                            pageNumber,
                            layer: item.layer,
                            backgroundFormat,
                            ...(maxPixels === undefined ? {} : {maxPixels}),
                            ...(maxMemoryBytes === undefined ? {} : {maxMemoryBytes}),
                        }),
                    );
                    let layerCreatedPartial = false;
                    const outcomeText = withHostFiles(
                        {
                            sourcePaths: [parsed.inputPath],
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
                            ensureScanCleanupSessionFresh(runner, ephemeralSessionId, fdIdentity);
                            const req = encodeFileRequest({
                                operation: OPERATION_CODES.extractMrcDecodedFile,
                                sourceCount: 1,
                                afterPage: ephemeralSessionId,
                                tail: reqPayload,
                            });
                            let written: ReturnType<typeof decodeWrittenResponse>;
                            try {
                                written = decodeWrittenResponse(runner.runFileRequest(req, io));
                                runner.setScanCleanupSessionIdentity?.(ephemeralSessionId, fdIdentity);
                            } catch (error) {
                                evictScanCleanupSession(runner, ephemeralSessionId);
                                throw error;
                            }
                            const ok = written.length > 0 && io.sink?.writtenAny === true;
                            layerCreatedPartial = ok && io.sink?.createdBySink === true;
                            return {
                                result: textDecoder.decode(written.trailing),
                                commitOutput: ok,
                            };
                        },
                    );
                    if (layerCreatedPartial) {
                        createdPartials.push(item.partialPath);
                    }
                    const parsedOutcome = JSON.parse(outcomeText) as Record<string, unknown>;
                    if (parsedOutcome.status !== 'extracted') {
                        for (const p of createdPartials) {
                            unlinkBestEffortSync(p);
                        }
                        return okResult(outcomeText);
                    }
                    const expectedLen = Number(parsedOutcome.byteLength);
                    const st = statSync(item.partialPath);
                    if (!st.isFile() || !Number.isSafeInteger(expectedLen) || expectedLen <= 0 || st.size !== expectedLen) {
                        throw new PdfPageOpsNativeError('io', `Extracted MRC ${item.layer} partial file size did not match receipt`);
                    }
                    receipts[item.layer] = parsedOutcome;
                }
                if (sourceWitness) {
                    assertFileWitnessUnchanged(parsed.inputPath, sourceWitness, 'Input PDF');
                }
                const maskReceipt = receipts.selectionMask!;
                const fgReceipt = receipts.foreground!;
                const bgReceipt = receipts.background!;
                return okResult(
                    JSON.stringify({
                        status: 'extracted',
                        pageNumber,
                        userUnit: maskReceipt.userUnit,
                        selectionMaskDecode: 'default',
                        sourceDecodePolarity: maskReceipt.sourceDecodePolarity,
                        background: {
                            ...bgReceipt,
                            path: stagedBg,
                            partialPath: stagedBg,
                            targetPath: bgOut,
                        },
                        foreground: {
                            ...fgReceipt,
                            path: stagedFg,
                            partialPath: stagedFg,
                            targetPath: fgOut,
                        },
                        selectionMask: {
                            ...maskReceipt,
                            path: stagedMask,
                            partialPath: stagedMask,
                            targetPath: maskOut,
                        },
                    }),
                );
            } catch (error) {
                // Clean up only the runner-created private exclusive partial files;
                // caller destination paths and unowned pre-existing files are never unlinked here.
                for (const p of createdPartials) {
                    unlinkBestEffortSync(p);
                }
                throw error;
            } finally {
                if (ownsSession) {
                    const closeReq = encodeFileRequest({
                        operation: OPERATION_CODES.inspectScanCleanupPdfFile,
                        sourceCount: 0,
                        afterPage: ephemeralSessionId,
                        tail: textEncoder.encode('close'),
                    });
                    try {
                        runner.runFileRequest(closeReq, {
                            sources: [],
                            extraOpenOrder: [],
                            sink: null,
                            memory: null,
                        });
                    } catch {
                        runner.dispose();
                    }
                }
            }
        }

        default:
            throw new PdfPageOpsNativeError('invalid-request', `Unknown command: ${parsed.command}`);
    }
}

/**
 * Executes one `evb-pdf-page-ops` CLI invocation directly against the compiled
 * WASM module using host-file streaming.
 */
export function executeDesktopPageOpsCommand(
    runner: IPdfPageOpsWasmRunner,
    args: readonly string[],
    hostOptions: IExecuteDesktopPageOpsOptions = {},
): IPageOpsProcessResult {
    try {
        return dispatchDesktopPageOpsCommand(runner, args, hostOptions);
    } finally {
        runner.maybeRecycle();
    }
}

interface ICachedPdfPageOpsModule {
    identity: string;
    pending: Promise<WebAssembly.Module>;
}

const CACHED_MODULE_MAX_PATHS = 16;
const cachedModules = new Map<string, ICachedPdfPageOpsModule>();

export function resolvePdfPageOpsWasmPath(
    options: {
        currentDir?: string;
        envOverridePath?: string;
        isPackaged?: boolean;
        resourcesPath?: string;
    } = {},
): string | null {
    const override = options.envOverridePath?.trim();
    if (override) {
        const resolved = resolve(override);
        return existsSync(resolved) ? resolved : null;
    }
    const currentDir = options.currentDir ?? __dirname;
    const isPackaged = options.isPackaged ?? currentDir.includes('app.asar');
    if (isPackaged) {
        const resourcesPath = options.resourcesPath ?? (process as NodeJS.Process & {resourcesPath?: string}).resourcesPath;
        const candidates = [
            ...(resourcesPath
                ? [
                      join(resourcesPath, 'app.asar.unpacked', 'nuxt-output', 'public', 'wasm', PDF_PAGE_OPS_WASM_FILE_NAME),
                      join(resourcesPath, 'app.asar', 'nuxt-output', 'public', 'wasm', PDF_PAGE_OPS_WASM_FILE_NAME),
                  ]
                : []),
            join(currentDir, '..', 'nuxt-output', 'public', 'wasm', PDF_PAGE_OPS_WASM_FILE_NAME),
        ];
        return candidates.find((candidate) => existsSync(candidate)) ?? null;
    }
    const candidates = [
        join(currentDir, '..', 'public', 'wasm', PDF_PAGE_OPS_WASM_FILE_NAME),
        join(currentDir, '..', '..', 'public', 'wasm', PDF_PAGE_OPS_WASM_FILE_NAME),
        join(currentDir, '..', '..', '..', 'public', 'wasm', PDF_PAGE_OPS_WASM_FILE_NAME),
        join(process.cwd(), 'public', 'wasm', PDF_PAGE_OPS_WASM_FILE_NAME),
    ];
    return candidates.find((candidate) => existsSync(candidate)) ?? null;
}

/**
 * Identifies one PageOps artifact by `dev:ino:size:mtimeNs:ctimeNs`. Rejects
 * anything other than a nonempty regular file.
 */
export async function readPdfPageOpsWasmIdentity(wasmPath: string): Promise<string> {
    const st = await stat(wasmPath, {bigint: true});
    if (!st.isFile() || st.size <= 0n) {
        throw new PdfPageOpsNativeError('native-failure', `${wasmPath} is not a nonempty regular file`);
    }
    return `${st.dev.toString()}:${st.ino.toString()}:${st.size.toString()}:${st.mtimeNs.toString()}:${st.ctimeNs.toString()}`;
}

async function compileIdentifiedPdfPageOpsWasmModule(wasmPath: string, identity: string): Promise<WebAssembly.Module> {
    const bytes = await readFile(wasmPath);
    if ((await readPdfPageOpsWasmIdentity(wasmPath)) !== identity) {
        throw new PdfPageOpsNativeError('native-failure', `${wasmPath} changed while it was being read`);
    }
    return WebAssembly.compile(bytes);
}

/**
 * Compiles the PageOps artifact at `wasmPath` once per file identity. A caller
 * that pinned `expectedIdentity` earlier is rejected when the file has since
 * been replaced, so it never receives a module for other bytes.
 */
export async function loadPdfPageOpsWasmModule(wasmPath?: string, expectedIdentity?: string): Promise<WebAssembly.Module> {
    const resolvedPath = wasmPath ?? resolvePdfPageOpsWasmPath();
    if (!resolvedPath) {
        throw new PdfPageOpsNativeError('native-failure', `${PDF_PAGE_OPS_WASM_FILE_NAME} was not found`);
    }
    const identity = await readPdfPageOpsWasmIdentity(resolvedPath);
    if (expectedIdentity !== undefined && identity !== expectedIdentity) {
        throw new PdfPageOpsNativeError('native-failure', `${resolvedPath} was replaced after it was selected`);
    }
    const existing = cachedModules.get(resolvedPath);
    if (existing?.identity === identity) {
        return existing.pending;
    }
    const record: ICachedPdfPageOpsModule = {
        identity,
        pending: compileIdentifiedPdfPageOpsWasmModule(resolvedPath, identity),
    };
    record.pending.catch(() => {
        if (cachedModules.get(resolvedPath) === record) {
            cachedModules.delete(resolvedPath);
        }
    });
    cachedModules.delete(resolvedPath);
    if (cachedModules.size >= CACHED_MODULE_MAX_PATHS) {
        cachedModules.delete(cachedModules.keys().next().value!);
    }
    cachedModules.set(resolvedPath, record);
    return record.pending;
}
