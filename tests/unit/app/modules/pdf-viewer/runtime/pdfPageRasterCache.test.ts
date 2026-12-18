// @vitest-environment happy-dom

import { describe, expect, it, vi } from 'vitest';
import { requirePageNumber } from '@contracts/pageNumbers';
import { createWorkspaceSurfaceBudgetController } from '@app/modules/document-viewer/runtime/workspaceSurfaceBudgetController';
import { createPdfPageRasterCache } from '@app/modules/pdf-viewer/runtime/rendering/pdfPageRasterCache';

const first = requirePageNumber(1);
const second = requirePageNumber(2);
function canvas() {
    const surface = document.createElement('canvas');
    surface.width = 800;
    surface.height = 1_000;
    return surface;
}

describe('PDF raster retention', () => {
    it('transfers the original full-density pixels only to a matching view', () => {
        const budget = createWorkspaceSurfaceBudgetController(8_000_000);
        const dispose = vi.fn();
        const cache = createPdfPageRasterCache('test', 1_600_000, dispose);
        const surface = canvas();
        document.body.append(surface);
        expect(cache.retain(budget, first, 'original', surface)).toBe(true);
        expect(surface.isConnected).toBe(false);
        expect(budget.getSnapshot()).toMatchObject({ reservedBytes: 3_200_000, reclaimableBytes: 3_200_000 });
        expect(cache.take(second, 'original', 800, 1_000)).toBeNull();
        expect(cache.take(first, 'edited', 800, 1_000)).toBeNull();
        expect(cache.take(first, 'original', 800, 999)).toBeNull();
        expect(cache.take(first, 'original', 800, 1_000)).toBe(surface);
        expect(cache.take(first, 'original', 800, 1_000)).toBeNull();
        expect(budget.getSnapshot().reservedBytes).toBe(0);
        expect(dispose).not.toHaveBeenCalled();
    });

    it('keeps one previous scale per page and releases the oldest entry under pressure', () => {
        const budget = createWorkspaceSurfaceBudgetController(8_000_000);
        const dispose = vi.fn();
        const cache = createPdfPageRasterCache('test', 1_600_000, dispose);
        const older = canvas();
        const recent = canvas();
        cache.retain(budget, first, 'old', older);
        cache.retain(budget, first, 'fit', recent);
        cache.retain(budget, second, 'fit', canvas());
        expect(dispose).toHaveBeenCalledExactlyOnceWith(older);
        const foreground = budget.reserve({ category: 'pdf-page-canvas', scopeId: 'visible', bytes: 4_000_000 });
        expect(dispose).toHaveBeenLastCalledWith(recent);
        expect(cache.take(first, 'fit', 800, 1_000)).toBeNull();
        expect(budget.getSnapshot().reservedBytes).toBe(7_200_000);
        foreground.release();
        cache.clear();
        expect(dispose).toHaveBeenCalledTimes(3);
        expect(budget.getSnapshot().reservedBytes).toBe(0);
    });

    it('does not copy or shrink an oversized page or evict a live page to store a spare', () => {
        const budget = createWorkspaceSurfaceBudgetController(8_000_000);
        const dispose = vi.fn();
        const cache = createPdfPageRasterCache('test', 800_000, dispose);
        const oversized = canvas();
        oversized.height += 1;
        expect(cache.retain(budget, first, 'fit', oversized)).toBe(false);
        expect(oversized.height).toBe(1_001);
        const surface = canvas();
        const live = budget.reserve({ category: 'pdf-page-canvas', scopeId: 'live', bytes: 5_000_000 });
        expect(cache.retain(budget, first, 'fit', surface)).toBe(false);
        live.release();
        budget.setPressureLevel('moderate');
        expect(cache.retain(budget, first, 'fit', surface)).toBe(false);
        expect(dispose).not.toHaveBeenCalled();
        expect(budget.getSnapshot().reservedBytes).toBe(0);
    });
});
