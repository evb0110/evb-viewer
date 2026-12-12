import { heldBrowserLockNames, holdBrowserLock } from '@app/platform/browser/runBrowserLock';
import { sha256Hex } from '@app/platform/browser/browserStagedArtifact';
import { decodeOcrStructuredPageLayer, encodeOcrStructuredPageLayer } from '@contracts/ocrStructuredPageLayer';
import type { IStorePort } from '@document-store/storePort';
import { OcrFatalJobError, type IOcrRecognizedPage } from '@ocr-core/recognizeOcrPages';
import { isStorageQuotaError } from '@app/utils/storageQuotaError';
import * as v from 'valibot';

const OCR_CHECKPOINT_ROOT = 'ocr-checkpoints';
/** Version 2: a page's serialized structured layer replaced Tesseract's page PDF and its word fitting. */
const CHECKPOINT_VERSION = 2;
const STALE_CHECKPOINT_TTL_MS = 24 * 60 * 60 * 1000;
/** The sweep's own age witness for a directory that carries no `meta.json` timestamp. */
const UNOWNED_SINCE_FILE = 'unowned-since.json';
export const BROWSER_OCR_FINALIZE_MAX_PAGES_PER_CHUNK = 16;
export const BROWSER_OCR_FINALIZE_MAX_CHUNK_BYTES = 2 * 1024 * 1024;
/**
 * Aggregate in-memory fallback ceiling shared across all concurrent browser OCR
 * jobs when OPFS is unavailable or hits storage quota. Generous enough for
 * ordinary no-OPFS documents while preventing unbounded tab OOM.
 */
export const BROWSER_OCR_MEMORY_FALLBACK_MAX_BYTES = 128 * 1024 * 1024;

/** A staged page's record: its layer file is the one whose digest it names. */
const BROWSER_OCR_CHECKPOINT_RECORD_SCHEMA = v.object({
    version: v.literal(CHECKPOINT_VERSION),
    pageNumber: v.pipe(v.number(), v.integer(), v.minValue(1)),
    layerSha256: v.string(),
});
type IBrowserOcrCheckpointRecord = v.InferOutput<typeof BROWSER_OCR_CHECKPOINT_RECORD_SCHEMA>;

const JSON_RECORD_SCHEMA = v.record(v.string(), v.unknown());

/** Pages in page order with their serialized layers, as the text-layer writer reads them. */
export interface IBrowserOcrCheckpointChunk {
    pageNumbers: number[];
    pageLayers: Uint8Array[];
}

export interface IBrowserOcrCheckpointStoreOptions {
    /** Overrides the aggregate memory-fallback ceiling checked by this store (primarily for tests). */
    maxMemoryFallbackBytes?: number;
}

export interface IBrowserOcrCheckpointStore {
    readonly storageKind: 'opfs' | 'memory';
    readonly directory: string;
    stagePage(page: IOcrRecognizedPage): Promise<void>;
    getPageCount(): number;
    iterateChunks(options?: {
        maxPages?: number;
        maxBytes?: number;
        signal?: AbortSignal;
        consume?: boolean;
    }): AsyncGenerator<IBrowserOcrCheckpointChunk>;
    cleanup(): Promise<void>;
}

const activeCheckpointDirs = new Set<string>();
const encoder = new TextEncoder();
const decoder = new TextDecoder();
let aggregateMemoryFallbackBytes = 0;

/** Total checkpoint bytes currently retained in the shared in-memory fallback across all active jobs. */
export function getBrowserOcrMemoryFallbackBytes() {
    return aggregateMemoryFallbackBytes;
}

function pagePaths(dir: string, pageNumber: number) {
    return {
        layer: `${dir}/page-${pageNumber}.layer.json`,
        meta: `${dir}/page-${pageNumber}.json`,
    };
}

function checkpointLockName(dir: string) {
    return `evb-ocr-checkpoint:${dir}`;
}

/** A recorded time no later than `now`; a clock that ran ahead is no witness of age. */
async function readTimestamp(port: Pick<IStorePort, 'read'>, path: string, key: string, now: number) {
    try {
        const parsed: unknown = JSON.parse(decoder.decode(await port.read(path)));
        const record = v.safeParse(JSON_RECORD_SCHEMA, parsed);
        if (!record.success) {
            return null;
        }
        const value = record.output[key];
        return typeof value === 'number' && Number.isFinite(value) && value <= now ? value : null;
    } catch {
        return null;
    }
}

