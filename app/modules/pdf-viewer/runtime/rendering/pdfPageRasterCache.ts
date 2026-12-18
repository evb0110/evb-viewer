import type { TPageNumber } from '@contracts/pageNumbers';
import {
    RGBA_BYTES_PER_PIXEL,
    type IWorkspaceSurfaceBudgetController,
    type IWorkspaceSurfaceLease,
} from '@app/modules/document-viewer/public/memoryBudget';

interface ICachedRaster {
    key: string;
    canvas: HTMLCanvasElement;
    lease: IWorkspaceSurfaceLease;
}

/**
 * One previous scale per page. Detached canvases keep their original pixels
 * and are the first surfaces the workspace may reclaim. Taking a canvas
 * transfers it to a render job which already has its own reservation.
 */
export function createPdfPageRasterCache(scopeId: string, maxPixels: number, dispose: (canvas: HTMLCanvasElement) => void) {
    const pages = new Map<TPageNumber, ICachedRaster>();
    let pixels = 0;

    function remove(page: TPageNumber, keep = false) {
        const entry = pages.get(page);
        if (entry) {
            pages.delete(page);
            pixels -= entry.lease.bytes / RGBA_BYTES_PER_PIXEL;
            entry.lease.release();
            if (!keep) {
                dispose(entry.canvas);
            }
        }
    }

    return {
        retain(budget: IWorkspaceSurfaceBudgetController, page: TPageNumber, key: string, canvas: HTMLCanvasElement) {
            const size = canvas.width * canvas.height;
            if (!size || size > maxPixels || budget.getSnapshot().pressureLevel !== 'none') {
                return false;
            }
            remove(page);
            for (const oldest of pages.keys()) {
                if (pixels + size <= maxPixels) {
                    break;
                }
                remove(oldest);
            }
            const bytes = size * RGBA_BYTES_PER_PIXEL;
            const { reservedBytes, effectiveMaxBytes } = budget.getSnapshot();
            if (reservedBytes + bytes > effectiveMaxBytes) {
                return false;
            }
            const lease = budget.tryReserve({
                category: 'pdf-page-canvas',
                scopeId,
                bytes,
                evict: () => remove(page),
            });
            if (!lease) {
                return false;
            }
            canvas.remove();
            pages.set(page, { key, canvas, lease });
            pixels += size;
            return true;
        },
        has(page: TPageNumber, key: string) {
            return pages.get(page)?.key === key;
        },
        take(page: TPageNumber, key: string, width: number, height: number) {
            const entry = pages.get(page);
            if (!entry || entry.key !== key || entry.canvas.width !== width || entry.canvas.height !== height) {
                return null;
            }
            remove(page, true);
            return entry.canvas;
        },
        delete: (page: TPageNumber) => remove(page),
        clear() {
            for (const page of pages.keys()) {
                remove(page);
            }
        },
    };
}
