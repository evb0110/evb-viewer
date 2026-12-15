import { describe, expect, it } from 'vitest';
import type { TScanCleanupProgress, TScanCleanupSummary } from '@contracts/scan-cleanup/electronApiScanCleanup';
import { requirePageNumber } from '@contracts/pageNumbers';
import {
    createEmptyScanCleanupSummary,
    createScanCleanupProgressReporter,
    reportScanCleanupSummaryWarningEvent,
} from '@evb/scan-cleanup/core/createScanCleanupProgressReporter';
import { SCAN_CLEANUP_INPUT_MAX_PAGE_ENTRIES } from '@contracts/scan-cleanup/inputLimits';
import { SCAN_CLEANUP_PROGRESS_SCHEMA } from '@contracts/scan-cleanup/progress';
import * as v from 'valibot';

describe('scan cleanup progress reporter', () => {
    it('keeps completed-page progress bounded for a long document', () => {
        const reports: TScanCleanupProgress[] = [];
        const emit = createScanCleanupProgressReporter((progress) => reports.push(progress), false, { now: () => 0 });
        function* completedPages() {
            for (let pageNumber = 1; pageNumber <= SCAN_CLEANUP_INPUT_MAX_PAGE_ENTRIES + 1; pageNumber += 1) {
                yield pageNumber;
            }
        }

        emit('rendering', SCAN_CLEANUP_INPUT_MAX_PAGE_ENTRIES + 1, SCAN_CLEANUP_INPUT_MAX_PAGE_ENTRIES + 1, completedPages());

        expect(reports[0]!.completedPageNumbers).toHaveLength(SCAN_CLEANUP_INPUT_MAX_PAGE_ENTRIES);
        expect(reports[0]!.completedPageNumbers?.[0]).toBe(1);
        expect(reports[0]!.completedPageNumbersTruncated).toBe(true);
        expect(v.parse(SCAN_CLEANUP_PROGRESS_SCHEMA, reports[0])).toEqual(reports[0]);
    });

    it('keeps lossless progress monotonic through out-of-order classification reports', () => {
        const reports: TScanCleanupProgress[] = [];
        const emit = createScanCleanupProgressReporter((progress) => reports.push(progress), true, { now: () => 0 });

        emit('rasterizing', 8, 10);
        emit('classifying', 4, 10);
        emit('classifying', 3, 10);

        expect(reports[1]!.percent).toBeGreaterThan(reports[0]!.percent);
        expect(reports[2]!.percent).toBe(reports[1]!.percent);
        expect(reports[0]).toMatchObject({
            stageIndex: 4,
            stageCount: 8,
        });
        expect(reports[1]).toMatchObject({
            stageIndex: 5,
            stageCount: 8,
        });
    });
});

describe('scan cleanup summary warning events', () => {
    it('opens the typed list on a summary that carries none', () => {
        // A summary decoded from a run that predates this channel has no list
        // at all. The first condition reported on it opens one rather than
        // being dropped.
        const summary: TScanCleanupSummary = createEmptyScanCleanupSummary(1, []);
        delete summary.warningEvents;

        reportScanCleanupSummaryWarningEvent(summary, { event: { code: 'matched-canvas-dropped' } }, () => undefined);
        reportScanCleanupSummaryWarningEvent(
            summary,
            {
                event: { code: 'matched-canvas-margins-reduced' },
                pageNumber: requirePageNumber(3),
            },
            () => undefined,
        );

        expect(summary.warningEvents).toEqual([
            { event: { code: 'matched-canvas-dropped' } },
            {
                event: { code: 'matched-canvas-margins-reduced' },
                pageNumber: 3,
            },
        ]);
    });
});
