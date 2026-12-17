import type { IHostResourceProfileSnapshot } from '@contracts/hostResourceProfile';
import { getHostResourceProfileSnapshot } from '@electron/resources/hostResourceProfile';
import { runtimeConfig } from '@electron/runtimeConfig';

export interface IOcrRuntimePolicy {
    readonly modelDownloadConcurrency: number;
}

/** Bounds parallel desktop OCR model downloads based on host tier and configuration. */
export function resolveOcrRuntimePolicy(profile: IHostResourceProfileSnapshot): IOcrRuntimePolicy {
    const isLowTier = profile.tier === 'low';
    const configuredModelDownloadConcurrency = runtimeConfig.ocrModelDownloadConcurrency;
    const modelDownloadConcurrency = configuredModelDownloadConcurrency || (isLowTier ? 1 : 3);
    return { modelDownloadConcurrency };
}

export function getOcrRuntimePolicy(): IOcrRuntimePolicy {
    return resolveOcrRuntimePolicy(getHostResourceProfileSnapshot());
}
