import type {
    TScanCleanupProgress,
    TScanCleanupProgressStage,
    TScanCleanupSubPageStage,
} from '@contracts/scan-cleanup/electronApiScanCleanup';

/**
 * One user-facing account of what scan cleanup is doing for a document: the
 * background analysis the workspace starts on its own, or the cleanup run the
 * user starts. Each job is shown on its own, with only its own steps; both
 * publish internal stages, and this module is the only place that maps them
 * onto the steps the toolbar and its details list show.
 */
type TScanCleanupActivityPhase = 'analyze' | 'clean' | 'finish';

const ANALYSIS_STEPS = ['read', 'detect', 'compare'] as const;
const RUN_STEPS = ['prepare', 'clean', 'build', 'open'] as const;
export type TScanCleanupActivityStep = (typeof ANALYSIS_STEPS)[number] | (typeof RUN_STEPS)[number];
export type TScanCleanupActivityStepState = 'done' | 'active' | 'waiting';

/**
 * The sentence for what is happening right now. Analysis has its own
 * activities; a run reports its job stage directly.
 */
export const SCAN_CLEANUP_ACTIVITY_DETAILS = [
    'queued',
    'read',
    'detect',
    'compare',
    'calibrate',
    'starting',
    'normalizing',
    'probing',
    'extracting',
    'rasterizing',
    'classifying',
    'rendering',
    'collecting',
    'assembling',
    'handoff',
] as const satisfies ReadonlyArray<
    'queued' | 'read' | 'detect' | 'compare' | 'calibrate' | 'starting' | Exclude<TScanCleanupProgressStage, 'queued' | 'detecting'>
>;
type TScanCleanupActivityDetail = (typeof SCAN_CLEANUP_ACTIVITY_DETAILS)[number];

export interface IScanCleanupActivityCount {
    completed: number;
    /** Absent when the work has no known size, such as pages re-checked. */
    total?: number;
    /** Without a total, the most the count can reach, so its text can reserve its width. */
    bound?: number;
}

interface IScanCleanupActivityStepView {
    id: TScanCleanupActivityStep;
    state: TScanCleanupActivityStepState;
    count?: IScanCleanupActivityCount;
}

export interface IScanCleanupActivity {
    /** A cleanup run is engaged, including while it waits for analysis. */
    run: boolean;
    /** The run is waiting for analysis, which is what the activity shows. */
    queuedRun: boolean;
    phase: TScanCleanupActivityPhase;
    step: TScanCleanupActivityStep;
    detail: TScanCleanupActivityDetail;
    /** The count the sentence names; null while nothing it names is measurable. */
    count: IScanCleanupActivityCount | null;
    /** Fill of the bar, 0-1, matching the count; null for an indeterminate bar. */
    fraction: number | null;
    etaSeconds?: number;
    /** Fine-grained native sub-page stage currently executing, when reported. */
    activeSubPageStage?: TScanCleanupSubPageStage;
    /** The current job's steps only. */
    steps: IScanCleanupActivityStepView[];
}

export interface IScanCleanupDetectionActivityInput {
    /** Analysis work is outstanding, including start-up and calibration. */
    pending: boolean;
    progress: TScanCleanupProgress | null;
    /** Pages with a layout verdict. */
    analyzedPages: number;
    totalPages: number;
    /** Every page has a verdict and ink placement is being calibrated. */
    calibrating: boolean;
}

export interface IScanCleanupRunActivityInput {
    waitingForDetection: boolean;
    /** The click has been accepted and the job is being requested. */
    starting: boolean;
    progress: TScanCleanupProgress | null;
    /** The job has produced its PDF and is committing it. */
    committing: boolean;
}

const PREPARE_STAGES: ReadonlySet<TScanCleanupProgressStage> = new Set(['normalizing', 'probing', 'extracting']);
const CLEAN_STAGES: ReadonlySet<TScanCleanupProgressStage> = new Set(['rasterizing', 'classifying', 'rendering', 'detecting']);
const BUILD_STAGES: ReadonlySet<TScanCleanupProgressStage> = new Set(['collecting', 'assembling']);

