import { describe, expect, it } from 'vitest';
import type { IHostResourceProfileSnapshot, THostResourceTier, TPerformanceMode } from '@contracts/hostResourceProfile';
import { encodePnm } from '@ocr-core/ppmRaster';
import {
    OCR_ENGINE_MAX_THREADS,
    resolveOcrLaneResources,
    resolveOcrPageConcurrency,
    resolveOcrPreprocessResources,
    resolveOcrRuntimePolicy,
} from '@electron/features/ocr/main/ocrRuntimePolicy';

const MIB = 1024 ** 2;
const GIB = 1024 ** 3;

function createResourceProfile(
    logicalCpus: number,
    totalRamBytes: number,
    tier: THostResourceTier,
    performanceMode: TPerformanceMode = 'auto',
): IHostResourceProfileSnapshot {
    return {
        logicalCpus,
        totalRamBytes,
        safeMode: false,
        detectedTier: tier,
        performanceMode,
        tier,
    };
}

describe('resolveOcrRuntimePolicy', () => {
    it('keeps a 4 GiB host to one lane whatever its tier or override', () => {
        expect(resolveOcrRuntimePolicy(createResourceProfile(16, 4 * GIB, 'high'), {}).globalPageSlots).toBe(1);
        expect(resolveOcrRuntimePolicy(createResourceProfile(16, 4 * GIB, 'high'), { OCR_GLOBAL_PAGE_SLOTS: '6' }).globalPageSlots).toBe(1);
    });

    it.each([
        { gib: 8, cpus: 4 },
        { gib: 7.8, cpus: 8 },
        { gib: 12, cpus: 4 },
        { gib: 6, cpus: 4 },
    ])('gives an auto low tier with $gib GiB and $cpus CPUs two lanes', ({ gib, cpus }) => {
        expect(resolveOcrRuntimePolicy(createResourceProfile(cpus, Math.round(gib * GIB), 'low'), {}).globalPageSlots).toBe(2);
    });

    it.each([
        { gib: 8, cpus: 3 },
        { gib: 8, cpus: 2 },
        { gib: 16, cpus: 2 },
        { gib: 4, cpus: 8 },
    ])('keeps an auto low tier with $gib GiB and $cpus CPUs to one lane', ({ gib, cpus }) => {
        expect(resolveOcrRuntimePolicy(createResourceProfile(cpus, gib * GIB, 'low'), {}).globalPageSlots).toBe(1);
    });

    it('keeps an explicit Low performance mode to one lane', () => {
        expect(resolveOcrRuntimePolicy(createResourceProfile(8, 8 * GIB, 'low', 'low'), {}).globalPageSlots).toBe(1);
    });

    it('lets OCR_GLOBAL_PAGE_SLOTS hold a qualified low tier to one lane', () => {
        expect(resolveOcrRuntimePolicy(createResourceProfile(4, 8 * GIB, 'low'), { OCR_GLOBAL_PAGE_SLOTS: '1' }).globalPageSlots).toBe(1);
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

    it('charges requested intra-page threads up to broker CPU capacity', () => {
        const image = encodePnm(10, 10, 3, new Uint8Array(300));
        expect(resolveOcrLaneResources(16 * MIB, image, capacity, 4).cpuTokens).toBe(4);
        expect(resolveOcrLaneResources(16 * MIB, image, { ...capacity, cpuTokens: 2 }, 4).cpuTokens).toBe(2);
    });
});

describe('resolveOcrPageConcurrency', () => {
    it('grants intra-page threads when fewer pages than CPU budget are active', () => {
        expect(
            resolveOcrPageConcurrency({
                globalPageSlots: 8,
                cpuTokens: 8,
                maxPageConcurrency: 1,
                hasScanCleanupEngine: true,
                preprocessingMode: 'off',
            }),
        ).toEqual({ lanes: 1, cleanupThreads: 1, engineThreads: OCR_ENGINE_MAX_THREADS });

        expect(
            resolveOcrPageConcurrency({
                globalPageSlots: 8,
                cpuTokens: 8,
                maxPageConcurrency: 2,
                hasScanCleanupEngine: true,
                preprocessingMode: 'off',
            }),
        ).toEqual({ lanes: 2, cleanupThreads: 1, engineThreads: 4 });

        expect(
            resolveOcrPageConcurrency({
                globalPageSlots: 8,
                cpuTokens: 8,
                maxPageConcurrency: 4,
                hasScanCleanupEngine: true,
                preprocessingMode: 'off',
            }),
        ).toEqual({ lanes: 4, cleanupThreads: 1, engineThreads: 2 });

        expect(
            resolveOcrPageConcurrency({
                globalPageSlots: 8,
                cpuTokens: 8,
                maxPageConcurrency: 8,
                hasScanCleanupEngine: true,
                preprocessingMode: 'off',
            }),
        ).toEqual({ lanes: 8, cleanupThreads: 1, engineThreads: 1 });
    });

    it('keeps single-slot constrained hosts at 1 engine thread', () => {
        expect(
            resolveOcrPageConcurrency({
                globalPageSlots: 1,
                cpuTokens: 8,
                maxPageConcurrency: 1,
                hasScanCleanupEngine: true,
                preprocessingMode: 'off',
            }),
        ).toEqual({ lanes: 1, cleanupThreads: 1, engineThreads: 1 });
    });

    it('divides intra-page threads across concurrent multi-script passes to avoid broker queueing', () => {
        expect(
            resolveOcrPageConcurrency({
                globalPageSlots: 8,
                cpuTokens: 8,
                maxPageConcurrency: 1,
                maxConcurrentPassesPerPage: 2,
                hasScanCleanupEngine: true,
                preprocessingMode: 'off',
            }),
        ).toEqual({ lanes: 1, cleanupThreads: 1, engineThreads: 4 });

        expect(
            resolveOcrPageConcurrency({
                globalPageSlots: 8,
                cpuTokens: 8,
                maxPageConcurrency: 2,
                maxConcurrentPassesPerPage: 2,
                hasScanCleanupEngine: true,
                preprocessingMode: 'off',
            }),
        ).toEqual({ lanes: 2, cleanupThreads: 1, engineThreads: 2 });

        expect(
            resolveOcrPageConcurrency({
                globalPageSlots: 8,
                cpuTokens: 8,
                maxPageConcurrency: 4,
                maxConcurrentPassesPerPage: 2,
                hasScanCleanupEngine: true,
                preprocessingMode: 'off',
            }),
        ).toEqual({ lanes: 4, cleanupThreads: 1, engineThreads: 1 });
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
