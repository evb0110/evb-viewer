import {randomUUID} from 'node:crypto';
import {constants as fsConstants, lstat, open, rename, rm, stat, type FileHandle} from 'node:fs/promises';
import {
    decodePdfSearchIndexWasmOutput,
    decodePdfSearchJsonOutput,
    encodePdfSearchWasmRequest,
    isNotLoadedSearchIndexAnswer,
    isStaleSearchIndexAnswer,
    PDF_SEARCH_WASM_MAX_INDEX_BYTES,
    PDF_SEARCH_WASM_RESIDENT_CACHE_MAX_BYTES,
    type IPdfSearchWasmQueryFields,
    type ISearchIndexCoverage,
} from '@contracts/searchIndexWire';
import {PdfSearchNativeError} from '@electron/features/search/pdfSearchNativeError';
import type {createPdfSearchWasmRunner} from '@electron/features/search/pdfSearchWasmRunner';
import type {IFileIdentity} from '@electron/utils/fileIdentity';
import type {WasmJobCollector} from '@wasm-runtime/wasmJobTelemetry';

const INDEX_READ_CHUNK_BYTES = 1024 * 1024;
const INDEX_EOF_PROBE_BYTES = 4096;
export const DEFAULT_DESKTOP_SEARCH_WORKER_INDEX_CACHE_MAX_BYTES = 32 * 1024 * 1024;
const DEFAULT_DESKTOP_SEARCH_WORKER_INDEX_CACHE_IDLE_TTL_MS = 30_000;
const MAX_PENDING_STAGED_CACHE_ENTRIES = 2;

/** Maximum search JSON output returned inline over utility IPC before spilling to main's response file. */
const SEARCH_INLINE_RESPONSE_MAX_BYTES = 16 * 1024;

/** Maximum search JSON output allowed in a spilled response file. */
const SEARCH_MAX_STAGED_RESPONSE_BYTES = 64 * 1024 * 1024;

export interface IWorkerIndexFileStamp {
    readonly size: number;
    readonly mtimeMs: number;
    readonly ctimeMs: number;
    readonly ino: number;
}

export interface IPdfSearchPagesSpoolRange {
    readonly path: string;
    readonly offset: number;
    readonly length: number;
}

export interface IPdfSearchStagedIndexResult {
    readonly staged: true;
    readonly coverage: ISearchIndexCoverage;
    readonly stagedIndexPath: string;
    readonly stageBytes: number;
    readonly stageIdentity: IFileIdentity;
    readonly pendingCacheToken?: string | undefined;
}

export interface IPdfSearchStagedResponseResult {
    readonly stagedResponse: true;
    readonly responsePath: string;
    readonly bytes: number;
    readonly identity: IFileIdentity;
}

interface ICachedWorkerIndexEntry {
    readonly documentRevision: string;
    readonly indexBytes: Uint8Array;
    readonly byteLength: number;
    readonly fileStamp: IWorkerIndexFileStamp | undefined;
}

interface IPendingStagedCacheEntry {
    readonly indexPath: string;
    readonly documentRevision: string;
    readonly indexBytes: Uint8Array;
    readonly expectedToken: IPdfSearchWorkerIndexCacheToken | undefined;
}

export interface IPdfSearchWorkerIndexCacheOptions {
    maxBytes?: number;
    idleTtlMs?: number;
}

export interface IPdfSearchWorkerIndexCacheToken {
    readonly globalEvictSeq: number;
    readonly pathSeq: number;
}

export interface IPdfSearchWorkerIndexCache {
    captureToken(indexPath: string): IPdfSearchWorkerIndexCacheToken;
    get(indexPath: string, documentRevision: string, maxIndexBytes: number, expectedFileStamp?: IWorkerIndexFileStamp): Uint8Array | null;
    hasFileStamp(indexPath: string, documentRevision: string): boolean;
    set(
        indexPath: string,
        documentRevision: string,
        indexBytes: Uint8Array,
        expectedToken?: IPdfSearchWorkerIndexCacheToken,
        fileStamp?: IWorkerIndexFileStamp,
    ): void;
    stagePending(
        pendingToken: string,
        indexPath: string,
        documentRevision: string,
        indexBytes: Uint8Array,
        expectedToken?: IPdfSearchWorkerIndexCacheToken,
    ): void;
    commitPending(pendingToken: string, indexPath: string, fileStamp?: IWorkerIndexFileStamp): boolean;
    discardPending(pendingToken?: string): void;
    evict(indexPath?: string): void;
    stats(): {entryCount: number; totalBytes: number};
}

function extractFileStamp(info: {size: number; mtimeMs?: number; ctimeMs?: number; ino?: number}): IWorkerIndexFileStamp {
    return {
        size: info.size,
        mtimeMs: typeof info.mtimeMs === 'number' && Number.isFinite(info.mtimeMs) ? info.mtimeMs : 0,
        ctimeMs: typeof info.ctimeMs === 'number' && Number.isFinite(info.ctimeMs) ? info.ctimeMs : 0,
        ino: typeof info.ino === 'number' && Number.isFinite(info.ino) ? info.ino : 0,
    };
}

