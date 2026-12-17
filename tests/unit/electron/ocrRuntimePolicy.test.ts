import { describe, expect, it } from 'vitest';
import type { IHostResourceProfileSnapshot, THostResourceTier, TPerformanceMode } from '@contracts/hostResourceProfile';
import { resolveOcrRuntimePolicy } from '@electron/features/ocr/main/ocrRuntimePolicy';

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
    it('bounds model download concurrency to 1 on low tier and 3 on medium/high tiers', () => {
        expect(resolveOcrRuntimePolicy(createResourceProfile(4, 4 * GIB, 'low')).modelDownloadConcurrency).toBe(1);
        expect(resolveOcrRuntimePolicy(createResourceProfile(8, 16 * GIB, 'medium')).modelDownloadConcurrency).toBe(3);
        expect(resolveOcrRuntimePolicy(createResourceProfile(16, 32 * GIB, 'high')).modelDownloadConcurrency).toBe(3);
    });
});
