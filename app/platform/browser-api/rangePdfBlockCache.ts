const DEFAULT_BLOCK_BYTES = 64 * 1024;
const DEFAULT_MAX_CACHE_BYTES = 4 * 1024 * 1024;
const DEFAULT_MAX_CACHED_BLOCKS = 64;
const DEFAULT_UNCACHED_READ_BYTES = 256 * 1024;
const DEFAULT_DIRECT_CHUNK_BYTES = 1024 * 1024;

export interface IAsyncRangeBlockReaderOptions {
    totalLength: number;
    maxRangeBytes: number;
    fetchRange: (offset: number, length: number) => Promise<Uint8Array>;
    blockBytes?: number | undefined;
    maxCacheBytes?: number | undefined;
    uncachedReadThresholdBytes?: number | undefined;
}

export interface IAsyncRangeBlockReaderStats {
    readonly blockBytes: number;
    readonly maxCachedBlocks: number;
    readonly cachedBlocks: number;
    readonly cacheHits: number;
    readonly cacheMisses: number;
    readonly directReads: number;
    readonly fetchedRanges: number;
    readonly fetchedBytes: number;
}

export interface IAsyncRangeBlockReader {
    readonly size: number;
    readonly maxRangeBytes: number;
    read(offset: number, length: number, writeSlice: (chunk: Uint8Array, destOffset: number) => void): Promise<void>;
    readInto(into: Uint8Array, offset: number): Promise<void>;
    clear(): void;
    stats(): IAsyncRangeBlockReaderStats;
}

function assertPositiveSafeInteger(value: number, label: string) {
    if (!Number.isSafeInteger(value) || value < 1) {
        throw new RangeError(`${label} must be a positive safe integer`);
    }
}

/**
 * Asynchronous positional range reader backed by a bounded LRU block cache.
 *
 * Guarantees:
 * - Every `fetchRange(offset, length)` call satisfies `1 <= length <= maxRangeBytes`
 *   and `0 <= offset` with `offset + length <= totalLength`.
 * - At most one `fetchRange` call is in flight at any time.
 * - Overlapping small reads reuse cached blocks (<= `maxCacheBytes`, default 4 MiB)
 *   without repeating range fetches, while large reads stream directly in bounded
 *   sequential chunks without thrashing the xref/page-tree cache.
 */
export function createAsyncRangeBlockReader(options: IAsyncRangeBlockReaderOptions): IAsyncRangeBlockReader {
    const {totalLength, maxRangeBytes, fetchRange} = options;
    assertPositiveSafeInteger(totalLength, 'PDF length');
    assertPositiveSafeInteger(maxRangeBytes, 'PDF maxRangeBytes');

    const requestedBlockBytes = options.blockBytes ?? DEFAULT_BLOCK_BYTES;
    assertPositiveSafeInteger(requestedBlockBytes, 'PDF cache block size');
    const requestedMaxCacheBytes = options.maxCacheBytes ?? DEFAULT_MAX_CACHE_BYTES;
    assertPositiveSafeInteger(requestedMaxCacheBytes, 'PDF cache byte budget');

    const blockBytes = Math.min(requestedBlockBytes, maxRangeBytes);
    const maxCachedBlocks = Math.min(DEFAULT_MAX_CACHED_BLOCKS, Math.max(1, Math.floor(requestedMaxCacheBytes / blockBytes)));
    const uncachedThresholdBytes = Math.min(
        options.uncachedReadThresholdBytes ?? DEFAULT_UNCACHED_READ_BYTES,
        blockBytes * maxCachedBlocks,
    );
    const directChunkBytes = Math.min(DEFAULT_DIRECT_CHUNK_BYTES, maxRangeBytes);

    const blocks = new Map<number, Uint8Array>();
    let inFlight = false;
    let cacheHits = 0;
    let cacheMisses = 0;
    let directReads = 0;
    let fetchedRanges = 0;
    let fetchedBytes = 0;

    async function fetchCheckedRange(offset: number, length: number): Promise<Uint8Array> {
        if (inFlight) {
            throw new Error('Concurrent range read is forbidden');
        }
        if (
            !Number.isSafeInteger(offset) ||
            !Number.isSafeInteger(length) ||
            offset < 0 ||
            length < 1 ||
            length > maxRangeBytes ||
            offset + length > totalLength
        ) {
            throw new RangeError('Requested PDF range is outside bounds');
        }
        inFlight = true;
        try {
            const bytes = await fetchRange(offset, length);
            if (!(bytes instanceof Uint8Array) || bytes.byteLength !== length) {
                throw new Error('The document ended before its cross-reference said');
            }
            fetchedRanges += 1;
            fetchedBytes += bytes.byteLength;
            return bytes;
        } finally {
            inFlight = false;
        }
    }

    async function readBlock(blockIndex: number): Promise<Uint8Array> {
        const cached = blocks.get(blockIndex);
        if (cached !== undefined) {
            blocks.delete(blockIndex);
            blocks.set(blockIndex, cached);
            cacheHits += 1;
            return cached;
        }
        const start = blockIndex * blockBytes;
        const length = Math.min(totalLength, start + blockBytes) - start;
        const bytes = await fetchCheckedRange(start, length);
        cacheMisses += 1;
        if (blocks.size >= maxCachedBlocks) {
            const oldestKey = blocks.keys().next().value;
            if (oldestKey !== undefined) {
                blocks.delete(oldestKey);
            }
        }
        blocks.set(blockIndex, bytes);
        return bytes;
    }

    async function read(offset: number, length: number, writeSlice: (chunk: Uint8Array, destOffset: number) => void): Promise<void> {
        if (length === 0) {
            return;
        }
        if (!Number.isSafeInteger(offset) || !Number.isSafeInteger(length) || offset < 0 || length < 0 || offset + length > totalLength) {
            throw new Error('The document ended before its cross-reference said');
        }
        if (length > uncachedThresholdBytes) {
            directReads += 1;
            for (let done = 0; done < length; done += directChunkBytes) {
                const count = Math.min(directChunkBytes, length - done);
                const chunk = await fetchCheckedRange(offset + done, count);
                writeSlice(chunk, done);
            }
            return;
        }
        let done = 0;
        while (done < length) {
            const currentOffset = offset + done;
            const blockIndex = Math.floor(currentOffset / blockBytes);
            const from = currentOffset - blockIndex * blockBytes;
            const block = await readBlock(blockIndex);
            const count = Math.min(length - done, block.byteLength - from);
            if (count <= 0) {
                throw new Error('The document ended before its cross-reference said');
            }
            writeSlice(block.subarray(from, from + count), done);
            done += count;
        }
    }

    return {
        size: totalLength,
        maxRangeBytes,
        read,
        readInto(into: Uint8Array, offset: number) {
            return read(offset, into.byteLength, (chunk, destOffset) => {
                into.set(chunk, destOffset);
            });
        },
        clear() {
            blocks.clear();
        },
        stats() {
            return {
                blockBytes,
                maxCachedBlocks,
                cachedBlocks: blocks.size,
                cacheHits,
                cacheMisses,
                directReads,
                fetchedRanges,
                fetchedBytes,
            };
        },
    };
}
