import { describe, expect, it } from 'vitest';
import { resolveWorkspaceMemoryBudget } from '@app/modules/document-viewer/runtime/workspaceMemoryBudget';
import { resolvePerformanceProfile } from '@app/utils/performanceProfile';

const GIB = 1024 ** 3;
const MIB = 1024 ** 2;

describe('workspace memory budget', () => {
    it('keeps two protected visible rasters of a mobile browser inside its raster cap under a manual high tier', () => {
        const performanceProfile = resolvePerformanceProfile({
            mobile: true,
            performanceMode: 'high',
            hardwareConcurrency: 8,
        });
        const budget = resolveWorkspaceMemoryBudget({ performanceProfile });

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
    ])('adapts the warm-viewer target to $level pressure', ({ level, targetWarmViewers }) => {
        expect(
            resolveWorkspaceMemoryBudget({
                environment: {
                    totalMemoryBytes: 32 * GIB,
                    hardwareConcurrency: 8,
                },
                pressure: level ? { level } : undefined,
            }).targetWarmViewers,
        ).toBe(targetWarmViewers);
    });

    it('enforces exact constrained desktop budgets on 2 GiB and 4 GiB hosts even under manual performance modes', () => {
        for (const performanceMode of ['auto', 'low', 'medium', 'high'] as const) {
            const healthy2g = resolveWorkspaceMemoryBudget({
                environment: { totalMemoryBytes: 2 * GIB, hardwareConcurrency: 4, performanceMode },
            });
            const moderate2g = resolveWorkspaceMemoryBudget({
                environment: { totalMemoryBytes: 2 * GIB, hardwareConcurrency: 4, performanceMode },
                pressure: { level: 'moderate' },
            });
            const critical2g = resolveWorkspaceMemoryBudget({
                environment: { totalMemoryBytes: 2 * GIB, hardwareConcurrency: 4, performanceMode },
                pressure: { level: 'critical' },
            });
            expect(healthy2g.maxRasterSurfaceBytes).toBe(128 * MIB);
            expect(healthy2g.systemFreeReserveBytes).toBe(384 * MIB);
            expect([healthy2g.targetWarmViewers, moderate2g.targetWarmViewers, critical2g.targetWarmViewers]).toEqual([0, 0, 0]);

            const healthy4g = resolveWorkspaceMemoryBudget({
                environment: { totalMemoryBytes: 4 * GIB, hardwareConcurrency: 4, performanceMode },
            });
            const moderate4g = resolveWorkspaceMemoryBudget({
                environment: { totalMemoryBytes: 4 * GIB, hardwareConcurrency: 4, performanceMode },
                pressure: { level: 'moderate' },
            });
            const critical4g = resolveWorkspaceMemoryBudget({
                environment: { totalMemoryBytes: 4 * GIB, hardwareConcurrency: 4, performanceMode },
                pressure: { level: 'critical' },
            });
            expect(healthy4g.maxRasterSurfaceBytes).toBe(192 * MIB);
            expect(healthy4g.systemFreeReserveBytes).toBe(512 * MIB);
            expect([healthy4g.targetWarmViewers, moderate4g.targetWarmViewers, critical4g.targetWarmViewers]).toEqual([1, 0, 0]);
        }
    });

    it('leaves >4 GiB (4.1 / 8 / 12 / 16 / 32 GiB) and unknown-RAM desktop hosts completely unchanged', () => {
        const fourPointOneGiB = Math.round(4.1 * GIB);
        for (const [ramBytes, cpus, expectedTier, expectedWarmHealthy, expectedWarmModerate] of [
            [fourPointOneGiB, 4, 'low', 2, 1],
            [8 * GIB, 4, 'low', 2, 1],
            [12 * GIB, 4, 'low', 2, 1],
            [16 * GIB, 8, 'high', 5, 4],
            [32 * GIB, 8, 'high', 5, 4],
        ] as const) {
            const healthy = resolveWorkspaceMemoryBudget({
                environment: { totalMemoryBytes: ramBytes, hardwareConcurrency: cpus },
            });
            const moderate = resolveWorkspaceMemoryBudget({
                environment: { totalMemoryBytes: ramBytes, hardwareConcurrency: cpus },
                pressure: { level: 'moderate' },
            });
            expect(healthy.deviceTier).toBe(expectedTier);
            expect(healthy.maxRasterSurfaceBytes).toBe(Math.min(1536 * MIB, Math.max(128 * MIB, ramBytes * 0.06)));
            expect(healthy.systemFreeReserveBytes).toBe(Math.min(4096 * MIB, Math.max(1024 * MIB, ramBytes * 0.15)));
            expect(healthy.targetWarmViewers).toBe(expectedWarmHealthy);
            expect(moderate.targetWarmViewers).toBe(expectedWarmModerate);
        }

        // Unknown RAM falls back to existing medium tier defaults.
        const unknownRam = resolveWorkspaceMemoryBudget({
            environment: { totalMemoryBytes: 0, hardwareConcurrency: 4 },
        });
        expect(unknownRam.deviceTier).toBe('medium');
        expect(unknownRam.maxRasterSurfaceBytes).toBe(1536 * MIB);
        expect(unknownRam.systemFreeReserveBytes).toBe(1024 * MIB);
        expect(unknownRam.targetWarmViewers).toBe(3);
    });

    it('applies desktop web 128/192 MiB raster fallback only when navigator.deviceMemory positively reports <=2 / <=4', () => {
        expect(resolveWorkspaceMemoryBudget({ environment: { deviceMemory: 2, mobile: false } }).maxRasterSurfaceBytes).toBe(128 * MIB);
        expect(resolveWorkspaceMemoryBudget({ environment: { deviceMemory: 4, mobile: false } }).maxRasterSurfaceBytes).toBe(192 * MIB);
        expect(resolveWorkspaceMemoryBudget({ environment: { deviceMemory: 8, mobile: false } }).maxRasterSurfaceBytes).toBe(1536 * MIB);
        // Absent deviceMemory stays unchanged (medium fallback = 1536 MiB).
        expect(resolveWorkspaceMemoryBudget({ environment: { mobile: false, hardwareConcurrency: 4 } }).maxRasterSurfaceBytes).toBe(
            1536 * MIB,
        );
        // Mobile stays unchanged at MOBILE_RASTER_BUDGET_MAX_BYTES (384 MiB) even if deviceMemory <= 2.
        expect(resolveWorkspaceMemoryBudget({ environment: { deviceMemory: 2, mobile: true } }).maxRasterSurfaceBytes).toBe(384 * MIB);
    });

    it('tightens workstation raster surface budget on verified software-GPU hosts without altering hardware hosts', () => {
        const hardwareBudget = resolveWorkspaceMemoryBudget({
            environment: {
                totalMemoryBytes: 32 * GIB,
                hardwareConcurrency: 24,
                softwareGpu: false,
            },
        });
        const softwareBudget = resolveWorkspaceMemoryBudget({
            environment: {
                totalMemoryBytes: 32 * GIB,
                hardwareConcurrency: 24,
                softwareGpu: true,
            },
        });

        expect(hardwareBudget.maxRasterSurfaceBytes).toBe(1536 * MIB);
        expect(softwareBudget.maxRasterSurfaceBytes).toBe(256 * MIB);
    });
});
