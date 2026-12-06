import {describe, expect, it} from 'vitest';
import {
    decodeHostResourceProfileSnapshot,
    resolveDetectedHostResourceTier,
    resolveEffectiveHostResourceTier,
    usesSoftwareCanvasRendering,
} from '@contracts/hostResourceProfile';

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
        {detectedTier: 'future'},
        {logicalCpus: 1.5},
        {tier: 'medium'},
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
                gpuStatus: {webgl: 'enabled'},
                detectedTier: 'high',
                performanceMode: 'auto',
                tier: 'high',
                ...override,
            }),
        ).toBeNull();
    });
});