function fileStampsMatch(a: IWorkerIndexFileStamp | undefined, b: IWorkerIndexFileStamp | undefined): boolean {
    if (a === undefined || b === undefined) {
        return true;
    }
    return a.size === b.size && a.mtimeMs === b.mtimeMs && a.ctimeMs === b.ctimeMs && a.ino === b.ino;
}

export function createPdfSearchWorkerIndexCache(options: IPdfSearchWorkerIndexCacheOptions = {}): IPdfSearchWorkerIndexCache {
    const maxBytes = options.maxBytes ?? DEFAULT_DESKTOP_SEARCH_WORKER_INDEX_CACHE_MAX_BYTES;
    const idleTtlMs = options.idleTtlMs ?? DEFAULT_DESKTOP_SEARCH_WORKER_INDEX_CACHE_IDLE_TTL_MS;
    const entries = new Map<string, ICachedWorkerIndexEntry>();
    const pendingEntries = new Map<string, IPendingStagedCacheEntry>();
    const pathEvictSeq = new Map<string, number>();
    let globalEvictSeq = 0;
    let nextPathSeq = 0;
    let totalBytes = 0;
    let idleTimer: NodeJS.Timeout | null = null;

    const clearIdleTimer = () => {
        if (idleTimer !== null) {
            clearTimeout(idleTimer);
            idleTimer = null;
        }
    };

    const scheduleIdleClear = () => {
        clearIdleTimer();
        if ((entries.size === 0 && pendingEntries.size === 0) || idleTtlMs <= 0) {
            return;
        }
        idleTimer = setTimeout(() => {
            idleTimer = null;
            globalEvictSeq += 1;
            pathEvictSeq.clear();
            entries.clear();
            pendingEntries.clear();
            totalBytes = 0;
        }, idleTtlMs);
        idleTimer.unref?.();
    };

    const deleteEntry = (indexPath: string) => {
        const existing = entries.get(indexPath);
        if (!existing) {
            return;
        }
        entries.delete(indexPath);
        totalBytes -= existing.byteLength;
        if (entries.size === 0 && pendingEntries.size === 0) {
            clearIdleTimer();
        }
    };

    const setEntry = (
        indexPath: string,
        documentRevision: string,
        indexBytes: Uint8Array,
        expectedToken?: IPdfSearchWorkerIndexCacheToken,
        fileStamp?: IWorkerIndexFileStamp,
    ) => {
        if (
            expectedToken !== undefined &&
            (expectedToken.globalEvictSeq !== globalEvictSeq || expectedToken.pathSeq !== (pathEvictSeq.get(indexPath) ?? 0))
        ) {
            // An eviction landed while disk I/O was in flight; never resurrect evicted entries.
            return false;
        }
        deleteEntry(indexPath);
        const byteLength = indexBytes.byteLength;
        if (byteLength === 0 || byteLength > maxBytes) {
            return false;
        }
        while (entries.size > 0 && totalBytes + byteLength > maxBytes) {
            const oldestKey = entries.keys().next().value;
            if (typeof oldestKey !== 'string') {
                break;
            }
            deleteEntry(oldestKey);
        }
        entries.set(indexPath, {
            documentRevision,
            indexBytes,
            byteLength,
            fileStamp,
        });
        totalBytes += byteLength;
        scheduleIdleClear();
        return true;
    };

    return {
        captureToken(indexPath) {
            return {
                globalEvictSeq,
                pathSeq: pathEvictSeq.get(indexPath) ?? 0,
            };
        },
        get(indexPath, documentRevision, maxIndexBytes, expectedFileStamp) {
            const entry = entries.get(indexPath);
            if (!entry) {
                return null;
            }
            if (entry.documentRevision !== documentRevision || !fileStampsMatch(entry.fileStamp, expectedFileStamp)) {
                deleteEntry(indexPath);
                return null;
            }
            if (entry.byteLength > maxIndexBytes) {
                return null;
            }
            // Refresh LRU order.
            entries.delete(indexPath);
            entries.set(indexPath, entry);
            scheduleIdleClear();
            return entry.indexBytes;
        },
        hasFileStamp(indexPath, documentRevision) {
            const entry = entries.get(indexPath);
            return entry !== undefined && entry.documentRevision === documentRevision && entry.fileStamp !== undefined;
        },
        set(indexPath, documentRevision, indexBytes, expectedToken, fileStamp) {
            setEntry(indexPath, documentRevision, indexBytes, expectedToken, fileStamp);
        },
        stagePending(pendingToken, indexPath, documentRevision, indexBytes, expectedToken) {
            if (indexBytes.byteLength === 0 || indexBytes.byteLength > maxBytes) {
                return;
            }
            if (
                expectedToken !== undefined &&
                (expectedToken.globalEvictSeq !== globalEvictSeq || expectedToken.pathSeq !== (pathEvictSeq.get(indexPath) ?? 0))
            ) {
                return;
            }
            pendingEntries.delete(pendingToken);
            while (pendingEntries.size >= MAX_PENDING_STAGED_CACHE_ENTRIES) {
                const oldestToken = pendingEntries.keys().next().value;
                if (typeof oldestToken !== 'string') {
                    break;
                }
                pendingEntries.delete(oldestToken);
            }
            pendingEntries.set(pendingToken, {
                indexPath,
                documentRevision,
                indexBytes,
                expectedToken,
            });
            scheduleIdleClear();
        },
        commitPending(pendingToken, indexPath, fileStamp) {
            const pending = pendingEntries.get(pendingToken);
            if (!pending) {
                return false;
            }
            pendingEntries.delete(pendingToken);
            if (pending.indexPath !== indexPath) {
                return false;
            }
            return setEntry(pending.indexPath, pending.documentRevision, pending.indexBytes, pending.expectedToken, fileStamp);
        },
        discardPending(pendingToken) {
            if (pendingToken === undefined) {
                pendingEntries.clear();
            } else {
                pendingEntries.delete(pendingToken);
            }
            if (entries.size === 0 && pendingEntries.size === 0) {
                clearIdleTimer();
            }
        },
        evict(indexPath) {
            if (indexPath === undefined) {
                globalEvictSeq += 1;
                pathEvictSeq.clear();
                entries.clear();
                pendingEntries.clear();
                totalBytes = 0;
                clearIdleTimer();
                return;
            }
            nextPathSeq += 1;
            pathEvictSeq.set(indexPath, nextPathSeq);
            deleteEntry(indexPath);
            for (const [token, pending] of pendingEntries) {
                if (pending.indexPath === indexPath) {
                    pendingEntries.delete(token);
                }
            }
        },
        stats() {
            return {
                entryCount: entries.size,
                totalBytes,
            };
        },
    };
}