function clampUnits(value: number | undefined, total: number) {
    return Math.min(total, Math.max(0, Math.trunc(value ?? 0)));
}

function stepViews<TStep extends TScanCleanupActivityStep>(
    ids: readonly TStep[],
    states: Readonly<Record<TStep, TScanCleanupActivityStepState>>,
    counts: Readonly<Partial<Record<TStep, IScanCleanupActivityCount>>>,
): IScanCleanupActivityStepView[] {
    return ids.map((id) => ({
        id,
        state: states[id],
        ...(counts[id] === undefined ? {} : { count: counts[id] }),
    }));
}

function resolveAnalysis(detection: IScanCleanupDetectionActivityInput, queuedRun: boolean): IScanCleanupActivity {
    const progress = detection.progress;
    // The job's own page count is authoritative once it has reported; the
    // viewer's count covers the queued moment before it.
    const total = Math.max(1, Math.trunc(progress !== null && progress.totalUnits > 0 ? progress.totalUnits : detection.totalPages));
    const analyzed = clampUnits(detection.analyzedPages, total);
    // A page is read before it is analyzed, so the read count never trails
    // the verdicts even when a frame reports only one of them.
    const read = Math.max(
        analyzed,
        clampUnits(progress?.rasterizedUnits, total),
        progress?.stage === 'rasterizing' ? clampUnits(progress.completedUnits, total) : 0,
    );
    const rechecked = Math.max(0, Math.trunc(progress?.recheckedUnits ?? 0));
    const verdictsComplete = analyzed >= total;
    const queued = progress === null || progress.stage === 'queued';
    const readCount = {
        completed: read,
        total,
    };
    const analyzedCount = {
        completed: analyzed,
        total,
    };
    const base = {
        run: queuedRun,
        queuedRun,
        phase: 'analyze' as const,
        ...(progress?.etaSeconds === undefined || verdictsComplete ? {} : { etaSeconds: progress.etaSeconds }),
        ...(progress?.activeSubPageStage === undefined ||
        queued ||
        (verdictsComplete && !(progress.activePageNumbers && progress.activePageNumbers.length > 0))
            ? {}
            : { activeSubPageStage: progress.activeSubPageStage }),
    };
    if (queued) {
        return {
            ...base,
            step: 'read',
            detail: 'queued',
            count: null,
            fraction: null,
            steps: stepViews(
                ANALYSIS_STEPS,
                {
                    read: 'waiting',
                    detect: 'waiting',
                    compare: 'waiting',
                },
                {},
            ),
        };
    }
    if (verdictsComplete) {
        // Every page has a verdict. "158 of 158" would read as finished while
        // the document-wide pass still runs, so the bar sweeps and the sentence
        // counts only the pages the re-check re-read.
        // A re-check reads each of the job's pages at most once.
        const recheckCount =
            !detection.calibrating && rechecked > 0
                ? {
                      completed: rechecked,
                      bound: Math.max(total, rechecked),
                  }
                : null;
        return {
            ...base,
            step: 'compare',
            detail: detection.calibrating ? 'calibrate' : 'compare',
            count: recheckCount,
            fraction: null,
            steps: stepViews(
                ANALYSIS_STEPS,
                {
                    read: 'done',
                    detect: 'done',
                    compare: 'active',
                },
                {
                    read: readCount,
                    detect: analyzedCount,
                    ...(recheckCount === null ? {} : { compare: recheckCount }),
                },
            ),
        };
    }
    if (analyzed === 0 && read < total) {
        // Page images are read ahead of the verdicts. The sentence names the
        // read without a count, so the count it shows later, pages analyzed,
        // never appears to move backward; the read count has its own row.
        return {
            ...base,
            step: 'read',
            detail: 'read',
            count: null,
            fraction: null,
            steps: stepViews(
                ANALYSIS_STEPS,
                {
                    read: 'active',
                    detect: 'waiting',
                    compare: 'waiting',
                },
                { read: readCount },
            ),
        };
    }
    return {
        ...base,
        step: 'detect',
        detail: 'detect',
        count: analyzedCount,
        fraction: analyzed === 0 ? null : analyzed / total,
        steps: stepViews(
            ANALYSIS_STEPS,
            {
                read: read >= total ? 'done' : 'active',
                detect: 'active',
                compare: 'waiting',
            },
            {
                read: readCount,
                detect: analyzedCount,
            },
        ),
    };
}

