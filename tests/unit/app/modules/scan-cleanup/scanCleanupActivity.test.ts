import { describe, expect, it } from 'vitest';
import type { TScanCleanupProgress } from '@contracts/scan-cleanup/electronApiScanCleanup';
import {
    createScanCleanupActivePageTracker,
    createScanCleanupProgressEtaEstimator,
} from '@evb/scan-cleanup/core/createScanCleanupProgressReporter';
import {
    type IScanCleanupDetectionActivityInput,
    resolveScanCleanupActivity,
} from '@app/modules/scan-cleanup/runtime/resolveScanCleanupActivity';

function progress(overrides: Partial<TScanCleanupProgress>): TScanCleanupProgress {
    return {
        stage: 'detecting',
        completedUnits: 0,
        totalUnits: 148,
        percent: 0,
        ...overrides,
    };
}

function analysis(overrides: Partial<IScanCleanupDetectionActivityInput>): IScanCleanupDetectionActivityInput {
    return {
        pending: true,
        progress: null,
        analyzedPages: 0,
        totalPages: 148,
        calibrating: false,
        ...overrides,
    };
}

describe('scan cleanup progress ETA', () => {
    it('estimates from the average rate so a burst after a slow read does not promise seconds', () => {
        const estimator = createScanCleanupProgressEtaEstimator();

        expect(estimator.update('detecting', 0, 148, 0)).toBeUndefined();
        // The first batch of page images took 22 s; its sixteen verdicts then
        // arrive within two seconds.
        expect(estimator.update('detecting', 16, 148, 24_000)).toBe(198);
    });
});

describe('scan cleanup activity', () => {
    it('never moves the toolbar count or fill backward across an analysis', () => {
        const frames = [
            analysis({ progress: progress({ stage: 'queued' }) }),
            analysis({ progress: progress({ stage: 'rasterizing', completedUnits: 36, rasterizedUnits: 36 }) }),
            analysis({ analyzedPages: 1, progress: progress({ completedUnits: 1, rasterizedUnits: 40 }) }),
            analysis({ analyzedPages: 30, progress: progress({ completedUnits: 30, rasterizedUnits: 70 }) }),
            analysis({ analyzedPages: 148, progress: progress({ completedUnits: 148, rasterizedUnits: 148 }) }),
        ].map((detection) => resolveScanCleanupActivity({ detection, run: null })!);

        const verdictCounts = frames.flatMap((frame) => (frame.count?.total === undefined ? [] : [frame.count.completed]));
        expect(verdictCounts).toEqual([1, 30]);
        const fills = frames.flatMap((frame) => (frame.fraction === null ? [] : [frame.fraction]));
        expect(fills).toEqual([...fills].sort((left, right) => left - right));
    });

    it('sweeps through the document-wide re-check and counts only the pages it re-read', () => {
        const activity = resolveScanCleanupActivity({
            detection: analysis({
                analyzedPages: 148,
                progress: progress({
                    completedUnits: 148,
                    rasterizedUnits: 148,
                    recheckedUnits: 12,
                }),
            }),
            run: null,
        })!;

        expect(activity.step).toBe('compare');
        expect(activity.detail).toBe('compare');
        expect(activity.fraction).toBeNull();
        expect(activity.etaSeconds).toBeUndefined();
        expect(activity.steps.map((step) => [step.id, step.state])).toEqual([
            ['read', 'done'],
            ['detect', 'done'],
            ['compare', 'active'],
        ]);
        expect(activity.steps.find((step) => step.id === 'compare')?.count).toEqual({ completed: 12, bound: 148 });
    });

    it('maps every run stage onto a named run step with earlier steps done', () => {
        const activityFor = (stage: TScanCleanupProgress['stage'], committing = false) =>
            resolveScanCleanupActivity({
                detection: analysis({ pending: false }),
                run: {
                    waitingForDetection: false,
                    starting: false,
                    progress: progress({
                        stage,
                        completedUnits: 3,
                        totalUnits: 148,
                        percent: 40,
                    }),
                    committing,
                },
            })!;

        expect(
            ['normalizing', 'probing', 'extracting', 'rasterizing', 'classifying', 'rendering', 'collecting', 'assembling', 'handoff'].map(
                (stage) => activityFor(stage as TScanCleanupProgress['stage']).step,
            ),
        ).toEqual(['prepare', 'prepare', 'prepare', 'clean', 'clean', 'clean', 'build', 'build', 'open']);
        expect(activityFor('assembling', true).step).toBe('open');
        const cleaning = activityFor('rendering');
        expect(cleaning.phase).toBe('clean');
        expect(cleaning.queuedRun).toBe(false);
        expect(cleaning.count).toEqual({
            completed: 3,
            total: 148,
        });
        expect(cleaning.fraction).toBeCloseTo(3 / 148);
        expect(cleaning.steps.map((step) => [step.id, step.state])).toEqual([
            ['prepare', 'done'],
            ['clean', 'active'],
            ['build', 'waiting'],
            ['open', 'waiting'],
        ]);
        const building = activityFor('assembling');
        expect(building.phase).toBe('finish');
        expect(building.count).toBeNull();
        expect(building.fraction).toBeNull();
    });
});

describe('scan cleanup active page tracker', () => {
    it('tracks concurrent in-flight pages and falls back to remaining page stages on out-of-order completion', () => {
        const tracker = createScanCleanupActivePageTracker();
        expect(tracker.snapshot()).toEqual({});

        tracker.start(3);
        tracker.start(1);
        expect(tracker.snapshot()).toEqual({ activePageNumbers: [1, 3] });

        tracker.setStage(3, 'deskew');
        tracker.setStage(1, 'render');
        expect(tracker.snapshot()).toEqual({
            activePageNumbers: [1, 3],
            activeSubPageStage: 'render',
        });

        // Finishing page 1 out of order returns true and preserves page 3's stage.
        expect(tracker.finish(1)).toBe(true);
        expect(tracker.finish(1)).toBe(false);
        expect(tracker.snapshot()).toEqual({
            activePageNumbers: [3],
            activeSubPageStage: 'deskew',
        });

        expect(tracker.finish(3)).toBe(true);
        expect(tracker.snapshot()).toEqual({});

        tracker.setStage(2, 'encode');
        expect(tracker.snapshot()).toEqual({
            activePageNumbers: [2],
            activeSubPageStage: 'encode',
        });
        tracker.clear();
        expect(tracker.snapshot()).toEqual({});
    });
});
