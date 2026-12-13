const DEFAULT_BLOCK_BYTES = 64 * 1024;
const DEFAULT_MAX_CACHE_BYTES = 1024 * 1024;
const DEFAULT_MAX_CACHED_BLOCKS = 64;
const DEFAULT_UNCACHED_READ_BYTES = 256 * 1024;
const DEFAULT_DIRECT_CHUNK_BYTES = 1024 * 1024;

export interface ISyncByteSource {
    readonly size: number;
    read(into: Uint8Array, at: number): void;
    clearCache?: (() => void) | undefined;
    close?: (() => void) | undefined;
}

export interface ISyncBoundedBlockBacking {
    readBlock(at: number, length: number): Uint8Array;
    readDirect(into: Uint8Array, at: number): void;
    close?: (() => void) | undefined;
}

/**
 * Synchronous positional reader backed by a bounded 1 MiB LRU block cache so
 * repeated small xref/page-tree reads avoid redundant syscalls without loading
 * large PDFs into JS heap.
 */
export function createSyncBoundedBlockReader(size: number, backing: ISyncBoundedBlockBacking): ISyncByteSource {
    if (!Number.isSafeInteger(size) || size < 1) {
        throw new RangeError('PDF size must be a positive safe integer');
    }
    const maxCachedBlocks = Math.max(1, Math.floor(DEFAULT_MAX_CACHE_BYTES / DEFAULT_BLOCK_BYTES));
    const blocks = new Map<number, Uint8Array>();

    function readBlock(index: number): Uint8Array {
        const cached = blocks.get(index);
        if (cached !== undefined) {
            blocks.delete(index);
            blocks.set(index, cached);
            return cached;
        }
        const start = index * DEFAULT_BLOCK_BYTES;
        const length = Math.min(size, start + DEFAULT_BLOCK_BYTES) - start;
        const bytes = backing.readBlock(start, length);
        if (bytes.byteLength !== length) {
            throw new Error('The document ended before its cross-reference said');
        }
        if (blocks.size >= maxCachedBlocks) {
            const oldestKey = blocks.keys().next().value;
            if (oldestKey !== undefined) {
                blocks.delete(oldestKey);
            }
        }
        blocks.set(index, bytes);
        return bytes;
    }

    return {
        size,
        read(into: Uint8Array, at: number) {
            const length = into.byteLength;
            if (length === 0) {
                return;
            }
            if (!Number.isSafeInteger(at) || at < 0 || at + length > size) {
                throw new Error('The document ended before its cross-reference said');
            }
            if (length > DEFAULT_UNCACHED_READ_BYTES) {
                backing.readDirect(into, at);
                return;
            }
            let done = 0;
            while (done < length) {
                const offset = at + done;
                const blockIndex = Math.floor(offset / DEFAULT_BLOCK_BYTES);
                const from = offset - blockIndex * DEFAULT_BLOCK_BYTES;
                const block = readBlock(blockIndex);
                const count = Math.min(length - done, block.byteLength - from);
                if (count <= 0) {
                    throw new Error('The document ended before its cross-reference said');
                }
                into.set(block.subarray(from, from + count), done);
                done += count;
            }
        },
        clearCache() {
            blocks.clear();
        },
        close() {
            blocks.clear();
            backing.close?.();
        },
    };
}

/** Direct synchronous byte source over an in-memory `Uint8Array`. */
export function createBytesSyncSource(bytes: Uint8Array): ISyncByteSource {
    if (bytes.byteLength < 1) {
        throw new RangeError('PDF bytes must not be empty');
    }
    return {
        size: bytes.byteLength,
        read(into: Uint8Array, at: number) {
            if (into.byteLength === 0) {
                return;
            }
            if (!Number.isSafeInteger(at) || at < 0 || at + into.byteLength > bytes.byteLength) {
                throw new Error('The document ended before its cross-reference said');
            }
            into.set(bytes.subarray(at, at + into.byteLength));
        },
    };
}

export interface ISyncBlobReaderLike {
    readAsArrayBuffer(blob: Blob): ArrayBuffer;
}

/**
 * Synchronous positional reader over a `Blob` inside a Web Worker using
 * `FileReaderSync`, backed by a bounded 1 MiB LRU block cache.
 */
export function createSyncBlobSource(blob: Blob, reader: ISyncBlobReaderLike): ISyncByteSource {
    const readRange = (at: number, length: number): Uint8Array => {
        const raw = reader.readAsArrayBuffer(blob.slice(at, at + length));
        if (raw.byteLength !== length) {
            throw new Error('The document ended before its cross-reference said');
        }
        return new Uint8Array(raw);
    };
    return createSyncBoundedBlockReader(blob.size, {
        readBlock: readRange,
        readDirect(into, at) {
            for (let done = 0; done < into.byteLength; done += DEFAULT_DIRECT_CHUNK_BYTES) {
                const count = Math.min(DEFAULT_DIRECT_CHUNK_BYTES, into.byteLength - done);
                into.set(readRange(at + done, count), done);
            }
        },
    });
}

export interface IAsyncRangeBlockReaderOptions {
    readonly totalLength: number;
    readonly maxRangeBytes: number;
    readonly fetchRange: (offset: number, length: number) => Promise<Uint8Array>;
    readonly blockBytes?: number | undefined;
    readonly maxCacheBytes?: number | undefined;
    readonly uncachedReadThresholdBytes?: number | undefined;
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

function assertPositiveSafeInteger(value: number, label: string): void {
    if (!Number.isSafeInteger(value) || value < 1) {
        throw new RangeError(`${label} must be a positive safe integer`);
    }
}

/**
 * Asynchronous positional range reader backed by a bounded LRU block cache.
 * Enforces `1 <= length <= maxRangeBytes`, at most one in-flight range fetch,
 * and direct chunked streaming for large stream reads.
 */
export function createAsyncRangeBlockReader(options: IAsyncRangeBlockReaderOptions): IAsyncRangeBlockReader {
    const { totalLength, maxRangeBytes, fetchRange } = options;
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