function getIndexOpenFlags(): number | string {
    return typeof fsConstants?.O_RDONLY === 'number' ? fsConstants.O_RDONLY | (fsConstants.O_NONBLOCK ?? 0) : 'r';
}

export interface IExecutePdfSearchWorkerCommandOptions {
    maxIndexBytes?: number;
    indexCache?: IPdfSearchWorkerIndexCache;
    /** This request's local telemetry: index file reads and writes are its I/O. */
    telemetry?: WasmJobCollector | undefined;
}

/**
 * Plain wire-safe Search worker command sent across the desktop utility-process
 * IPC seam. Binary page inputs cross strictly by validated spool byte ranges.
 */
export type TPdfSearchWorkerCommand =
    | {
          op: 'index';
          indexPath: string;
          documentRevision: string;
          pageCount?: number;
          maxPageTextBytes: number;
          maxTotalTextBytes: number;
          pagesSpool: IPdfSearchPagesSpoolRange;
          stagedIndexPath?: string;
          stageOnly?: boolean;
          pendingCacheToken?: string;
      }
    | {
          op: 'stat';
          indexPath: string;
          documentRevision: string;
      }
    | ({
          op: 'search';
          indexPath: string;
          documentRevision: string;
          responsePath?: string;
          responseMaxBytes?: number;
      } & IPdfSearchWasmQueryFields)
    | ({
          op: 'searchPages';
          documentRevision: string;
          pageCount?: number;
          allowRegex?: boolean;
          pagesSpool: IPdfSearchPagesSpoolRange;
          responsePath?: string;
          responseMaxBytes?: number;
      } & IPdfSearchWasmQueryFields)
    | {
          op: 'evict';
          indexPath?: string;
      };

/**
 * Explicit internal thread / portable parity command seam that also accepts
 * direct in-memory `pagesBuffer` payloads in standalone Node worker tests.
 */
export type TPdfSearchWorkerDirectCommand =
    | TPdfSearchWorkerCommand
    | {
          op: 'index';
          indexPath: string;
          documentRevision: string;
          pageCount?: number;
          maxPageTextBytes: number;
          maxTotalTextBytes: number;
          pagesBuffer: Uint8Array;
          stagedIndexPath?: string;
          stageOnly?: boolean;
          pendingCacheToken?: string;
      }
    | ({
          op: 'searchPages';
          documentRevision: string;
          pageCount?: number;
          allowRegex?: boolean;
          pagesBuffer: Uint8Array;
          responsePath?: string;
          responseMaxBytes?: number;
      } & IPdfSearchWasmQueryFields);

function resolveStagedIndexPath(command: Extract<TPdfSearchWorkerDirectCommand, {op: 'index'}>): string | undefined {
    const candidate: unknown = command.stagedIndexPath;
    if (typeof candidate === 'string' && candidate !== command.indexPath && candidate.startsWith(`${command.indexPath}.tmp-`)) {
        return candidate;
    }
    return undefined;
}

function isErrnoCode(error: unknown, code: string) {
    return typeof error === 'object' && error !== null && 'code' in error && (error as {code?: unknown}).code === code;
}

function resolveMaxIndexBytes(override: number | undefined): number {
    if (override === undefined) {
        return PDF_SEARCH_WASM_MAX_INDEX_BYTES;
    }
    if (typeof override !== 'number' || !Number.isSafeInteger(override) || override < 0) {
        throw new PdfSearchNativeError('invalid-request', 'Search index admission ceiling must be a non-negative safe integer');
    }
    return override;
}

