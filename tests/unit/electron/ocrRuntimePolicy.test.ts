import {describe, expect, it} from 'vitest';
import type {IHostResourceProfileSnapshot, THostResourceTier} from '@contracts/hostResourceProfile';
import {encodePnm} from '@ocr-core/ppmRaster';
import {
    resolveOcrLaneResources,
    resolveOcrPreprocessResources,
    resolveOcrRuntimePolicy,
} from '@electron/features/ocr/main/ocrRuntimePolicy';

const MIB = 1024 ** 2;
const GIB = 1024 ** 3;

function createResourceProfile(logicalCpus: number, totalRamBytes: number, tier: THostResourceTier): IHostResourceProfileSnapshot {
    return {
        logicalCpus,
        totalRamBytes,
        safeMode: false,
        detectedTier: tier,
        performanceMode: 'auto',
        tier,
    };
}

describe('resolveOcrRuntimePolicy', () => {
    it('keeps a 4 GiB host to one lane whatever its tier or override', () => {
        expect(resolveOcrRuntimePolicy(createResourceProfile(16, 4 * GIB, 'high'), {}).globalPageSlots).toBe(1);
        expect(resolveOcrRuntimePolicy(createResourceProfile(16, 4 * GIB, 'high'), {OCR_GLOBAL_PAGE_SLOTS: '6'}).globalPageSlots).toBe(1);
    });
});

describe('resolveOcrLaneResources', () => {
    const capacity = {
        cpuTokens: 8,
        estimatedResidentBytes: 16 * GIB,
        nativeProcesses: 4,
        ioWeight: 4,
    };

    it('never asks for more memory than the broker has', () => {
        const image = encodePnm(10, 10, 3, new Uint8Array(300));

        expect(
            resolveOcrLaneResources(4 * GIB, image, {
                ...capacity,
                estimatedResidentBytes: 2 * GIB,
            }).estimatedResidentBytes,
        ).toBe(2 * GIB);
    });
});

describe('resolveOcrPreprocessResources', () => {
    it('clamps preprocessing CPU and memory to broker capacity with zero native processes', () => {
        expect(
            resolveOcrPreprocessResources({
                pixelCount: 45_000_000,
                mode: 'clean',
                cleanupThreads: 12,
                capacity: {
                    cpuTokens: 2,
                    estimatedResidentBytes: 512 * MIB,
                    nativeProcesses: 1,
                    ioWeight: 1,
                },
            }),
        ).toEqual({
            cpuTokens: 2,
            estimatedResidentBytes: 512 * MIB,
            nativeProcesses: 0,
            ioWeight: 1,
        });
    });
});