/**
 * Removes the checkpoint directories crashed or closed tabs left behind. A job
 * holds its directory's Web Lock from before its first write until its cleanup,
 * and the browser releases it when the tab goes away, so a locked directory
 * belongs to a live job however old it is. A free one goes once its age witness
 * is past the TTL: when a sweep first found it unowned, else its `meta.json`
 * time (a clock that ran ahead may set that late). Without Web Locks nobody can
 * tell an owner, and nothing is removed.
 */
export async function sweepStaleBrowserOcrCheckpoints(
    port: Pick<IStorePort, 'list' | 'read' | 'writeAtomic' | 'remove'>,
    now = Date.now(),
) {
    if ((await heldBrowserLockNames()) === null) {
        return;
    }
    const entries = await port.list(OCR_CHECKPOINT_ROOT).catch(() => []);
    await Promise.all(
        entries.map(async (name) => {
            const dir = `${OCR_CHECKPOINT_ROOT}/${name}`;
            if (activeCheckpointDirs.has(dir)) {
                return;
            }
            const release = await holdBrowserLock(checkpointLockName(dir)).catch(() => null);
            if (!release) {
                return;
            }
            try {
                // An overlapping sweep or the job's own cleanup may have removed it
                // since the listing; writing its witness would create it again.
                if (!(await port.list(OCR_CHECKPOINT_ROOT).catch((): string[] => [])).includes(name)) {
                    return;
                }
                const witnessedAt =
                    (await readTimestamp(port, `${dir}/${UNOWNED_SINCE_FILE}`, 'since', now)) ??
                    (await readTimestamp(port, `${dir}/meta.json`, 'createdAt', now));
                if (witnessedAt === null) {
                    await port
                        .writeAtomic(`${dir}/${UNOWNED_SINCE_FILE}`, encoder.encode(JSON.stringify({ since: now })))
                        .catch(() => undefined);
                } else if (now - witnessedAt > STALE_CHECKPOINT_TTL_MS) {
                    await port.remove(dir).catch(() => undefined);
                }
            } finally {
                release();
            }
        }),
    );
}

/**
 * Per-job OPFS checkpoint store for browser OCR. Completed pages are flushed to
 * OPFS immediately so JS memory retains only page numbers and byte sizes during
 * multi-page jobs, then read back in bounded chunks during finalization. Falls
 * back to memory transparently when OPFS is unavailable or hits storage quota.
 */