async function statIndexFileStampOrNull(indexPath: string): Promise<IWorkerIndexFileStamp | null> {
    try {
        const info = await stat(indexPath);
        if (!info.isFile()) {
            throw new PdfSearchNativeError('io', 'Search index path is not a regular file');
        }
        return extractFileStamp(info);
    } catch (error) {
        if (isErrnoCode(error, 'ENOENT')) {
            return null;
        }
        if (error instanceof PdfSearchNativeError) {
            throw error;
        }
        throw new PdfSearchNativeError('io', `Search index could not be read: ${error instanceof Error ? error.message : String(error)}`);
    }
}

async function readCounted(
    handle: FileHandle,
    target: Uint8Array,
    offset: number,
    length: number,
    position: number,
    telemetry: WasmJobCollector | undefined,
): Promise<number> {
    let bytesRead = 0;
    try {
        ({bytesRead} = await handle.read(target, offset, length, position));
        return bytesRead;
    } finally {
        telemetry?.physicalRead(bytesRead);
    }
}

async function readPagesSpoolRange(
    spool: IPdfSearchPagesSpoolRange,
    maxBytes: number,
    telemetry: WasmJobCollector | undefined,
): Promise<Uint8Array> {
    if (
        typeof spool.path !== 'string' ||
        spool.path.length === 0 ||
        !Number.isSafeInteger(spool.offset) ||
        spool.offset < 0 ||
        !Number.isSafeInteger(spool.length) ||
        spool.length < 0
    ) {
        throw new PdfSearchNativeError('invalid-request', 'Search pages spool range is invalid');
    }
    if (spool.length > maxBytes) {
        throw new PdfSearchNativeError('too-large', `Search pages spool range exceeds the ${maxBytes}-byte admission ceiling`);
    }
    let handle: FileHandle | null = null;
    let deliveredBytes = 0;
    try {
        handle = await open(spool.path, getIndexOpenFlags());
        const info = await handle.stat();
        if (!info.isFile()) {
            throw new PdfSearchNativeError('io', 'Search pages spool path is not a regular file');
        }
        if (spool.offset + spool.length > info.size) {
            throw new PdfSearchNativeError('invalid-request', 'Search pages spool range exceeds file size');
        }
        if (spool.length === 0) {
            return new Uint8Array(0);
        }
        const out = new Uint8Array(spool.length);
        let readSoFar = 0;
        while (readSoFar < spool.length) {
            const toRead = Math.min(INDEX_READ_CHUNK_BYTES, spool.length - readSoFar);
            const bytesRead = await readCounted(handle, out, readSoFar, toRead, spool.offset + readSoFar, telemetry);
            if (bytesRead <= 0) {
                throw new PdfSearchNativeError('io', 'Unexpected EOF reading search pages spool');
            }
            readSoFar += bytesRead;
        }
        deliveredBytes = readSoFar;
        return out;
    } catch (error) {
        if (error instanceof PdfSearchNativeError) {
            throw error;
        }
        throw new PdfSearchNativeError(
            'io',
            `Search pages spool could not be read: ${error instanceof Error ? error.message : String(error)}`,
        );
    } finally {
        if (deliveredBytes > 0) {
            telemetry?.hostRead(deliveredBytes);
        }
        await handle?.close().catch(() => undefined);
    }
}

async function resolveCommandPagesBytes(
    command: Extract<TPdfSearchWorkerDirectCommand, {op: 'index' | 'searchPages'}>,
    maxBytes: number,
    telemetry: WasmJobCollector | undefined,
): Promise<Uint8Array> {
    if ('pagesSpool' in command) {
        return readPagesSpoolRange(command.pagesSpool, maxBytes, telemetry);
    }
    return command.pagesBuffer;
}

