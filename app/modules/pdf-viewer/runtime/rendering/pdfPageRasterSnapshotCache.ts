export const DEFAULT_PDF_PAGE_RASTER_SNAPSHOT_CACHE_BYTES = 16 * 1024 * 1024;
export const PDF_PAGE_RASTER_SNAPSHOT_MAX_LONG_EDGE_PX = 768;
export const PDF_PAGE_RASTER_SNAPSHOT_MAX_SOURCE_PIXELS = 16 * 1024 * 1024;
const PDF_PAGE_RASTER_SNAPSHOT_MAX_ENTRY_BUDGET_FRACTION = 0.25;

export interface IPdfPageRasterSnapshot {
    readonly bitmap: ImageBitmap;
    readonly width: number;
    readonly height: number;
    readonly cssWidth: number;
    readonly cssHeight: number;
    readonly targetScale: number;
}

interface ISnapshotEntry extends IPdfPageRasterSnapshot {
    readonly bytes: number;
}

export interface IPdfPageRasterSnapshotCache {
    readonly byteSize: number;
    readonly entryCount: number;
    get(key: string): IPdfPageRasterSnapshot | null;
    captureFromCanvas(key: string, sourceCanvas: HTMLCanvasElement, cssWidth: number, cssHeight: number, targetScale: number): boolean;
    delete(key: string): void;
    clear(): void;
}

export function createPdfPageRasterSnapshotCache(maxBytes = DEFAULT_PDF_PAGE_RASTER_SNAPSHOT_CACHE_BYTES): IPdfPageRasterSnapshotCache {
    const budgetBytes = Math.max(0, Math.floor(maxBytes));
    const entries = new Map<string, ISnapshotEntry>();
    let cachedBytes = 0;

    function dropKey(key: string) {
        const existing = entries.get(key);
        if (!existing) {
            return;
        }
        entries.delete(key);
        cachedBytes -= existing.bytes;
        existing.bitmap.close();
    }

    function evictToFit(incomingBytes: number) {
        for (const oldestKey of entries.keys()) {
            if (cachedBytes + incomingBytes <= budgetBytes) {
                break;
            }
            dropKey(oldestKey);
        }
    }

    return {
        get byteSize() {
            return cachedBytes;
        },
        get entryCount() {
            return entries.size;
        },
        get(key: string) {
            const entry = entries.get(key);
            if (!entry) {
                return null;
            }
            // Refresh LRU recency.
            entries.delete(key);
            entries.set(key, entry);
            return entry;
        },
        captureFromCanvas(key: string, sourceCanvas: HTMLCanvasElement, cssWidth: number, cssHeight: number, targetScale: number) {
            if (
                budgetBytes <= 0 ||
                typeof OffscreenCanvas === 'undefined' ||
                sourceCanvas.width <= 0 ||
                sourceCanvas.height <= 0 ||
                !Number.isFinite(cssWidth) ||
                !Number.isFinite(cssHeight) ||
                cssWidth <= 0 ||
                cssHeight <= 0 ||
                !Number.isFinite(targetScale) ||
                targetScale <= 0
            ) {
                return false;
            }
            const sourcePixels = sourceCanvas.width * sourceCanvas.height;
            if (!Number.isFinite(sourcePixels) || sourcePixels > PDF_PAGE_RASTER_SNAPSHOT_MAX_SOURCE_PIXELS) {
                return false;
            }
            const baseW = Math.min(Math.max(1, Math.round(cssWidth)), sourceCanvas.width);
            const baseH = Math.min(Math.max(1, Math.round(cssHeight)), sourceCanvas.height);
            const longEdge = Math.max(baseW, baseH);
            const scale = longEdge > PDF_PAGE_RASTER_SNAPSHOT_MAX_LONG_EDGE_PX ? PDF_PAGE_RASTER_SNAPSHOT_MAX_LONG_EDGE_PX / longEdge : 1;
            const snapW = Math.max(1, Math.round(baseW * scale));
            const snapH = Math.max(1, Math.round(baseH * scale));
            const bytes = snapW * snapH * 4;
            const maxEntryBytes = Math.floor(budgetBytes * PDF_PAGE_RASTER_SNAPSHOT_MAX_ENTRY_BUDGET_FRACTION);
            if (bytes > maxEntryBytes || bytes > budgetBytes) {
                return false;
            }
            let bitmap: ImageBitmap;
            try {
                const offscreen = new OffscreenCanvas(snapW, snapH);
                if (typeof offscreen.getContext !== 'function' || typeof offscreen.transferToImageBitmap !== 'function') {
                    return false;
                }
                const ctx = offscreen.getContext('2d', { alpha: false });
                if (!ctx) {
                    return false;
                }
                ctx.drawImage(sourceCanvas, 0, 0, snapW, snapH);
                bitmap = offscreen.transferToImageBitmap();
            } catch {
                return false;
            }
            dropKey(key);
            evictToFit(bytes);
            entries.set(key, {
                bitmap,
                width: snapW,
                height: snapH,
                cssWidth,
                cssHeight,
                targetScale,
                bytes,
            });
            cachedBytes += bytes;
            return true;
        },
        delete(key: string) {
            dropKey(key);
        },
        clear() {
            for (const entry of entries.values()) {
                entry.bitmap.close();
            }
            entries.clear();
            cachedBytes = 0;
        },
    };
}
