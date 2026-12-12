import { describe, expect, it } from 'vitest';
import { resolvePdfRasterResidencyPlan } from '@app/modules/pdf-viewer/runtime/rendering/resolvePdfRasterResidencyPlan';

describe('PDF raster residency planning', () => {
    it('uses spare aggregate pixels for farther pages only after nearer pairs', () => {
        const plan = resolvePdfRasterResidencyPlan({
            mountedPages: [7, 8, 9, 10, 11, 12, 13],
            visibleRange: {
                start: 10,
                end: 10,
            },
            bufferRadius: 3,
            maxBufferPixels: 100,
            estimatePagePixels: (pageNumber) => (pageNumber === 10 ? 1000 : 10),
        });

        expect(plan.bufferPages).toEqual([11, 9, 12, 8, 13, 7]);
        expect(plan.estimatedBufferPixels).toBe(60);
    });

    it('never charges visible pages against the aggregate buffer budget', () => {
        const plan = resolvePdfRasterResidencyPlan({
            mountedPages: [4, 5, 6, 7],
            visibleRange: {
                start: 5,
                end: 6,
            },
            bufferRadius: 1,
            maxBufferPixels: 20,
            estimatePagePixels: (page) => (page === 5 || page === 6 ? 100 : 10),
        });

        expect(plan.visiblePages).toEqual([5, 6]);
        expect(plan.bufferPages).toEqual([7, 4]);
        expect(plan.estimatedBufferPixels).toBe(20);
    });

    it('uses the full width of the next spread when two spreads cannot fit at reading resolution', () => {
        const plan = resolvePdfRasterResidencyPlan({
            mountedPages: [8, 9, 10, 11, 12],
            visibleRange: { start: 10, end: 10 },
            bufferRadius: 2,
            maxBufferPixels: 32_000_000,
            preferredDirection: -1,
            estimatePagePixels: () => 21_600_000,
        });

        expect(plan.bufferPages).toEqual([9]);
        expect(plan.estimatedBufferPixels).toBe(21_600_000);
    });

    it('keeps nearby scans for the return trip while giving the last slot to the direction of travel', () => {
        const plan = (preferredDirection: -1 | 1) =>
            resolvePdfRasterResidencyPlan({
                mountedPages: [5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15],
                visibleRange: { start: 10, end: 10 },
                bufferRadius: 4,
                maxBufferPixels: 67_108_864,
                preferredDirection,
                estimatePagePixels: () => 9_000_000,
            });
        expect(plan(1).bufferPages).toEqual([11, 12, 13, 14, 9, 8, 7]);
        expect(plan(-1).bufferPages).toEqual([9, 8, 7, 6, 11, 12, 13]);
    });

    it('biases buffer admission in the preferred scroll direction when forwarding preferredDirection', () => {
        const downPlan = resolvePdfRasterResidencyPlan({
            mountedPages: [8, 9, 10, 11, 12],
            visibleRange: {
                start: 10,
                end: 10,
            },
            bufferRadius: 2,
            maxBufferPixels: 20,
            preferredDirection: 1,
            estimatePagePixels: () => 10,
        });
        expect(downPlan.bufferPages).toEqual([11, 12]);

        const upPlan = resolvePdfRasterResidencyPlan({
            mountedPages: [8, 9, 10, 11, 12],
            visibleRange: {
                start: 10,
                end: 10,
            },
            bufferRadius: 2,
            maxBufferPixels: 20,
            preferredDirection: -1,
            estimatePagePixels: () => 10,
        });
        expect(upPlan.bufferPages).toEqual([9, 8]);
    });
});
