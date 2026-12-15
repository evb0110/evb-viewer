import type { IPdfDocument } from '@app/types/pdfDocument';

/**
 * Decoded display-list images shared by every view of an open document, so a
 * zoom repaint or a linked view reuses them instead of decoding the resource
 * again. One budget covers all documents; the oldest image goes first. At
 * device-pixel target sizes, 24 MiB holds ~3 Retina pages or ~12 1x fast-scroll pages.
 */
export const PDF_PAGE_IMAGE_CACHE_BYTES = 24 * 1024 * 1024;

export interface IPdfPageImageLease {
    readonly bitmap: ImageBitmap;
    release(): void;
}

interface IDocumentImages {
    readonly teardown: AbortSignal;
    readonly entries: Map<string, IEntry>;
}

interface IEntry {
    readonly key: string;
    readonly bitmap: ImageBitmap;
    readonly bytes: number;
    readonly owner: IDocumentImages | null;
    leases: number;
    cached: boolean;
}

const documents = new WeakMap<IPdfDocument, IDocumentImages>();
const lru = new Set<IEntry>();
let cachedBytes = 0;

function closeIfUnused(entry: IEntry) {
    if (!entry.cached && entry.leases === 0) {
        entry.bitmap.close();
    }
}

function drop(entry: IEntry) {
    if (!entry.cached) {
        return;
    }
    entry.cached = false;
    lru.delete(entry);
    entry.owner?.entries.delete(entry.key);
    cachedBytes -= entry.bytes;
    closeIfUnused(entry);
}

function lease(entry: IEntry): IPdfPageImageLease {
    entry.leases += 1;
    let released = false;
    return {
        bitmap: entry.bitmap,
        release() {
            if (!released) {
                released = true;
                entry.leases -= 1;
                closeIfUnused(entry);
            }
        },
    };
}

// The page cache aborts `teardown` when it gives up the document: on close,
// on a revision swap and when an inactive tab sheds its caches. Pages leased
// afterwards carry a new signal and start an empty generation.
function resolveDocumentImages(document: IPdfDocument, teardown: AbortSignal | undefined) {
    if (!teardown || teardown.aborted) {
        return null;
    }
    const current = documents.get(document);
    if (current?.teardown === teardown) {
        return current;
    }
    const images: IDocumentImages = { teardown, entries: new Map() };
    documents.set(document, images);
    teardown.addEventListener(
        'abort',
        () => {
            for (const entry of [...images.entries.values()]) {
                drop(entry);
            }
            if (documents.get(document) === images) {
                documents.delete(document);
            }
        },
        { once: true },
    );
    return images;
}

export function acquirePdfPageImage(document: IPdfDocument, teardown: AbortSignal | undefined, key: string) {
    const entry = resolveDocumentImages(document, teardown)?.entries.get(key);
    if (!entry) {
        return null;
    }
    lru.delete(entry);
    lru.add(entry);
    return lease(entry);
}

/** Takes ownership of `bitmap`. It stays cached only while its document generation is live. */
export function storePdfPageImage(document: IPdfDocument, teardown: AbortSignal | undefined, key: string, bitmap: ImageBitmap) {
    const owner = resolveDocumentImages(document, teardown);
    const bytes = bitmap.width * bitmap.height * 4;
    const existing = owner?.entries.get(key);
    if (existing) {
        // Another view decoded the same image first.
        bitmap.close();
        lru.delete(existing);
        lru.add(existing);
        return lease(existing);
    }
    const cached = owner !== null && bytes <= PDF_PAGE_IMAGE_CACHE_BYTES;
    const entry: IEntry = { key, bitmap, bytes, owner, leases: 0, cached };
    if (cached) {
        for (const oldest of lru) {
            if (cachedBytes + bytes <= PDF_PAGE_IMAGE_CACHE_BYTES) {
                break;
            }
            drop(oldest);
        }
        owner.entries.set(key, entry);
        lru.add(entry);
        cachedBytes += bytes;
    }
    return lease(entry);
}