async function readIndexFileOrNull(
    indexPath: string,
    maxIndexBytes = PDF_SEARCH_WASM_MAX_INDEX_BYTES,
    telemetry?: WasmJobCollector,
): Promise<{bytes: Uint8Array; fileStamp: IWorkerIndexFileStamp} | null> {
    let handle: FileHandle | null = null;
    let deliveredBytes = 0;
    try {
        handle = await open(indexPath, getIndexOpenFlags());
        const info = await handle.stat();
        if (!info.isFile()) {
            throw new PdfSearchNativeError('io', 'Search index path is not a regular file');
        }
        if (info.size > maxIndexBytes) {
            throw new PdfSearchNativeError('too-large', `Search index exceeds the ${maxIndexBytes}-byte admission ceiling`);
        }
        const fileStamp = extractFileStamp(info);

        const initial = new Uint8Array(info.size);
        let totalBytes = 0;
        while (totalBytes < info.size) {
            const toRead = Math.min(INDEX_READ_CHUNK_BYTES, info.size - totalBytes);
            const bytesRead = await readCounted(handle, initial, totalBytes, toRead, totalBytes, telemetry);
            if (bytesRead === 0) {
                deliveredBytes = totalBytes;
                return {bytes: initial.slice(0, totalBytes), fileStamp};
            }
            totalBytes += bytesRead;
        }

        const maxProbeBytes = maxIndexBytes + 1;
        let growthBuffer: Uint8Array | null = null;
        let growthUsed = 0;
        let scratch = Buffer.allocUnsafe(Math.min(INDEX_EOF_PROBE_BYTES, maxProbeBytes - totalBytes));
        while (totalBytes < maxProbeBytes) {
            const remainingBudget = maxProbeBytes - totalBytes;
            const targetScratchSize =
                growthUsed === 0 ? Math.min(INDEX_EOF_PROBE_BYTES, remainingBudget) : Math.min(INDEX_READ_CHUNK_BYTES, remainingBudget);
            if (scratch.byteLength < targetScratchSize) {
                scratch = Buffer.allocUnsafe(targetScratchSize);
            }
            const toRead = Math.min(scratch.byteLength, remainingBudget);
            const bytesRead = await readCounted(handle, scratch, 0, toRead, totalBytes, telemetry);
            if (bytesRead === 0) {
                break;
            }
            totalBytes += bytesRead;
            if (totalBytes > maxIndexBytes) {
                throw new PdfSearchNativeError('too-large', `Search index exceeds the ${maxIndexBytes}-byte admission ceiling`);
            }
            const maxExtraCapacity = maxIndexBytes - initial.byteLength;
            const needed = growthUsed + bytesRead;
            if (growthBuffer === null) {
                const capacity = Math.min(maxExtraCapacity, Math.max(needed, INDEX_EOF_PROBE_BYTES));
                growthBuffer = new Uint8Array(capacity);
            } else if (needed > growthBuffer.byteLength) {
                const nextCapacity = Math.min(maxExtraCapacity, Math.max(needed, growthBuffer.byteLength * 2));
                const next = new Uint8Array(nextCapacity);
                next.set(growthBuffer.subarray(0, growthUsed), 0);
                growthBuffer = next;
            }
            growthBuffer.set(scratch.subarray(0, bytesRead), growthUsed);
            growthUsed = needed;
        }

        deliveredBytes = totalBytes;
        if (growthUsed === 0 || growthBuffer === null) {
            return {bytes: initial, fileStamp};
        }
        const combined = new Uint8Array(totalBytes);
        combined.set(initial, 0);
        combined.set(growthBuffer.subarray(0, growthUsed), initial.byteLength);
        return {bytes: combined, fileStamp};
    } catch (error) {
        if (isErrnoCode(error, 'ENOENT')) {
            return null;
        }
        if (error instanceof PdfSearchNativeError) {
            throw error;
        }
        throw new PdfSearchNativeError('io', `Search index could not be read: ${error instanceof Error ? error.message : String(error)}`);
    } finally {
        telemetry?.hostRead(deliveredBytes);
        await handle?.close().catch(() => undefined);
    }
}

async function writeFileCounted(filePath: string, bytes: Uint8Array, telemetry: WasmJobCollector | undefined): Promise<void> {
    const handle = await open(filePath, 'w', 0o600);
    try {
        let offset = 0;
        while (offset < bytes.byteLength) {
            let bytesWritten = 0;
            try {
                ({bytesWritten} = await handle.write(bytes, offset, bytes.byteLength - offset, offset));
            } finally {
                telemetry?.physicalWrite(bytesWritten);
            }
            if (bytesWritten === 0) {
                throw new Error('Search index write made no progress');
            }
            offset += bytesWritten;
        }
    } finally {
        await handle.close();
    }
}

async function readStagedFileIdentity(filePath: string): Promise<IFileIdentity> {
    const fileStat = await lstat(filePath, {bigint: true});
    return {
        dev: fileStat.dev.toString(),
        ino: fileStat.ino.toString(),
        size: fileStat.size.toString(),
        mtimeNs: fileStat.mtimeNs.toString(),
    };
}

async function writeStagedIndexFileOnly(
    stagedPath: string,
    bytes: Uint8Array,
    telemetry: WasmJobCollector | undefined,
): Promise<IFileIdentity> {
    let writtenBytes = 0;
    try {
        await writeFileCounted(stagedPath, bytes, telemetry);
        writtenBytes = bytes.byteLength;
        return await readStagedFileIdentity(stagedPath);
    } catch (error) {
        await rm(stagedPath, {force: true}).catch(() => undefined);
        throw new PdfSearchNativeError(
            'io',
            `Search index stage could not be written: ${error instanceof Error ? error.message : String(error)}`,
        );
    } finally {
        telemetry?.hostWrite(writtenBytes);
    }
}

async function writeIndexFileAtomic(
    indexPath: string,
    bytes: Uint8Array,
    stagedIndexPath: string | undefined,
    telemetry: WasmJobCollector | undefined,
): Promise<IWorkerIndexFileStamp | undefined> {
    const tempPath = stagedIndexPath ?? `${indexPath}.tmp-${process.pid}-${randomUUID()}`;
    let writtenBytes = 0;
    try {
        await writeFileCounted(tempPath, bytes, telemetry);
        await rename(tempPath, indexPath);
        writtenBytes = bytes.byteLength;
    } catch (error) {
        await rm(tempPath, {force: true}).catch(() => undefined);
        throw new PdfSearchNativeError(
            'io',
            `Search index could not be written: ${error instanceof Error ? error.message : String(error)}`,
        );
    } finally {
        telemetry?.hostWrite(writtenBytes);
    }
    return (await statIndexFileStampOrNull(indexPath).catch(() => null)) ?? undefined;
}

