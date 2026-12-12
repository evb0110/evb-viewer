import type { IScanCleanupOptions } from '@contracts/scan-cleanup/electronApiScanCleanup';
import { createArrayBackedPdfPageSizeStore } from '@evb/scan-cleanup/core/createArrayBackedPdfPageSizeStore';
import { coordinateScanCleanupConversion, type IScanCleanupConversionBatch } from '@evb/scan-cleanup/core/coordinateScanCleanupConversion';
import {
    iterateScanCleanupPageBatches,
    SCAN_CLEANUP_NATIVE_MANIFEST_MAX_PAGES,
    SCAN_CLEANUP_STREAMING_BATCH_PAGES,
} from '@evb/scan-cleanup/core/pageBatches';
import { resolveScanCleanupPageScopeLazy } from '@evb/scan-cleanup/core/pageScope';
import { createEmptyPageRasterSource } from '@evb/scan-cleanup/core/scanCleanupConversionPlan';
import type { IPdfPageSize, IScanCleanupDetectionResultStore } from '@evb/scan-cleanup/core/types';
import { describe, expect, it } from 'vitest';

const options: IScanCleanupOptions = {
    preserveOriginalQuality: false,
    layoutMode: 'auto',
    outputMode: 'color',
    readingOrder: 'ltr',
    thickness: 0,
    crop: false,
    matchPageSize: false,
    pageAlignment: 'top-center',
    marginsMm: {
        leftMm: 0,
        topMm: 0,
        rightMm: 0,
        bottomMm: 0,
    },
    despeckle: false,
    skipBlankPages: false,
    pageOverrides: {},
};

const DOCUMENT_PAGES = SCAN_CLEANUP_STREAMING_BATCH_PAGES + 1;

function pageGeometry(pageNumber: number): IPdfPageSize {
    return { pageNumber, xPoints: 0, yPoints: 0, widthPoints: 612, heightPoints: 792, rotation: 0 };
}

/** A store that answers nothing and records the ranges it was asked for, in order with the batches. */
function recordingDetectionStore(events: string[]): IScanCleanupDetectionResultStore {
    return {
        pageCount: DOCUMENT_PAGES,
        resultCount: 0,
        append: () => Promise.resolve(),
        replace: () => Promise.resolve(),
        getPage: () => Promise.resolve(undefined),
        readRange: (first, lastExclusive) => {
            events.push(`read ${String(first)}-${String(lastExclusive - 1)}`);
            return Promise.resolve([]);
        },
        forEachChunk: () => Promise.resolve(),
        close: () => Promise.resolve(),
    };
}

/** Runs the shared coordinator over a document one page past a streaming batch, handing each batch to `onBatch`. */
function runBatches(
    request: Partial<Parameters<typeof coordinateScanCleanupConversion>[0]['request']>,
    onBatch: (batch: IScanCleanupConversionBatch) => void,
    signal = new AbortController().signal,
) {
    return coordinateScanCleanupConversion({
        request: { sourcePdfPath: '/source.pdf', outputPdfPath: '/output.pdf', options, ...request },
        signal,
        onProgress: () => undefined,
        host: {
            prepareSource: () => Promise.resolve({ documentPageCount: DOCUMENT_PAGES, preparedWarnings: [], prepared: undefined }),
            openGeometryAndProbe: () =>
                Promise.resolve({
                    pageSizeStore: createArrayBackedPdfPageSizeStore(
                        Array.from({ length: DOCUMENT_PAGES }, (_, index) => pageGeometry(index + 1)),
                    ),
                    rasterSource: createEmptyPageRasterSource(),
                    rasterDetectionAvailable: false,
                }),
            executeConversion: (context) =>
                context.forEachBatch((batch) => {
                    onBatch(batch);
                    return Promise.resolve();
                }),
            validateAndPublish: () => Promise.resolve(),
        },
    });
}

describe('scan-cleanup page batching', () => {
    it.each([
        [SCAN_CLEANUP_STREAMING_BATCH_PAGES, true],
        [SCAN_CLEANUP_STREAMING_BATCH_PAGES + 1, false],
    ])('keeps the all-document scope array-free at the streaming boundary (%s pages)', (pageCount, isArray) => {
        const scope = resolveScanCleanupPageScopeLazy(undefined, pageCount);

        expect(Array.isArray(scope)).toBe(isArray);
        expect(scope.length).toBe(pageCount);
    });

    it('continues across the native manifest boundary in source order', () => {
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
    });

    it('rejects a custom batch size above the native manifest ceiling', () => {
        expect(() => [
            ...iterateScanCleanupPageBatches(SCAN_CLEANUP_NATIVE_MANIFEST_MAX_PAGES + 1, SCAN_CLEANUP_NATIVE_MANIFEST_MAX_PAGES + 1),
        ]).toThrow(`Scan cleanup batch size must not exceed ${String(SCAN_CLEANUP_NATIVE_MANIFEST_MAX_PAGES)} pages`);
    });

    it('hands every host the scope as ordered streaming batches, each reading only its own detection evidence', async () => {
        const events: string[] = [];
        const batches: IScanCleanupConversionBatch[] = [];

        await runBatches(
            {
                detectionResultStore: recordingDetectionStore(events),
                layoutByPage: { '1': 'single-uncut-page', [String(DOCUMENT_PAGES)]: 'two-page-spread' },
            },
            (batch) => {
                events.push(`batch ${String(batch.batchIndex)}`);
                batches.push(batch);
            },
        );

        expect(events.filter((event) => event.startsWith('batch'))).toEqual(['batch 0', 'batch 1']);
        // Each batch's evidence is read before it runs and never past its own pages.
        expect(events.at(-2)).toBe(`read ${String(DOCUMENT_PAGES)}-${String(DOCUMENT_PAGES)}`);
        expect(events.indexOf('batch 0')).toBeLessThan(events.indexOf(`read ${String(DOCUMENT_PAGES)}-${String(DOCUMENT_PAGES)}`));
        expect(batches.map((batch) => [batch.pageNumbers[0], batch.pageNumbers.at(-1)])).toEqual([
            [1, SCAN_CLEANUP_STREAMING_BATCH_PAGES],
            [DOCUMENT_PAGES, DOCUMENT_PAGES],
        ]);
        for (const batch of batches) {
            expect(batch.request.detectionResultStore).toBeUndefined();
        }
        expect(batches.map((batch) => batch.request.layoutByPage)).toEqual([
            { '1': 'single-uncut-page' },
            { [String(DOCUMENT_PAGES)]: 'two-page-spread' },
        ]);
    });

    it('keeps a request without a store whole while slicing its evidence per batch', async () => {
        const batches: IScanCleanupConversionBatch[] = [];
        const layoutByPage = { '1': 'single-uncut-page', [String(DOCUMENT_PAGES)]: 'two-page-spread' } as const;

        await runBatches({ layoutByPage }, (batch) => batches.push(batch));

        expect(batches.map((batch) => batch.request.layoutByPage)).toEqual([layoutByPage, layoutByPage]);
        expect(batches.map((batch) => batch.boundedDetectionFields.layoutByPage)).toEqual([
            { '1': 'single-uncut-page' },
            { [String(DOCUMENT_PAGES)]: 'two-page-spread' },
        ]);
    });

    it('stops before the next batch when cancellation arrives', async () => {
        const controller = new AbortController();
        const batches: number[] = [];

        await expect(
            runBatches(
                {},
                (batch) => {
                    batches.push(batch.batchIndex);
                    controller.abort();
                },
                controller.signal,
            ),
        ).rejects.toMatchObject({ name: 'AbortError' });
        expect(batches).toEqual([0]);
    });
});
