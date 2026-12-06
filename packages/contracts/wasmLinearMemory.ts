export type TWasmLinearMemoryScope = 'page-ops' | 'qpdf' | 'djvu' | 'image-combine' | 'search' | 'ocr' | 'scan-cleanup';

export interface IWasmLinearMemorySample {
    /** Highest linear-memory capacity observed during this request, in bytes. */
    peakLinearBytes: number;
    /** Linear-memory capacity still held by this execution lane after the request, in bytes. */
    retainedLinearBytes: number;
    /** Instance counter local to the owning worker or runner. Zero means no instance has been created. */
    generation: number;
    scope: TWasmLinearMemoryScope;
}

function isNonNegativeSafeInteger(value: unknown): value is number {
    return typeof value === 'number' && Number.isSafeInteger(value) && value >= 0;
}

/** A worker reply's `memory` field when it is a well-formed sample of `scope`, else null (unknown capacity). */
export function readWasmLinearMemorySample(value: unknown, scope: TWasmLinearMemoryScope): IWasmLinearMemorySample | null {
    if (typeof value !== 'object' || value === null) {
        return null;
    }
    const sample = value as Record<string, unknown>;
    if (
        !isNonNegativeSafeInteger(sample.peakLinearBytes) ||
        !isNonNegativeSafeInteger(sample.retainedLinearBytes) ||
        !isNonNegativeSafeInteger(sample.generation) ||
        sample.scope !== scope
    ) {
        return null;
    }
    return {
        peakLinearBytes: sample.peakLinearBytes,
        retainedLinearBytes: sample.retainedLinearBytes,
        generation: sample.generation,
        scope,
    };
}
