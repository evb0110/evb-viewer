import {describe, expect, it} from 'vitest';
import {nextTick, ref} from 'vue';
import type {TScanCleanupProgress} from '@contracts/scan-cleanup/electronApiScanCleanup';
import {
    createScanCleanupActivePageTracker,
    createScanCleanupProgressEtaEstimator,
} from '@evb/scan-cleanup/core/createScanCleanupProgressReporter';
import type {TTranslateFn} from '@i18n-app';
import {useScanCleanupActivityTimeline} from '@app/modules/scan-cleanup/composables/useScanCleanupActivityTimeline';
import {
    formatScanCleanupDuration,
    formatScanCleanupEta,
    formatScanCleanupProgress,
    resolveScanCleanupTimeWidestText,
} from '@app/modules/scan-cleanup/runtime/formatScanCleanupProgress';
import {
    type IScanCleanupDetectionActivityInput,
    resolveScanCleanupActivity,
} from '@app/modules/scan-cleanup/runtime/resolveScanCleanupActivity';

const t: TTranslateFn = (key, ...args) => {
    const parameter = args[0];
    const parameters = typeof parameter === 'object' && parameter !== null ? parameter : {};
    return Object.entries(parameters).reduce<string>(
        (value, [name, replacement]) => `${value} ${name}=${String(replacement)}`,
        String(key),
    );
};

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

    it('lets the estimate grow when the work slows down', () => {
        const estimator = createScanCleanupProgressEtaEstimator();
        estimator.update('rendering', 0, 100, 0);
        const early = estimator.update('rendering', 50, 100, 10_000);
        const later = estimator.update('rendering', 51, 100, 30_000);

        expect(early).toBe(10);
        expect(later).toBeGreaterThan(early!);
    });

    it('resets the estimate when the progress stage changes', () => {
        const estimator = createScanCleanupProgressEtaEstimator();
        estimator.update('detecting', 0, 10, 0);
        estimator.update('detecting', 5, 10, 10_000);

        expect(estimator.update('rendering', 0, 10, 11_000)).toBeUndefined();
    });
});

describe('scan cleanup time captions', () => {
    it('states the time left in plain units', () => {
        expect(formatScanCleanupEta(1, t)).toBe('scanCleanup.activity.etaSeconds seconds=5');
        expect(formatScanCleanupEta(41, t)).toBe('scanCleanup.activity.etaSeconds seconds=45');
        expect(formatScanCleanupEta(60, t)).toBe('scanCleanup.activity.etaMinutes minutes=1');
        expect(formatScanCleanupEta(61, t)).toBe('scanCleanup.activity.etaMinutes minutes=2');
    });

    it('reads elapsed time as a clock', () => {
        expect(formatScanCleanupDuration(7_900)).toBe('0:07');
        expect(formatScanCleanupDuration(62_000)).toBe('1:02');
        expect(formatScanCleanupDuration(3_750_000)).toBe('1:02:30');
    });

    it('reserves the widest time caption', () => {
        expect(resolveScanCleanupTimeWidestText(t).length).toBeGreaterThanOrEqual(formatScanCleanupEta(120, t).length);
    });
});

