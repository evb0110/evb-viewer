import {describe, expect, it} from 'vitest';
import {resolveWorkspaceMemoryBudget} from '@app/modules/document-viewer/runtime/workspaceMemoryBudget';
import {resolvePerformanceProfile} from '@app/utils/performanceProfile';

const GIB = 1024 ** 3;
const MIB = 1024 ** 2;

describe('workspace memory budget', () => {
    it('keeps two protected visible rasters of a mobile browser inside its raster cap under a manual high tier', () => {
        const performanceProfile = resolvePerformanceProfile({
            mobile: true,
            performanceMode: 'high',
            hardwareConcurrency: 8,
        });
        const budget = resolveWorkspaceMemoryBudget({performanceProfile});

        expect(performanceProfile.tier).toBe('high');
        expect(budget.maxRasterSurfaceBytes).toBe(384 * MIB);
        expect(2 * 4 * performanceProfile.settledMaxCanvasPixels).toBeLessThanOrEqual(budget.maxRasterSurfaceBytes);
        expect(2 * 4 * performanceProfile.maxBufferCanvasPixels).toBeLessThanOrEqual(budget.maxRasterSurfaceBytes);
    });

    it.each([
        {
            level: 'critical' as const,
            targetWarmViewers: 0,
        },
    ])('adapts the warm-viewer target to $level pressure', ({level, targetWarmViewers}) => {
        expect(
            resolveWorkspaceMemoryBudget({
                environment: {
                    totalMemoryBytes: 32 * GIB,
                    hardwareConcurrency: 8,
                },
                pressure: level ? {level} : undefined,
            }).targetWarmViewers,
        ).toBe(targetWarmViewers);
    });
});
