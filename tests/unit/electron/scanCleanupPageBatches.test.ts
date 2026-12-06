import {
    iterateScanCleanupPageBatches,
    runScanCleanupPageBatches,
    SCAN_CLEANUP_NATIVE_MANIFEST_MAX_PAGES,
    SCAN_CLEANUP_STREAMING_BATCH_PAGES,
} from '@evb/scan-cleanup/core/pageBatches';
import {resolveScanCleanupPageScopeLazy} from '@evb/scan-cleanup/core/pageScope';
import {describe, expect, it} from 'vitest';

describe('scan-cleanup page batching', () => {
    it.each([
        [SCAN_CLEANUP_STREAMING_BATCH_PAGES, true],
        [SCAN_CLEANUP_STREAMING_BATCH_PAGES + 1, false],
    ])('keeps the all-document scope array-free at the streaming boundary (%s pages)', (pageCount, isArray) => {
        const scope = resolveScanCleanupPageScopeLazy(undefined, pageCount);

        expect(Array.isArray(scope)).toBe(isArray);
        expect(scope.length).toBe(pageCount);
    });

    it('continues across the native manifest boundary in source order', async () => {
        const processed: number[] = [];
        const progress: number[] = [];

        await runScanCleanupPageBatches(
            SCAN_CLEANUP_NATIVE_MANIFEST_MAX_PAGES + 1,
            async (batch) => {
                for (let pageNumber = batch.startOffset + 1; pageNumber <= batch.endOffsetExclusive; pageNumber += 1) {
                    processed.push(pageNumber);
                }
            },
            {onBatchComplete: (batch) => progress.push(batch.endOffsetExclusive)},
        );

        expect([...iterateScanCleanupPageBatches(SCAN_CLEANUP_NATIVE_MANIFEST_MAX_PAGES + 1)]).toEqual([
            {
                batchIndex: 0,
                startOffset: 0,
                endOffsetExclusive: SCAN_CLEANUP_NATIVE_MANIFEST_MAX_PAGES,
            },
            {
                batchIndex: 1,
                startOffset: SCAN_CLEANUP_NATIVE_MANIFEST_MAX_PAGES,
                endOffsetExclusive: SCAN_CLEANUP_NATIVE_MANIFEST_MAX_PAGES + 1,
            },
        ]);
        expect(progress).toEqual([SCAN_CLEANUP_NATIVE_MANIFEST_MAX_PAGES, SCAN_CLEANUP_NATIVE_MANIFEST_MAX_PAGES + 1]);
        expect(processed).toHaveLength(SCAN_CLEANUP_NATIVE_MANIFEST_MAX_PAGES + 1);
        expect(processed[SCAN_CLEANUP_NATIVE_MANIFEST_MAX_PAGES - 1]).toBe(SCAN_CLEANUP_NATIVE_MANIFEST_MAX_PAGES);
        expect(processed[SCAN_CLEANUP_NATIVE_MANIFEST_MAX_PAGES]).toBe(SCAN_CLEANUP_NATIVE_MANIFEST_MAX_PAGES + 1);
    });

    it('rejects a custom batch size above the native manifest ceiling', () => {
        expect(() => [
            ...iterateScanCleanupPageBatches(SCAN_CLEANUP_NATIVE_MANIFEST_MAX_PAGES + 1, SCAN_CLEANUP_NATIVE_MANIFEST_MAX_PAGES + 1),
        ]).toThrow(`Scan cleanup batch size must not exceed ${String(SCAN_CLEANUP_NATIVE_MANIFEST_MAX_PAGES)} pages`);
    });

    it('stops before the next batch when cancellation arrives', async () => {
        const controller = new AbortController();
        const batches: number[] = [];

        await expect(
            runScanCleanupPageBatches(
                SCAN_CLEANUP_NATIVE_MANIFEST_MAX_PAGES + 1,
                async (batch) => {
                    batches.push(batch.batchIndex);
                    controller.abort();
                },
                {signal: controller.signal},
            ),
        ).rejects.toMatchObject({name: 'AbortError'});
        expect(batches).toEqual([0]);
    });
});