describe('scan cleanup activity', () => {
    it('is absent when neither analysis nor a run is under way', () => {
        expect(
            resolveScanCleanupActivity({
                detection: analysis({pending: false}),
                run: null,
            }),
        ).toBeNull();
    });

    it('shows only the analysis steps, all waiting, while analysis is queued', () => {
        const queued = resolveScanCleanupActivity({
            detection: analysis({progress: null}),
            run: null,
        })!;

        expect(queued.detail).toBe('queued');
        expect(queued.step).toBe('read');
        expect(queued.count).toBeNull();
        expect(queued.fraction).toBeNull();
        expect(queued.queuedRun).toBe(false);
        expect(queued.steps).toEqual([
            {
                id: 'read',
                state: 'waiting',
            },
            {
                id: 'detect',
                state: 'waiting',
            },
            {
                id: 'compare',
                state: 'waiting',
            },
        ]);
    });

    it('sweeps without a toolbar count while page images are read ahead of the first verdict', () => {
        const waiting = resolveScanCleanupActivity({
            detection: analysis({progress: progress({stage: 'rasterizing'})}),
            run: null,
        })!;
        const reading = resolveScanCleanupActivity({
            detection: analysis({
                progress: progress({
                    stage: 'rasterizing',
                    completedUnits: 36,
                    rasterizedUnits: 36,
                }),
            }),
            run: null,
        })!;

        expect(waiting.detail).toBe('read');
        expect(waiting.fraction).toBeNull();
        expect(reading.detail).toBe('read');
        // A read count here would be replaced by the smaller verdict count
        // once detection reports, so the toolbar names the read alone.
        expect(reading.count).toBeNull();
        expect(reading.fraction).toBeNull();
        // The details list still shows how far the read has come, under its
        // own label, and Detect has not started.
        expect(reading.steps.map((step) => [step.id, step.state, step.count])).toEqual([
            [
                'read',
                'active',
                {
                    completed: 36,
                    total: 148,
                },
            ],
            ['detect', 'waiting', undefined],
            ['compare', 'waiting', undefined],
        ]);
    });

    it('moves to detect once all pages are read, sweeping until the first verdict', () => {
        const allRead = resolveScanCleanupActivity({
            detection: analysis({
                totalPages: 4,
                analyzedPages: 0,
                progress: progress({
                    stage: 'rasterizing',
                    completedUnits: 0,
                    totalUnits: 4,
                    rasterizedUnits: 4,
                    percent: 100,
                }),
            }),
            run: null,
        })!;

        expect(allRead.detail).toBe('detect');
        expect(allRead.step).toBe('detect');
        expect(allRead.count).toEqual({
            completed: 0,
            total: 4,
        });
        expect(allRead.fraction).toBeNull();
        expect(allRead.steps.find((step) => step.id === 'read')?.state).toBe('done');
        expect(allRead.steps.find((step) => step.id === 'detect')?.state).toBe('active');
    });

    it('fills with the verdict count alone while reading runs ahead of detection', () => {
        const detecting = resolveScanCleanupActivity({
            detection: analysis({
                analyzedPages: 16,
                progress: progress({
                    completedUnits: 16,
                    rasterizedUnits: 16,
                    etaSeconds: 198,
                }),
            }),
            run: null,
        })!;
        const readingNextBatch = resolveScanCleanupActivity({
            detection: analysis({
                analyzedPages: 16,
                progress: progress({
                    completedUnits: 16,
                    rasterizedUnits: 21,
                    etaSeconds: 198,
                }),
            }),
            run: null,
        })!;

        expect(detecting.detail).toBe('detect');
        // The sentence stays on the measured work while the next batch is read.
        expect(readingNextBatch.detail).toBe('detect');
        expect(readingNextBatch.steps.filter((step) => step.state === 'active').map((step) => step.id)).toEqual(['read', 'detect']);
        expect(readingNextBatch.steps.find((step) => step.id === 'read')?.count).toEqual({
            completed: 21,
            total: 148,
        });
        expect(readingNextBatch.count).toEqual({
            completed: 16,
            total: 148,
        });
        expect(readingNextBatch.count).toEqual(detecting.count);
        expect(readingNextBatch.fraction).toBeCloseTo(16 / 148);
        expect(readingNextBatch.etaSeconds).toBe(198);
    });

    it('never moves the toolbar count or fill backward across an analysis', () => {
        const frames = [
            analysis({progress: progress({stage: 'queued'})}),
            analysis({progress: progress({stage: 'rasterizing', completedUnits: 36, rasterizedUnits: 36})}),
            analysis({analyzedPages: 1, progress: progress({completedUnits: 1, rasterizedUnits: 40})}),
            analysis({analyzedPages: 30, progress: progress({completedUnits: 30, rasterizedUnits: 70})}),
            analysis({analyzedPages: 148, progress: progress({completedUnits: 148, rasterizedUnits: 148})}),
        ].map((detection) => resolveScanCleanupActivity({detection, run: null})!);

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
        expect(activity.steps.find((step) => step.id === 'compare')?.count).toEqual({completed: 12});
    });

    it('counts only re-checked pages during compare instead of showing a completed analysis total', () => {
        for (const recheckedUnits of [undefined, 0, 12]) {
            const activity = resolveScanCleanupActivity({
                detection: analysis({
                    analyzedPages: 148,
                    progress: progress({
                        completedUnits: 148,
                        rasterizedUnits: 148,
                        ...(recheckedUnits === undefined ? {} : {recheckedUnits}),
                    }),
                }),
                run: null,
            })!;

            expect(activity.step).toBe('compare');
            expect(activity.count).toEqual(recheckedUnits ? {completed: recheckedUnits} : null);
        }
    });

    it('keeps the re-check count off placement calibration', () => {
        const calibrating = resolveScanCleanupActivity({
            detection: analysis({
                analyzedPages: 148,
                calibrating: true,
                progress: progress({
                    completedUnits: 148,
                    rasterizedUnits: 148,
                    recheckedUnits: 12,
                }),
            }),
            run: null,
        })!;

        expect(calibrating.detail).toBe('calibrate');
        expect(calibrating.count).toBeNull();
        expect(calibrating.fraction).toBeNull();
        expect(calibrating.steps.find((step) => step.id === 'compare')?.count).toBeUndefined();
    });

    it('continues the analysis account, marked as a queued cleanup, when Clean up is clicked during analysis', () => {
        const detection = analysis({
            analyzedPages: 56,
            progress: progress({
                completedUnits: 56,
                rasterizedUnits: 64,
            }),
        });
        const before = resolveScanCleanupActivity({
            detection,
            run: null,
        })!;
        const after = resolveScanCleanupActivity({
            detection,
            run: {
                waitingForDetection: true,
                starting: false,
                progress: null,
                committing: false,
            },
        })!;

        expect(before.queuedRun).toBe(false);
        expect(after.run).toBe(true);
        expect(after.queuedRun).toBe(true);
        expect({
            ...after,
            run: before.run,
            queuedRun: before.queuedRun,
        }).toEqual(before);
    });

    it('maps every run stage onto a named run step with earlier steps done', () => {
        const activityFor = (stage: TScanCleanupProgress['stage'], committing = false) =>
            resolveScanCleanupActivity({
                detection: analysis({pending: false}),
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

    it('fills Clean only with cleaned pages and sweeps the stages it cannot measure', () => {
        const runActivity = (
            stage: TScanCleanupProgress['stage'],
            completedUnits: number,
            totalUnits: number,
            percent: number,
            extras: Partial<TScanCleanupProgress> = {},
            committing = false,
        ) =>
            resolveScanCleanupActivity({
                detection: analysis({pending: false}),
                run: {
                    waitingForDetection: false,
                    starting: false,
                    progress: progress({
                        stage,
                        completedUnits,
                        totalUnits,
                        percent,
                        ...extras,
                    }),
                    committing,
                },
            })!;

        // Rendering page images ahead of cleaning has no count to move backward from.
        const rasterizing = runActivity('rasterizing', 3, 4, 20, {rasterizedUnits: 3});
        expect(rasterizing.detail).toBe('rasterizing');
        expect(rasterizing.count).toBeNull();
        expect(rasterizing.fraction).toBeNull();
        expect(rasterizing.steps.find((step) => step.id === 'clean')?.count).toBeUndefined();

        // Entering rendering at 0 of 4 sweeps instead of sitting at an empty bar.
        const zeroStarted = runActivity('rendering', 0, 4, 26, {rasterizedUnits: 2});
        expect(zeroStarted.count).toEqual({
            completed: 0,
            total: 4,
        });
        expect(zeroStarted.fraction).toBeNull();

        expect(runActivity('rendering', 2, 4, 55, {rasterizedUnits: 4}).fraction).toBeCloseTo(0.5);
        expect(runActivity('rendering', 4, 4, 84, {rasterizedUnits: 4}).fraction).toBe(1);
        expect(runActivity('classifying', 5, 20, 35, {rasterizedUnits: 20}).fraction).toBeCloseTo(0.25);

        // A one-page document has no page count to show.
        const single = runActivity('rendering', 0, 1, 30);
        expect(single.count).toBeNull();
        expect(single.fraction).toBeNull();
        expect(runActivity('rendering', 1, 1, 84).fraction).toBe(1);

        // Preparing, building and opening have no measured size, so they sweep.
        for (const finishing of [
            runActivity('probing', 1, 2, 5),
            runActivity('collecting', 1, 2, 85),
            runActivity('assembling', 1, 2, 92),
            runActivity('handoff', 2, 4, 98),
            runActivity('handoff', 4, 4, 100, {}, true),
        ]) {
            expect(finishing.count).toBeNull();
            expect(finishing.fraction).toBeNull();
        }
    });

    it('describes a run seen from the reader toolbar with the same words', () => {
        expect(
            formatScanCleanupProgress(
                progress({
                    stage: 'rendering',
                    completedUnits: 42,
                }),
                t,
            ).text,
        ).toBe('scanCleanup.runStatus phase=scanCleanup.activity.detail.rendering counter=scanCleanup.runCount completed=42 total=148');
        expect(
            formatScanCleanupProgress(
                progress({
                    stage: 'assembling',
                    completedUnits: 2,
                    totalUnits: 9,
                }),
                t,
            ).text,
        ).toBe('scanCleanup.activity.detail.assembling');
    });

    it('surfaces activeSubPageStage during detection and cleaning and clears it during compare and commit', () => {
        const detecting = resolveScanCleanupActivity({
            detection: analysis({
                analyzedPages: 3,
                progress: progress({
                    stage: 'detecting',
                    completedUnits: 3,
                    rasterizedUnits: 5,
                    activeSubPageStage: 'background',
                }),
            }),
            run: null,
        })!;
        expect(detecting.activeSubPageStage).toBe('background');

        const comparingIdle = resolveScanCleanupActivity({
            detection: analysis({
                analyzedPages: 148,
                progress: progress({
                    stage: 'detecting',
                    completedUnits: 148,
                    rasterizedUnits: 148,
                    activeSubPageStage: 'analyze',
                }),
            }),
            run: null,
        })!;
        expect(comparingIdle.step).toBe('compare');
        expect(comparingIdle.activeSubPageStage).toBeUndefined();

        const comparingRecheck = resolveScanCleanupActivity({
            detection: analysis({
                analyzedPages: 148,
                progress: progress({
                    stage: 'detecting',
                    completedUnits: 148,
                    rasterizedUnits: 148,
                    activePageNumbers: [12],
                    activeSubPageStage: 'analyze',
                }),
            }),
            run: null,
        })!;
        expect(comparingRecheck.step).toBe('compare');
        expect(comparingRecheck.activeSubPageStage).toBe('analyze');

        const cleaning = resolveScanCleanupActivity({
            detection: analysis({pending: false}),
            run: {
                waitingForDetection: false,
                starting: false,
                progress: progress({
                    stage: 'rendering',
                    completedUnits: 4,
                    totalUnits: 10,
                    activeSubPageStage: 'deskew',
                }),
                committing: false,
            },
        })!;
        expect(cleaning.activeSubPageStage).toBe('deskew');

        const committing = resolveScanCleanupActivity({
            detection: analysis({pending: false}),
            run: {
                waitingForDetection: false,
                starting: false,
                progress: progress({
                    stage: 'rendering',
                    completedUnits: 10,
                    totalUnits: 10,
                    activeSubPageStage: 'encode',
                }),
                committing: true,
            },
        })!;
        expect(committing.activeSubPageStage).toBeUndefined();
    });
});

describe('scan cleanup activity timeline', () => {
    it('keeps one clock across analysis steps and starts the run on its own clock', async () => {
        let at = 1_000;
        const detection = (analyzedPages: number, rasterizedUnits: number) =>
            analysis({
                analyzedPages,
                progress: progress({
                    completedUnits: analyzedPages,
                    rasterizedUnits,
                }),
            });
        const waitingRun = {
            waitingForDetection: true,
            starting: false,
            progress: null,
            committing: false,
        };
        const activity = ref(resolveScanCleanupActivity({detection: detection(0, 10), run: null}));
        const timeline = useScanCleanupActivityTimeline(activity, () => at);
        expect(timeline.value?.startedAtMs).toBe(1_000);
        expect(Object.keys(timeline.value!.steps)).toEqual(['read']);

        // Clicking Clean up during analysis continues the same account.
        at = 4_000;
        activity.value = resolveScanCleanupActivity({detection: detection(5, 20), run: waitingRun});
        await nextTick();
        expect(timeline.value?.startedAtMs).toBe(1_000);
        expect(timeline.value?.steps.read?.startedAtMs).toBe(1_000);
        expect(timeline.value?.steps.detect?.startedAtMs).toBe(4_000);

        // The run takes over: its elapsed time and steps are its own.
        at = 9_000;
        activity.value = resolveScanCleanupActivity({
            detection: analysis({pending: false}),
            run: {
                ...waitingRun,
                waitingForDetection: false,
                progress: progress({stage: 'normalizing'}),
            },
        });
        await nextTick();
        expect(timeline.value).toEqual({
            startedAtMs: 9_000,
            steps: {prepare: {startedAtMs: 9_000}},
        });
    });
});

describe('scan cleanup active page tracker', () => {
    it('tracks concurrent in-flight pages and falls back to remaining page stages on out-of-order completion', () => {
        const tracker = createScanCleanupActivePageTracker();
        expect(tracker.snapshot()).toEqual({});

        tracker.start(3);
        tracker.start(1);
        expect(tracker.snapshot()).toEqual({activePageNumbers: [1, 3]});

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

    it('falls back by most recent stage update and supports clearing stage while keeping a page active', () => {
        const tracker = createScanCleanupActivePageTracker();
        tracker.setStage(1, 'decode');
        tracker.setStage(2, 'decode');
        tracker.setStage(1, 'render');
        tracker.setStage(3, 'encode');

        expect(tracker.finish(3)).toBe(true);
        expect(tracker.snapshot()).toEqual({
            activePageNumbers: [1, 2],
            activeSubPageStage: 'render',
        });

        expect(tracker.clearStage(1)).toBe(true);
        expect(tracker.snapshot()).toEqual({
            activePageNumbers: [1, 2],
            activeSubPageStage: 'decode',
        });
    });
});
