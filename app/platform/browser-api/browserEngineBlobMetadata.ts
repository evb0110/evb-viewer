const transferredOutputBytes = new WeakMap<Blob, Uint8Array<ArrayBuffer>>();
const sourceCacheKeys = new WeakMap<Blob, string>();

/** Associates a zero-copy transferred buffer with the `Blob` wrapper returned by `runBrowserEngine`. */
export function registerTransferredEngineBlobBytes(blob: Blob, bytes: Uint8Array<ArrayBuffer>) {
    transferredOutputBytes.set(blob, bytes);
}

/** Claims the transferred buffer backing `blob` once, avoiding an extra `blob.arrayBuffer()` copy. */
export function takeTransferredEngineBlobBytes(blob: Blob): Uint8Array<ArrayBuffer> | null {
    const bytes = transferredOutputBytes.get(blob);
    if (!bytes) {
        return null;
    }
    transferredOutputBytes.delete(blob);
    return bytes;
}

/** Tags an immutable revision `Blob` with its cache key for worker affinity and block caching. */
export function tagBrowserEngineSourceBlob(blob: Blob, cacheKey: string): Blob {
    sourceCacheKeys.set(blob, cacheKey);
    return blob;
}

/** Reads the immutable revision cache key previously tagged on `blob`, if any. */
export function readBrowserEngineSourceCacheKey(blob: Blob | undefined): string | undefined {
    return blob ? sourceCacheKeys.get(blob) : undefined;
}
