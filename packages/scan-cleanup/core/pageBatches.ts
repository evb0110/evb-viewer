import { SCAN_CLEANUP_NATIVE_MANIFEST_MAX_PAGES, SCAN_CLEANUP_STREAMING_BATCH_PAGES } from '@contracts/scan-cleanup/inputLimits';
import type { TScanCleanupPageScope } from '@evb/scan-cleanup/core/pageScope';

/**
 * The native protocol admits one bounded manifest at a time. This is a
 * transport and residency budget, not a source-document page limit.
 */
export { SCAN_CLEANUP_NATIVE_MANIFEST_MAX_PAGES, SCAN_CLEANUP_STREAMING_BATCH_PAGES };

export interface IScanCleanupPageBatch {
    batchIndex: number;
    startOffset: number;
    endOffsetExclusive: number;
}

/** Iterate bounded ranges without materializing a document page list. */
export function* iterateScanCleanupPageBatches(
    totalItems: number,
    batchSize = SCAN_CLEANUP_NATIVE_MANIFEST_MAX_PAGES,
): Generator<IScanCleanupPageBatch> {
    if (!Number.isSafeInteger(totalItems) || totalItems < 0) {
        throw new Error('Scan cleanup batch item count must be a non-negative safe integer');
    }
    if (!Number.isSafeInteger(batchSize) || batchSize < 1) {
        throw new Error('Scan cleanup batch size must be a positive safe integer');
    }
    if (batchSize > SCAN_CLEANUP_NATIVE_MANIFEST_MAX_PAGES) {
        throw new Error(`Scan cleanup batch size must not exceed ${String(SCAN_CLEANUP_NATIVE_MANIFEST_MAX_PAGES)} pages`);
    }
    let batchIndex = 0;
    for (let startOffset = 0; startOffset < totalItems; startOffset += batchSize) {
        yield {
            batchIndex,
            startOffset,
            endOffsetExclusive: Math.min(totalItems, startOffset + batchSize),
        };
        batchIndex += 1;
    }
}

export function collectScanCleanupPageScopeBatch(pageScope: TScanCleanupPageScope, batch: IScanCleanupPageBatch) {
    if (!('startPageNumber' in pageScope)) {
        return pageScope.slice(batch.startOffset, batch.endOffsetExclusive);
    }
    const startPageNumber = pageScope.startPageNumber + batch.startOffset;
    return Array.from({ length: batch.endOffsetExclusive - batch.startOffset }, (_, index) => startPageNumber + index);
}

/** Maps `values` at most `concurrency` at a time; the first failure rejects once every lane settled. */
export async function mapScanCleanupRasterPages<T, R>(
    values: readonly T[],
    concurrency: number,
    task: (value: T, index: number) => Promise<R>,
) {
    const results = new Array<R>(values.length);
    let nextIndex = 0;
    const workers = Array.from({ length: Math.min(Math.max(1, concurrency), values.length) }, async () => {
        while (nextIndex < values.length) {
            const index = nextIndex;
            nextIndex += 1;
            results[index] = await task(values[index]!, index);
        }
    });
    const settled = await Promise.allSettled(workers);
    const rejected = settled.find((result): result is PromiseRejectedResult => result.status === 'rejected');
    if (rejected) {
        throw rejected.reason;
    }
    return results;
}