export async function createBrowserOcrCheckpointStore(
    opfsPort: Pick<IStorePort, 'list' | 'read' | 'writeAtomic' | 'remove'> | null,
    jobId: string = crypto.randomUUID(),
    storeOptions: IBrowserOcrCheckpointStoreOptions = {},
): Promise<IBrowserOcrCheckpointStore> {
    const dir = `${OCR_CHECKPOINT_ROOT}/${jobId}`;
    const memoryCeilingBytes = Math.max(0, Math.trunc(storeOptions.maxMemoryFallbackBytes ?? BROWSER_OCR_MEMORY_FALLBACK_MAX_BYTES));
    let durablePort = opfsPort;
    // The browser refused a checkpoint write because this site's storage is full.
    let storageFull = false;
    let hasOpfsDirectory = false;
    let releaseDirectoryLock: (() => void) | null = null;

    if (durablePort) {
        activeCheckpointDirs.add(dir);
        try {
            // Held from before the first write until cleanup, so no tab's sweep takes the directory.
            releaseDirectoryLock = await holdBrowserLock(checkpointLockName(dir));
            if (!releaseDirectoryLock) {
                throw new Error(`OCR checkpoint directory ${dir} is in use`);
            }
            await durablePort.writeAtomic(`${dir}/meta.json`, encoder.encode(JSON.stringify({ createdAt: Date.now() })));
            hasOpfsDirectory = true;
            void sweepStaleBrowserOcrCheckpoints(durablePort);
        } catch (error) {
            storageFull = isStorageQuotaError(error);
            releaseDirectoryLock?.();
            releaseDirectoryLock = null;
            activeCheckpointDirs.delete(dir);
            durablePort = null;
        }
    }

    // Tracks completed pageNumber -> estimated checkpoint bytes (layer + record JSON).
    const stagedBytesByPage = new Map<number, number>();
    // Fallback storage when OPFS is unavailable or hits QuotaExceededError mid-job.
    const memoryFallback = new Map<number, Uint8Array>();
    // Exact bytes reserved in `aggregateMemoryFallbackBytes` for each in-memory page of this store.
    const memoryFallbackBytesByPage = new Map<number, number>();
    // Once OPFS hits QuotaExceededError, route all remaining writes straight to memory
    // so checkpoint staging does not starve `stageAppend` during finalization.
    let opfsWritesExhausted = false;
    let cleanedUp = false;

    const reserveMemoryFallbackPage = (pageNumber: number, bytes: number) => {
        const previous = memoryFallbackBytesByPage.get(pageNumber) ?? 0;
        const delta = bytes - previous;
        if (delta > 0 && aggregateMemoryFallbackBytes + delta > memoryCeilingBytes) {
            throw storageFull
                ? new OcrFatalJobError(
                      "Browser storage is full and the in-memory OCR checkpoint limit was reached. Free this site's storage and try again.",
                      { code: 'OCR_STORAGE_QUOTA_EXCEEDED' },
                  )
                : new OcrFatalJobError(
                      'Browser storage quota was exceeded and the in-memory OCR checkpoint limit was reached. Free browser storage or run OCR on fewer pages at a time.',
                      { code: 'OCR_DOCUMENT_TOO_LARGE' },
                  );
        }
        aggregateMemoryFallbackBytes += delta;
        memoryFallbackBytesByPage.set(pageNumber, bytes);
    };

    const releaseMemoryFallbackPage = (pageNumber: number) => {
        const reserved = memoryFallbackBytesByPage.get(pageNumber);
        if (reserved !== undefined) {
            memoryFallbackBytesByPage.delete(pageNumber);
            aggregateMemoryFallbackBytes = Math.max(0, aggregateMemoryFallbackBytes - reserved);
        }
        memoryFallback.delete(pageNumber);
    };

    const releaseAllMemoryFallback = () => {
        for (const reserved of memoryFallbackBytesByPage.values()) {
            aggregateMemoryFallbackBytes = Math.max(0, aggregateMemoryFallbackBytes - reserved);
        }
        memoryFallbackBytesByPage.clear();
        memoryFallback.clear();
    };

    /** A page's layer, read back from OPFS only when its bytes are those its record's digest names. */
    const readPage = async (pageNumber: number): Promise<{ layer: Uint8Array; fromOpfs: boolean }> => {
        const inMemory = memoryFallback.get(pageNumber);
        if (inMemory) {
            return { layer: inMemory, fromOpfs: false };
        }
        if (!durablePort) {
            throw new Error(`OCR checkpoint missing for page ${pageNumber}`);
        }
        const paths = pagePaths(dir, pageNumber);
        const [layer, metaBytes] = await Promise.all([durablePort.read(paths.layer), durablePort.read(paths.meta)]);
        let parsedMeta: unknown;
        try {
            parsedMeta = JSON.parse(decoder.decode(metaBytes));
        } catch {
            throw new Error(`The recognized text of page ${pageNumber} is damaged; run OCR again`);
        }
        const parsedRecord = v.safeParse(BROWSER_OCR_CHECKPOINT_RECORD_SCHEMA, parsedMeta);
        if (
            !parsedRecord.success ||
            parsedRecord.output.pageNumber !== pageNumber ||
            parsedRecord.output.layerSha256 !== (await sha256Hex(layer)) ||
            decodeOcrStructuredPageLayer(layer) === null
        ) {
            throw new Error(`The recognized text of page ${pageNumber} is damaged; run OCR again`);
        }
        return { layer, fromOpfs: true };
    };

    return {
        get storageKind() {
            return durablePort ? 'opfs' : 'memory';
        },
        directory: dir,
        async stagePage(page) {
            if (cleanedUp) {
                throw new Error('OCR checkpoint store was already cleaned up');
            }
            const layer = encodeOcrStructuredPageLayer(page.layer);
            const record: IBrowserOcrCheckpointRecord = {
                version: CHECKPOINT_VERSION,
                pageNumber: page.pageNumber,
                layerSha256: await sha256Hex(layer),
            };
            const metaBytes = encoder.encode(JSON.stringify(record));
            const totalBytes = layer.byteLength + metaBytes.byteLength;
            if (durablePort && !opfsWritesExhausted) {
                const paths = pagePaths(dir, page.pageNumber);
                try {
                    await durablePort.writeAtomic(paths.layer, layer);
                    await durablePort.writeAtomic(paths.meta, metaBytes);
                    if (cleanedUp) {
                        await Promise.all([durablePort.remove(paths.layer), durablePort.remove(paths.meta)]).catch(() => undefined);
                        throw new Error('OCR checkpoint store was already cleaned up');
                    }
                    releaseMemoryFallbackPage(page.pageNumber);
                    stagedBytesByPage.set(page.pageNumber, totalBytes);
                    return;
                } catch (error) {
                    if (!isStorageQuotaError(error)) {
                        throw error;
                    }
                    // Quota exhausted mid-job: latch writes to memory while keeping `durablePort`
                    // intact for reading already-staged pages and cleaning up on completion/abort.
                    opfsWritesExhausted = true;
                    storageFull = true;
                    await Promise.all([durablePort.remove(paths.layer), durablePort.remove(paths.meta)]).catch(() => undefined);
                }
            }
            if (cleanedUp) {
                throw new Error('OCR checkpoint store was already cleaned up');
            }
            reserveMemoryFallbackPage(page.pageNumber, totalBytes);
            memoryFallback.set(page.pageNumber, layer);
            stagedBytesByPage.set(page.pageNumber, totalBytes);
        },
        getPageCount() {
            return stagedBytesByPage.size;
        },
        async *iterateChunks(options = {}) {
            const maxPages = Math.max(1, options.maxPages ?? BROWSER_OCR_FINALIZE_MAX_PAGES_PER_CHUNK);
            const maxBytes = Math.max(1, options.maxBytes ?? BROWSER_OCR_FINALIZE_MAX_CHUNK_BYTES);
            const consume = options.consume === true;
            const sortedPages = [...stagedBytesByPage.keys()].sort((left, right) => left - right);

            let cursor = 0;
            while (cursor < sortedPages.length) {
                options.signal?.throwIfAborted();
                const batchPageNumbers: number[] = [];
                let batchBytes = 0;
                while (cursor < sortedPages.length && batchPageNumbers.length < maxPages) {
                    const pageNumber = sortedPages[cursor]!;
                    const pageBytes = stagedBytesByPage.get(pageNumber) ?? 0;
                    if (batchPageNumbers.length > 0 && batchBytes + pageBytes > maxBytes) {
                        break;
                    }
                    batchPageNumbers.push(pageNumber);
                    batchBytes += pageBytes;
                    cursor += 1;
                }
                const pageNumbers: number[] = [];
                const pageLayers: Uint8Array[] = [];
                const memoryConsumedPages: number[] = [];
                const opfsRemovals: Array<Promise<void>> = [];
                for (const pageNumber of batchPageNumbers) {
                    options.signal?.throwIfAborted();
                    const entry = await readPage(pageNumber);
                    pageNumbers.push(pageNumber);
                    pageLayers.push(entry.layer);
                    if (consume) {
                        if (entry.fromOpfs && durablePort) {
                            // Free OPFS disk quota as soon as the chunk is loaded into memory,
                            // before the consumer's append writes to OPFS.
                            stagedBytesByPage.delete(pageNumber);
                            const paths = pagePaths(dir, pageNumber);
                            opfsRemovals.push(durablePort.remove(paths.layer).catch(() => undefined));
                            opfsRemovals.push(durablePort.remove(paths.meta).catch(() => undefined));
                        } else {
                            memoryConsumedPages.push(pageNumber);
                        }
                    }
                }
                if (opfsRemovals.length > 0) {
                    await Promise.all(opfsRemovals);
                }
                // Keep fallback memory charged while the consumer's async append holds the buffers,
                // and release on both normal advance and early return/throw.
                try {
                    yield { pageNumbers, pageLayers };
                } finally {
                    if (consume) {
                        for (const pageNumber of memoryConsumedPages) {
                            stagedBytesByPage.delete(pageNumber);
                            releaseMemoryFallbackPage(pageNumber);
                        }
                    }
                }
            }
        },
        async cleanup() {
            if (cleanedUp) {
                return;
            }
            cleanedUp = true;
            stagedBytesByPage.clear();
            releaseAllMemoryFallback();
            if (hasOpfsDirectory && durablePort) {
                await durablePort.remove(dir).catch(() => undefined);
            }
            releaseDirectoryLock?.();
            activeCheckpointDirs.delete(dir);
        },
    };
}