/** What a cleanup run that has left analysis behind is doing. */
export function resolveScanCleanupRunActivity(run: IScanCleanupRunActivityInput): IScanCleanupActivity {
    const progress = run.progress;
    const stage = progress?.stage ?? 'queued';
    const totalUnits = progress === null ? 0 : progress.totalUnits;
    const completed = progress === null ? 0 : clampUnits(progress.completedUnits, totalUnits);
    const count =
        totalUnits > 1
            ? {
                  completed,
                  total: totalUnits,
              }
            : undefined;
    const step: (typeof RUN_STEPS)[number] =
        run.committing || stage === 'handoff' ? 'open' : BUILD_STAGES.has(stage) ? 'build' : CLEAN_STAGES.has(stage) ? 'clean' : 'prepare';
    const stepIndex = RUN_STEPS.indexOf(step);
    const stateAt = (index: number): TScanCleanupActivityStepState =>
        index < stepIndex ? 'done' : index === stepIndex ? 'active' : 'waiting';
    const detail: TScanCleanupActivityDetail = run.committing
        ? 'handoff'
        : run.starting || progress === null || stage === 'queued'
          ? 'starting'
          : stage === 'detecting'
            ? 'rendering'
            : stage;
    // Only cleaned pages are counted. Page images rendered ahead of them would
    // count up and then restart from zero when cleaning begins, so that stage
    // sweeps; preparing, building and opening have no measured size.
    const cleaning = step === 'clean' && stage !== 'rasterizing';
    const cleanCount = cleaning ? (count ?? null) : null;
    const fraction = !cleaning || completed === 0 ? null : count === undefined ? 1 : completed / totalUnits;
    return {
        run: true,
        queuedRun: false,
        phase: step === 'build' || step === 'open' ? 'finish' : 'clean',
        step,
        detail,
        count: cleanCount,
        fraction,
        ...(progress?.etaSeconds === undefined || step !== 'clean' ? {} : { etaSeconds: progress.etaSeconds }),
        ...(progress?.activeSubPageStage === undefined || step !== 'clean' || run.committing || run.starting
            ? {}
            : { activeSubPageStage: progress.activeSubPageStage }),
        steps: stepViews(
            RUN_STEPS,
            {
                prepare: stateAt(0),
                clean: stateAt(1),
                build: stateAt(2),
                open: stateAt(3),
            },
            {
                ...(PREPARE_STAGES.has(stage) && count !== undefined ? { prepare: count } : {}),
                ...(cleanCount === null ? {} : { clean: cleanCount }),
            },
        ),
    };
}

/**
 * Resolves what scan cleanup is doing for the document, or null when nothing
 * runs. A run that waits for analysis shows the analysis, marked as queued, so
 * clicking Clean up during analysis keeps the same account instead of
 * replacing it with a run that has not started.
 */
export function resolveScanCleanupActivity(input: {
    detection: IScanCleanupDetectionActivityInput;
    run: IScanCleanupRunActivityInput | null;
}): IScanCleanupActivity | null {
    if (input.run !== null) {
        return input.run.waitingForDetection ? resolveAnalysis(input.detection, true) : resolveScanCleanupRunActivity(input.run);
    }
    return input.detection.pending ? resolveAnalysis(input.detection, false) : null;
}