async function maybeSpillJsonResponse(
    output: Uint8Array,
    responsePath: string | undefined,
    responseMaxBytes: number | undefined,
    telemetry: WasmJobCollector | undefined,
): Promise<IPdfSearchStagedResponseResult | null> {
    if (responsePath === undefined || output.byteLength <= SEARCH_INLINE_RESPONSE_MAX_BYTES) {
        return null;
    }
    const maxBytes =
        typeof responseMaxBytes === 'number' && Number.isSafeInteger(responseMaxBytes) && responseMaxBytes > 0
            ? Math.min(responseMaxBytes, SEARCH_MAX_STAGED_RESPONSE_BYTES)
            : SEARCH_MAX_STAGED_RESPONSE_BYTES;
    if (output.byteLength > maxBytes) {
        throw new PdfSearchNativeError('too-large', `Search response (${output.byteLength} bytes) exceeds the ${maxBytes}-byte limit`);
    }
    try {
        await writeFileCounted(responsePath, output, telemetry);
        const identity = await readStagedFileIdentity(responsePath);
        return {
            stagedResponse: true,
            responsePath,
            bytes: output.byteLength,
            identity,
        };
    } catch (error) {
        await rm(responsePath, {force: true}).catch(() => undefined);
        if (error instanceof PdfSearchNativeError) {
            throw error;
        }
        throw new PdfSearchNativeError(
            'io',
            `Search response stage could not be written: ${error instanceof Error ? error.message : String(error)}`,
        );
    }
}

interface IResidentPathEntry {
    readonly documentRevision: string;
    readonly fileStamp: IWorkerIndexFileStamp | undefined;
}

interface IRunnerResidentState {
    generation: number | undefined;
    supportsResidentOps: boolean | null;
    readonly loadedByPath: Map<string, IResidentPathEntry>;
}

const runnerResidentStates = new WeakMap<object, IRunnerResidentState>();

function readRunnerGeneration(runner: object): number | undefined {
    const candidate = runner as {generation?: unknown};
    return typeof candidate.generation === 'function' ? (candidate.generation as () => number)() : undefined;
}

function getRunnerResidentState(runner: Pick<ReturnType<typeof createPdfSearchWasmRunner>, 'run' | 'memoryBytes'>): IRunnerResidentState {
    let state = runnerResidentStates.get(runner);
    if (state === undefined) {
        state = {
            generation: readRunnerGeneration(runner),
            supportsResidentOps: null,
            loadedByPath: new Map(),
        };
        runnerResidentStates.set(runner, state);
    }
    const currentGeneration = readRunnerGeneration(runner);
    if (state.generation !== currentGeneration || runner.memoryBytes() === 0) {
        state.loadedByPath.clear();
        state.generation = currentGeneration;
    }
    return state;
}

function recordRunnerResidentLoaded(
    state: IRunnerResidentState,
    indexPath: string,
    documentRevision: string,
    fileStamp: IWorkerIndexFileStamp | undefined,
) {
    // Prevent two distinct index files sharing a revision from aliasing in WASM's revision-keyed LRU.
    for (const [existingPath, entry] of state.loadedByPath) {
        if (existingPath !== indexPath && entry.documentRevision === documentRevision) {
            state.loadedByPath.delete(existingPath);
        }
    }
    state.loadedByPath.set(indexPath, {documentRevision, fileStamp});
}

function tryEvictResidentWasm(
    runner: Pick<ReturnType<typeof createPdfSearchWasmRunner>, 'run' | 'memoryBytes'>,
    state: IRunnerResidentState,
    documentRevision?: string,
) {
    if (state.supportsResidentOps !== true || runner.memoryBytes() === 0) {
        return;
    }
    try {
        runner.run(encodePdfSearchWasmRequest(documentRevision === undefined ? {op: 'evictIndex'} : {op: 'evictIndex', documentRevision}));
    } catch {
        state.loadedByPath.clear();
    }
}

