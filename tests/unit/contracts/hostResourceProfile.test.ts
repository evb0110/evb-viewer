import { describe, expect, it } from 'vitest';
import {
    createMemoryPressureHysteresis,
    decodeHostResourceProfileSnapshot,
    HOST_PRESSURE_RECOVERY_HYSTERESIS_BYTES,
    isConstrainedHostMemory,
    resolveConstrainedEmptyEngineHostKeepaliveMs,
    resolveConstrainedIdleStatefulLaneTtlMs,
    resolveDetectedHostResourceTier,
    resolveEffectiveHostResourceTier,
    resolveEngineHostRetention,
    resolveEngineHostRetentionBand,
    resolveHostPhysicalMemoryClass,
    resolveHostPressureReserveBytes,
    resolveHostRasterPoolBytes,
    resolveHostTimeoutScale,
    usesSoftwareCanvasRendering,
} from '@contracts/hostResourceProfile';

const MIB = 1024 ** 2;
const GIB = 1024 ** 3;

describe('host resource profile contract', () => {
    it('detects software fallback only on canonical canvas rendering features', () => {
        expect(
            usesSoftwareCanvasRendering({
                '2d_canvas': 'enabled',
                gpu_compositing: 'disabled_software',
                rasterization: 'enabled',
            }),
        ).toBe(true);
        expect(
            usesSoftwareCanvasRendering({
                '2d_canvas': 'enabled',
                gpu_compositing: 'enabled',
                rasterization: 'enabled',
                webgl: 'disabled_software',
            }),
        ).toBe(false);
    });

    it.each([
        [0, 16 * GIB, 'medium'],
        [8, 16 * GIB, 'high'],
        [8, 16 * GIB - 1, 'medium'],
    ])('resolves %s logical CPUs and %s RAM bytes to %s', (logicalCpus, totalRamBytes, expectedTier) => {
        expect(
            resolveDetectedHostResourceTier({
                logicalCpus,
                totalRamBytes,
            }),
        ).toBe(expectedTier);
    });

    it.each([
        ['high', 'low', 'low'],
        ['medium', 'high', 'high'],
    ] as const)('resolves detected %s with mode %s to %s', (detectedTier, performanceMode, expectedTier) => {
        expect(resolveEffectiveHostResourceTier(detectedTier, performanceMode)).toBe(expectedTier);
    });

    it.each([
        { detectedTier: 'future' },
        { logicalCpus: 1.5 },
        { tier: 'medium' },
        {
            performanceMode: 'low',
            tier: 'high',
        },
    ])('rejects an invalid snapshot override $0', (override) => {
        expect(
            decodeHostResourceProfileSnapshot({
                logicalCpus: 8,
                totalRamBytes: 16 * GIB,
                safeMode: false,
                gpuStatus: { webgl: 'enabled' },
                detectedTier: 'high',
                performanceMode: 'auto',
                tier: 'high',
                ...override,
            }),
        ).toBeNull();
    });

    it('classifies positive constrained physical RAM without changing >4 GiB or unknown-RAM behavior', () => {
        expect(resolveHostPhysicalMemoryClass(2 * GIB)).toBe('very-low-2g');
        expect(resolveHostPhysicalMemoryClass(4 * GIB)).toBe('very-low-4g');
        expect(resolveHostPhysicalMemoryClass(Math.round(4.1 * GIB))).toBe('standard');
        expect(resolveHostPhysicalMemoryClass(8 * GIB)).toBe('standard');
        expect(resolveHostPhysicalMemoryClass(12 * GIB)).toBe('standard');
        expect(resolveHostPhysicalMemoryClass(16 * GIB)).toBe('standard');
        expect(resolveHostPhysicalMemoryClass(32 * GIB)).toBe('standard');
        expect(resolveHostPhysicalMemoryClass(0)).toBe('standard');
        expect(resolveHostPhysicalMemoryClass(-1)).toBe('standard');
        expect(resolveHostPhysicalMemoryClass(Number.NaN)).toBe('standard');

        expect(isConstrainedHostMemory(2 * GIB)).toBe(true);
        expect(isConstrainedHostMemory(4 * GIB)).toBe(true);
        expect(isConstrainedHostMemory(Math.round(4.1 * GIB))).toBe(false);
        expect(isConstrainedHostMemory(0)).toBe(false);

        // Existing tier classification for 8-12 GiB hosts stays unchanged.
        expect(resolveDetectedHostResourceTier({ logicalCpus: 4, totalRamBytes: 8 * GIB })).toBe('low');
        expect(resolveDetectedHostResourceTier({ logicalCpus: 4, totalRamBytes: 12 * GIB })).toBe('low');
        expect(resolveDetectedHostResourceTier({ logicalCpus: 8, totalRamBytes: 12 * GIB })).toBe('medium');

        // Raster pool before pressure scaling.
        expect(resolveHostRasterPoolBytes(2 * GIB)).toBe(128 * MIB);
        expect(resolveHostRasterPoolBytes(4 * GIB)).toBe(192 * MIB);
        expect(resolveHostRasterPoolBytes(Math.round(4.1 * GIB))).toBe(Math.round(4.1 * GIB) * 0.06);
        expect(resolveHostRasterPoolBytes(8 * GIB)).toBe(8 * GIB * 0.06);
        expect(resolveHostRasterPoolBytes(32 * GIB)).toBe(1536 * MIB);
        expect(resolveHostRasterPoolBytes(0)).toBeNull();

        // Timeout scale and engine TTL tables.
        expect(resolveHostTimeoutScale(2 * GIB)).toBe(2);
        expect(resolveHostTimeoutScale(4 * GIB)).toBe(2);
        expect(resolveHostTimeoutScale(Math.round(4.1 * GIB))).toBe(1);
        expect(resolveHostTimeoutScale(8 * GIB)).toBe(1);
        expect(resolveHostTimeoutScale(0)).toBe(1);

        expect(resolveConstrainedEmptyEngineHostKeepaliveMs(2 * GIB, 30_000)).toBe(5_000);
        expect(resolveConstrainedEmptyEngineHostKeepaliveMs(4 * GIB, 30_000)).toBe(10_000);
        expect(resolveConstrainedEmptyEngineHostKeepaliveMs(8 * GIB, 30_000)).toBe(30_000);
        expect(resolveConstrainedEmptyEngineHostKeepaliveMs(0, 30_000)).toBe(30_000);

        expect(resolveConstrainedIdleStatefulLaneTtlMs(2 * GIB, 30_000)).toBe(10_000);
        expect(resolveConstrainedIdleStatefulLaneTtlMs(4 * GIB, 30_000)).toBe(20_000);
        expect(resolveConstrainedIdleStatefulLaneTtlMs(8 * GIB, 30_000)).toBe(30_000);
        expect(resolveConstrainedIdleStatefulLaneTtlMs(8 * GIB, 60_000)).toBe(60_000);

        // RAM-keyed engine host retention bands stay independent of isConstrainedHostMemory.
        expect(resolveEngineHostRetentionBand(2 * GIB)).toBe('very-low-2g');
        expect(resolveEngineHostRetentionBand(4 * GIB)).toBe('very-low-4g');
        expect(resolveEngineHostRetentionBand(Math.round(4.1 * GIB))).toBe('compact-8g');
        expect(resolveEngineHostRetentionBand(8 * GIB)).toBe('compact-8g');
        expect(resolveEngineHostRetentionBand(Math.round(8.1 * GIB))).toBe('standard');
        expect(resolveEngineHostRetentionBand(16 * GIB)).toBe('standard');
        expect(resolveEngineHostRetentionBand(0)).toBe('standard');

        expect(resolveEngineHostRetention(2 * GIB)).toEqual({
            emptyKeepaliveMs: 5_000,
            maxIdleFamilies: 1,
            warmPoolIdleTtlMs: 5_000,
        });
        expect(resolveEngineHostRetention(4 * GIB)).toEqual({
            emptyKeepaliveMs: 10_000,
            maxIdleFamilies: 1,
            warmPoolIdleTtlMs: 10_000,
        });
        expect(resolveEngineHostRetention(8 * GIB)).toEqual({
            emptyKeepaliveMs: 10_000,
            maxIdleFamilies: 2,
            warmPoolIdleTtlMs: 10_000,
        });
        expect(resolveEngineHostRetention(16 * GIB)).toEqual({
            emptyKeepaliveMs: 30_000,
            maxIdleFamilies: null,
            warmPoolIdleTtlMs: 30_000,
        });
        expect(resolveEngineHostRetention(0)).toEqual({
            emptyKeepaliveMs: 30_000,
            maxIdleFamilies: null,
            warmPoolIdleTtlMs: 30_000,
        });

        expect(resolveHostPressureReserveBytes(2 * GIB)).toBe(384 * MIB);
        expect(resolveHostPressureReserveBytes(4 * GIB)).toBe(512 * MIB);
        expect(resolveHostPressureReserveBytes(8 * GIB)).toBe(768 * MIB);
        expect(resolveHostPressureReserveBytes(Math.round(8.1 * GIB))).toBeNull();
        expect(resolveHostPressureReserveBytes(16 * GIB)).toBeNull();
        expect(resolveHostPressureReserveBytes(0)).toBeNull();
    });

    it('applies hysteresis for moderate entry, immediate critical entry, and +64 MiB recovery', () => {
        const hysteresis = createMemoryPressureHysteresis({ moderateThresholdBytes: 512 * MIB });

        // Single dip below moderate does not trigger; healthy sample resets counter.
        expect(hysteresis.sample(450 * MIB)).toBe('none');
        expect(hysteresis.sample(520 * MIB)).toBe('none');
        expect(hysteresis.sample(450 * MIB)).toBe('none');
        expect(hysteresis.sample(450 * MIB)).toBe('moderate');

        // Deadband below moderate + 64 MiB keeps moderate.
        expect(hysteresis.sample(512 * MIB + HOST_PRESSURE_RECOVERY_HYSTERESIS_BYTES - 1)).toBe('moderate');
        expect(hysteresis.sample(576 * MIB)).toBe('moderate');
        expect(hysteresis.sample(576 * MIB)).toBe('moderate');
        expect(hysteresis.sample(576 * MIB)).toBe('none');

        // Critical enters immediately on a single sample <= 256 MiB.
        expect(hysteresis.sample(256 * MIB)).toBe('critical');

        // Critical -> moderate requires 3 consecutive samples >= 256 + 64 = 320 MiB.
        expect(hysteresis.sample(319 * MIB)).toBe('critical');
        expect(hysteresis.sample(320 * MIB)).toBe('critical');
        expect(hysteresis.sample(320 * MIB)).toBe('critical');
        expect(hysteresis.sample(320 * MIB)).toBe('moderate');

        // Critical -> none directly after 3 consecutive samples >= 576 MiB.
        expect(hysteresis.sample(200 * MIB)).toBe('critical');
        expect(hysteresis.sample(600 * MIB)).toBe('critical');
        expect(hysteresis.sample(600 * MIB)).toBe('critical');
        expect(hysteresis.sample(600 * MIB)).toBe('none');
    });
});