export async function executePdfSearchWorkerCommand(
    runner: Pick<ReturnType<typeof createPdfSearchWasmRunner>, 'run' | 'memoryBytes'>,
    command: TPdfSearchWorkerDirectCommand,
    options: IExecutePdfSearchWorkerCommandOptions = {},
): Promise<unknown> {
    const maxIndexBytes = resolveMaxIndexBytes(options.maxIndexBytes);
    const {indexCache, telemetry} = options;
    const residentState = getRunnerResidentState(runner);
    // A request served from memory reports zero I/O rather than none observed.
    telemetry?.observeIo();
    const runWithPressureGuard = (request: Uint8Array) => {
        const memoryBefore = runner.memoryBytes();
        try {
            const output = runner.run(request);
            // If the WASM runner dropped its linear memory after crossing highWaterBytes,
            // release cached index bytes from other documents under memory pressure.
            if (memoryBefore > 0 && runner.memoryBytes() === 0) {
                residentState.loadedByPath.clear();
                indexCache?.evict();
            }
            return output;
        } catch (error) {
            if (error instanceof PdfSearchNativeError && (error.code === 'too-large' || error.code === 'panic')) {
                residentState.loadedByPath.clear();
                indexCache?.evict();
            }
            throw error;
        }
    };
    const loadIndexForCommand = async (
        indexPath: string,
        documentRevision: string,
    ): Promise<{
        bytes: Uint8Array;
        fromCache: boolean;
        cacheToken: IPdfSearchWorkerIndexCacheToken | undefined;
        fileStamp: IWorkerIndexFileStamp | undefined;
    } | null> => {
        if (indexCache) {
            let liveStamp: IWorkerIndexFileStamp | undefined;
            if (indexCache.hasFileStamp(indexPath, documentRevision)) {
                const statStamp = await statIndexFileStampOrNull(indexPath);
                if (statStamp === null) {
                    indexCache.evict(indexPath);
                    return null;
                }
                liveStamp = statStamp;
            }
            const cachedBytes = indexCache.get(indexPath, documentRevision, maxIndexBytes, liveStamp);
            if (cachedBytes !== null) {
                return {bytes: cachedBytes, fromCache: true, cacheToken: undefined, fileStamp: liveStamp};
            }
        }
        const cacheToken = indexCache?.captureToken(indexPath);
        const disk = await readIndexFileOrNull(indexPath, maxIndexBytes, telemetry);
        if (disk === null) {
            indexCache?.evict(indexPath);
            return null;
        }
        return {bytes: disk.bytes, fromCache: false, cacheToken, fileStamp: disk.fileStamp};
    };
    switch (command.op) {
        case 'evict': {
            indexCache?.evict(command.indexPath);
            if (command.indexPath === undefined) {
                residentState.loadedByPath.clear();
                tryEvictResidentWasm(runner, residentState);
            } else {
                const previous = residentState.loadedByPath.get(command.indexPath);
                residentState.loadedByPath.delete(command.indexPath);
                if (previous !== undefined) {
                    tryEvictResidentWasm(runner, residentState, previous.documentRevision);
                }
            }
            return {evicted: true};
        }
        case 'index': {
            // Immediately drop any previous cached revision for this document.
            residentState.loadedByPath.delete(command.indexPath);
            indexCache?.evict(command.indexPath);
            const cacheToken = indexCache?.captureToken(command.indexPath);
            const pagesBytes = await resolveCommandPagesBytes(command, maxIndexBytes, telemetry);
            const request = encodePdfSearchWasmRequest(
                {
                    op: 'index',
                    documentRevision: command.documentRevision,
                    ...(command.pageCount === undefined ? {} : {pageCount: command.pageCount}),
                    maxPageTextBytes: command.maxPageTextBytes,
                    maxTotalTextBytes: command.maxTotalTextBytes,
                },
                pagesBytes,
            );
            const output = runWithPressureGuard(request);
            const {coverage, indexBytes} = decodePdfSearchIndexWasmOutput(output);
            if (command.stageOnly === true) {
                const stagedIndexPath = resolveStagedIndexPath(command);
                if (stagedIndexPath === undefined) {
                    throw new PdfSearchNativeError('invalid-request', 'Staged search index request requires a valid stagedIndexPath');
                }
                const stageIdentity = await writeStagedIndexFileOnly(stagedIndexPath, indexBytes, telemetry);
                if (typeof command.pendingCacheToken === 'string' && command.pendingCacheToken.length > 0) {
                    indexCache?.stagePending(
                        command.pendingCacheToken,
                        command.indexPath,
                        command.documentRevision,
                        indexBytes,
                        cacheToken,
                    );
                }
                const stagedResult: IPdfSearchStagedIndexResult = {
                    staged: true,
                    coverage,
                    stagedIndexPath,
                    stageBytes: indexBytes.byteLength,
                    stageIdentity,
                    ...(command.pendingCacheToken !== undefined ? {pendingCacheToken: command.pendingCacheToken} : {}),
                };
                return stagedResult;
            }
            const fileStamp = await writeIndexFileAtomic(command.indexPath, indexBytes, resolveStagedIndexPath(command), telemetry);
            indexCache?.set(command.indexPath, command.documentRevision, indexBytes, cacheToken, fileStamp);
            return coverage;
        }
        case 'stat': {
            const loaded = await loadIndexForCommand(command.indexPath, command.documentRevision);
            if (loaded === null) {
                return {stale: true};
            }
            const request = encodePdfSearchWasmRequest(
                {
                    op: 'stat',
                    documentRevision: command.documentRevision,
                },
                loaded.bytes,
            );
            const decoded = decodePdfSearchJsonOutput(runWithPressureGuard(request));
            if (isStaleSearchIndexAnswer(decoded)) {
                indexCache?.evict(command.indexPath);
            } else if (!loaded.fromCache) {
                indexCache?.set(command.indexPath, command.documentRevision, loaded.bytes, loaded.cacheToken, loaded.fileStamp);
            }
            return decoded;
        }
        case 'search': {
            const loaded = await loadIndexForCommand(command.indexPath, command.documentRevision);
            if (loaded === null) {
                const previous = residentState.loadedByPath.get(command.indexPath);
                residentState.loadedByPath.delete(command.indexPath);
                if (previous !== undefined) {
                    tryEvictResidentWasm(runner, residentState, previous.documentRevision);
                }
                return {stale: true};
            }
            const {op: _op, indexPath: _indexPath, responsePath, responseMaxBytes, ...headerFields} = command;
            const residentEntry = residentState.loadedByPath.get(command.indexPath);
            const canTrySearchLoaded =
                loaded.fromCache &&
                residentState.supportsResidentOps !== false &&
                runner.memoryBytes() > 0 &&
                residentEntry !== undefined &&
                residentEntry.documentRevision === command.documentRevision &&
                fileStampsMatch(residentEntry.fileStamp, loaded.fileStamp);

            let output: Uint8Array | null = null;
            if (canTrySearchLoaded) {
                try {
                    const candidate = runWithPressureGuard(
                        encodePdfSearchWasmRequest({
                            op: 'searchLoaded',
                            ...headerFields,
                        }),
                    );
                    if (candidate.byteLength <= 64) {
                        const maybeNotLoaded = decodePdfSearchJsonOutput(candidate);
                        if (isNotLoadedSearchIndexAnswer(maybeNotLoaded)) {
                            residentState.supportsResidentOps = true;
                            residentState.loadedByPath.delete(command.indexPath);
                        } else {
                            residentState.supportsResidentOps = true;
                            output = candidate;
                        }
                    } else {
                        residentState.supportsResidentOps = true;
                        output = candidate;
                    }
                } catch (error) {
                    if (error instanceof PdfSearchNativeError && error.code === 'invalid-request') {
                        residentState.supportsResidentOps = false;
                        residentState.loadedByPath.delete(command.indexPath);
                    } else {
                        throw error;
                    }
                }
            }

            if (output === null) {
                const request = encodePdfSearchWasmRequest(
                    {
                        op: 'search',
                        ...headerFields,
                    },
                    loaded.bytes,
                );
                output = runWithPressureGuard(request);
            }

            const spilled = await maybeSpillJsonResponse(output, responsePath, responseMaxBytes, telemetry);
            if (spilled !== null) {
                if (!loaded.fromCache) {
                    indexCache?.set(command.indexPath, command.documentRevision, loaded.bytes, loaded.cacheToken, loaded.fileStamp);
                }
                if (runner.memoryBytes() > 0 && loaded.bytes.byteLength <= PDF_SEARCH_WASM_RESIDENT_CACHE_MAX_BYTES) {
                    recordRunnerResidentLoaded(residentState, command.indexPath, command.documentRevision, loaded.fileStamp);
                }
                return spilled;
            }
            const decoded = decodePdfSearchJsonOutput(output);
            if (isStaleSearchIndexAnswer(decoded)) {
                residentState.loadedByPath.delete(command.indexPath);
                indexCache?.evict(command.indexPath);
            } else {
                if (!loaded.fromCache) {
                    indexCache?.set(command.indexPath, command.documentRevision, loaded.bytes, loaded.cacheToken, loaded.fileStamp);
                }
                if (runner.memoryBytes() > 0 && loaded.bytes.byteLength <= PDF_SEARCH_WASM_RESIDENT_CACHE_MAX_BYTES) {
                    recordRunnerResidentLoaded(residentState, command.indexPath, command.documentRevision, loaded.fileStamp);
                }
            }
            return decoded;
        }
        case 'searchPages': {
            const pagesBytes = await resolveCommandPagesBytes(command, maxIndexBytes, telemetry);
            const request = encodePdfSearchWasmRequest(
                {
                    op: 'searchPages',
                    documentRevision: command.documentRevision,
                    ...(command.pageCount === undefined ? {} : {pageCount: command.pageCount}),
                    ...(command.allowRegex === undefined ? {} : {allowRegex: command.allowRegex}),
                    query: command.query,
                    ...(command.limit === undefined ? {} : {limit: command.limit}),
                    ...(command.contextChars === undefined ? {} : {contextChars: command.contextChars}),
                    ...(command.resultOffset === undefined ? {} : {resultOffset: command.resultOffset}),
                    ...(command.matchCase === undefined ? {} : {matchCase: command.matchCase}),
                    ...(command.wholeWord === undefined ? {} : {wholeWord: command.wholeWord}),
                    ...(command.useRegex === undefined ? {} : {useRegex: command.useRegex}),
                    ...(command.pages === undefined ? {} : {pages: command.pages}),
                },
                pagesBytes,
            );
            const output = runWithPressureGuard(request);
            const spilled = await maybeSpillJsonResponse(output, command.responsePath, command.responseMaxBytes, telemetry);
            if (spilled !== null) {
                return spilled;
            }
            return decodePdfSearchJsonOutput(output);
        }
    }
}
