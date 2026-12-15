import { execFile } from 'node:child_process';
import { basename, resolve } from 'node:path';
import { promisify } from 'node:util';
import { beforeAll, describe, expect, it } from 'vitest';
import {
    CROSS_LANE_CASE_SPLITS,
    E2E_FILE_DURATION_SECONDS,
    expandElectronE2ELaneMatrix,
    listRequiredElectronE2ELanes,
    planElectronE2EShards,
    resolveElectronE2EMacosBrewPackages,
    resolveElectronE2EShardArguments,
} from '@scripts/electron-e2e-lanes.mjs';

interface ICollectedCase {
    file: string;
    name: string;
    projectName?: string;
}

// Per-file case totals in seconds:
// - annotations: CI run 48084635783
// - drawing: CI runs 47623382103, 47653991751, 47660238971
// - save and scan-cleanup: CI runs 47894863225, 47915188108, 47918332836
// Static collection below checks actual selectors without an app build.
// Runtime collection additionally expands parameterized tests.
const fileSeconds: Readonly<Record<string, number>> = {
    interopVpsAcceptance: 18.39,
    ocrJourney: 208.25,
    ocrSelectionGeometry: 8.28,
    ocrSkewedColumnsDocx: 14.35,
    project8RecoveryCloseAcceptance: 117.04,
    squigglyMarkup: 11.57,
    textSelectOverHighlight: 6.97,
    unsavedWorkAnnotationRecovery: 93.75,
    annotationControls: 43.475,
    annotationLifecycle: 205.911,
    annotationTextInteraction: 34.245,
    drawShapeLifecycle: 30.758,
    sharedPdfSplit: 74.045,
    compactPageLabelsStructuralOperations: 83.876,
    savePipeline: 66.719,
    unsavedWorkDraftRecovery: 49.192,
    nativeSaveReopen: 47.121,
    optimizePdfDialog: 40.102,
    savedAnnotationPageOperation: 34.652,
    unsavedWorkQuit: 32.751,
    rendererCrashRecovery: 31.587,
    heavyInkSave: 29.519,
    moveTabViewState: 25.077,
    moveDirtyTabSave: 15.153,
    savePipelineBenchmark: 0,
    scanCleanupBornDigitalSpreads: 119.411,
    scanCleanupInkPlacement: 118.318,
    scanCleanupToolbarContract: 76.474,
    scanCleanupLowDpiLargePage: 18.15,
    scanCleanupCatalogNavigation: 17.309,
    scanCleanupFinalAnnotationGraph: 15.788,
    scanCleanupTabRestore: 11.905,
    scanCleanupTonalPreservation: 9.851,
    assistantDraftRevision: 4.564,
};
const movedCaseSecondsByFile: Readonly<Record<string, Readonly<Record<string, number>>>> = {
    ocrJourney: {
        'preserves an accepted note through OCR cancel, crash recovery, resumed OCR and Save': 46.42,
        'review-b6zk preserves a label accepted during background OCR': 57.52,
    },
    annotationLifecycle: {
        '#1686 saves a recovered note draft typed during rotation readback in the rotated page frame': 18.66,
        'preserves imported annotation geometry when Save is pressed during rotation readback': 12.764,
        'creates every shape, draw preset and markup with matching styles, undo, save and hard reopen': 68.212,
    },
};

const exec = promisify(execFile);

async function listCasesForProjects(projects: readonly string[], args: string[]) {
    const vitest = resolve(process.cwd(), 'node_modules/vitest/vitest.mjs');
    const projectArgs = projects.flatMap((project) => ['--project', project]);
    const { stdout } = await exec(process.execPath, [vitest, 'list', ...projectArgs, ...args, '--json']);
    return JSON.parse(stdout) as ICollectedCase[];
}

const SHARDED_LANES = [
    { lane: 'e2e-annotations', maxGapSeconds: 8, maxShardSeconds: 130 },
    { lane: 'e2e-drawing', maxGapSeconds: 2, maxShardSeconds: 107 },
    { lane: 'e2e-save', maxGapSeconds: 2, maxShardSeconds: 116 },
    { lane: 'e2e-scan-cleanup', maxGapSeconds: 2, maxShardSeconds: 120 },
] as const;

async function runWithConcurrency<T>(tasks: readonly (() => Promise<T>)[], concurrency: number): Promise<T[]> {
    const results = new Array<T>(tasks.length);
    let nextIndex = 0;
    const workers = Array.from({ length: Math.min(concurrency, tasks.length) }, async () => {
        while (nextIndex < tasks.length) {
            const index = nextIndex;
            nextIndex += 1;
            results[index] = await tasks[index]!();
        }
    });
    await Promise.all(workers);
    return results;
}

function twoWorkerSeconds(cases: ICollectedCase[]) {
    const casesByFile = Map.groupBy(cases, ({ file }) => basename(file, '.e2e.test.ts'));
    const durations = [...casesByFile].map(([file, collected]) => {
        const duration = fileSeconds[file] ?? 0;
        const movedCases = movedCaseSecondsByFile[file];
        if (!movedCases) {
            return duration;
        }
        const caseTimes = collected.map(({ name }) => movedCases[name.split(' > ').at(-1)!]);
        const movedSeconds = caseTimes.reduce<number>((sum, time) => sum + (time ?? 0), 0);
        const measuredMovedTotal = Object.values(movedCases).reduce((sum, time) => sum + time, 0);
        return movedSeconds + (caseTimes.includes(undefined) ? duration - measuredMovedTotal : 0);
    });
    const workers: [number, number] = [0, 0];
    for (const duration of durations.toSorted((left, right) => right - left)) {
        const nextWorker = workers[0] <= workers[1] ? 0 : 1;
        workers[nextWorker] += duration;
    }
    return Math.max(workers[0], workers[1]);
}

describe('Electron E2E lane shards', () => {
    const collectedByLane = new Map<string, { full: ICollectedCase[]; first: ICollectedCase[]; second: ICollectedCase[] }>();

    beforeAll(async () => {
        const laneNames = SHARDED_LANES.map(({ lane }) => lane);
        // Batch all 4 full lane listings into one Vitest cold start and collect the 8 shard
        // listings with bounded concurrency instead of 12 sequential Vitest startups.
        const tasks: Array<() => Promise<{ key: string; cases: ICollectedCase[] }>> = [
            async () => ({ key: 'full', cases: await listCasesForProjects(laneNames, []) }),
            ...laneNames.flatMap((lane) => [
                async () => ({ key: `${lane}:1`, cases: await listCasesForProjects([lane], resolveElectronE2EShardArguments(lane, '1')) }),
                async () => ({ key: `${lane}:2`, cases: await listCasesForProjects([lane], resolveElectronE2EShardArguments(lane, '2')) }),
            ]),
        ];
        const results = await runWithConcurrency(tasks, 4);
        const byKey = new Map(results.map(({ key, cases }) => [key, cases]));
        const allFull = byKey.get('full') ?? [];
        for (const lane of laneNames) {
            collectedByLane.set(lane, {
                full: allFull.filter(({ projectName }) => projectName === lane),
                first: byKey.get(`${lane}:1`) ?? [],
                second: byKey.get(`${lane}:2`) ?? [],
            });
        }
    });

    it.each(SHARDED_LANES)(
        'partitions every collected $lane case and balances the measured files',
        ({ lane, maxGapSeconds, maxShardSeconds }) => {
            const { full, first, second } = collectedByLane.get(lane)!;
            const caseIds = (cases: ICollectedCase[]) => cases.map(({ file, name }) => `${file}:${name}`).sort();
            expect(first.length).toBeGreaterThan(0);
            expect(second.length).toBeGreaterThan(0);
            expect(caseIds([...first, ...second])).toEqual(caseIds(full));
            expect(new Set(caseIds([...first, ...second])).size).toBe(full.length);

            const firstSeconds = twoWorkerSeconds(first);
            const secondSeconds = twoWorkerSeconds(second);
            expect(Math.abs(firstSeconds - secondSeconds)).toBeLessThanOrEqual(maxGapSeconds);
            expect(Math.max(firstSeconds, secondSeconds)).toBeLessThanOrEqual(maxShardSeconds);

            const files = (cases: ICollectedCase[]) => cases.map(({ file }) => basename(file, '.e2e.test.ts'));
            if (lane === 'e2e-scan-cleanup') {
                expect(files(first)).toContain('scanCleanupInkPlacement');
                expect(files(second)).toContain('scanCleanupBornDigitalSpreads');
            }
            if (lane === 'e2e-save') {
                expect(files(first)).toContain('compactPageLabelsStructuralOperations');
                expect(files(second)).toContain('savePipeline');
            }
        },
    );

    it.each([
        ['e2e-annotations', ''],
        ['e2e-drawing', '3'],
        ['e2e-save', '0'],
        ['e2e-scan-cleanup', '3'],
        ['e2e-smoke', '1'],
    ])('rejects an unsupported shard %s:%s', (lane, shard) => {
        expect(() => resolveElectronE2EShardArguments(lane, shard)).toThrow('Invalid Electron E2E lane shard');
    });

    it('packs all required Electron E2E lanes into 8 duration-balanced cross-lane shards with 100% case coverage and isolated packages', async () => {
        const requiredLanes = listRequiredElectronE2ELanes().map(({ name }) => name);
        const plan = planElectronE2EShards(requiredLanes);
        expect(plan).toHaveLength(8);

        const matrix = expandElectronE2ELaneMatrix(requiredLanes);
        expect(matrix).toHaveLength(8);

        // Verify aptGroup and tessdata isolation across the 8 shards.
        expect(plan.filter((shard) => shard.aptGroup === 'pdf-imagemagick')).toHaveLength(1);
        expect(plan.filter((shard) => shard.aptGroup === 'pdf-xdotool')).toHaveLength(1);
        expect(plan.filter((shard) => shard.aptGroup === 'pdf-ffmpeg')).toHaveLength(1);
        expect(plan.filter((shard) => shard.needsTessdata).length).toBeLessThanOrEqual(2);

        // Verify heavy scan-cleanup files are spread across 4 distinct shards.
        const heavyScanCleanupFiles = [
            'scanCleanupBornDigitalSpreads',
            'scanCleanupInkPlacement',
            'scanCleanupToolbarContract',
            'scanCleanupLowDpiLargePage',
        ];
        const heavyShardIds = new Set(
            heavyScanCleanupFiles.map(
                (stem) => plan.find((shard) => shard.files.some((file) => basename(file, '.e2e.test.ts') === stem))?.id,
            ),
        );
        expect(heavyShardIds.has(undefined)).toBe(false);
        expect(heavyShardIds.size).toBe(heavyScanCleanupFiles.length);

        // Verify estimated total seconds across shards are balanced within 30s.
        const totals = plan.map((shard) => shard.estimatedSeconds);
        expect(Math.max(...totals) - Math.min(...totals)).toBeLessThanOrEqual(30);

        // Guard against silent shard degradation: every required spec (except
        // the CI-excluded savePipelineBenchmark) must carry a measured duration
        // weight, and no single unsplit spec or split half may exceed 160s.
        const allPlannedStems = [...new Set(plan.flatMap((shard) => shard.files.map((file) => basename(file, '.e2e.test.ts'))))].filter(
            (stem) => stem !== 'savePipelineBenchmark',
        );
        const missingDurationWeights = allPlannedStems.filter((stem) => !E2E_FILE_DURATION_SECONDS.has(stem));
        expect(missingDurationWeights, 'Add measured durations to E2E_FILE_DURATION_SECONDS in scripts/electron-e2e-lanes.mjs').toEqual([]);
        const oversizedUnits = allPlannedStems.flatMap((stem) => {
            const split = CROSS_LANE_CASE_SPLITS.get(stem);
            if (split) {
                return [
                    ...(split.partOneSeconds > 160 ? [`${stem}#1 (${String(split.partOneSeconds)}s)`] : []),
                    ...(split.partTwoSeconds > 160 ? [`${stem}#2 (${String(split.partTwoSeconds)}s)`] : []),
                ];
            }
            const seconds = E2E_FILE_DURATION_SECONDS.get(stem) ?? 0;
            return seconds > 160 ? [`${stem} (${String(seconds)}s)`] : [];
        });
        expect(oversizedUnits, 'Case-split any Electron E2E spec exceeding 160s so no single file bottlenecks a shard').toEqual([]);

        // Verify 100% exact case coverage across all 8 shards via Vitest static collection.
        const [fullCases, ...shardCaseLists] = await runWithConcurrency(
            [
                () => listCasesForProjects(requiredLanes, []),
                ...matrix.map(
                    (entry) => () =>
                        listCasesForProjects([entry.primaryLane], resolveElectronE2EShardArguments(entry.primaryLane, entry.shardSpec)),
                ),
            ],
            4,
        );
        const caseId = ({ file, name }: ICollectedCase) => `${file}:${name}`;
        const combined = shardCaseLists.flat();
        expect(combined.map(caseId).sort()).toEqual(fullCases!.map(caseId).sort());
        expect(new Set(combined.map(caseId)).size).toBe(fullCases!.length);
    });

    it('derives macOS Homebrew packages from the same per-spec tool requirements as Linux shards', () => {
        expect(resolveElectronE2EMacosBrewPackages('e2e-annotations')).toEqual(['poppler', 'qpdf', 'imagemagick']);
        expect(resolveElectronE2EMacosBrewPackages('e2e-drawing')).toEqual(['poppler', 'qpdf', 'ffmpeg']);
        expect(resolveElectronE2EMacosBrewPackages('e2e-save')).toEqual(['poppler', 'qpdf', 'ffmpeg']);
        expect(resolveElectronE2EMacosBrewPackages('e2e-smoke')).toEqual(['poppler', 'qpdf']);
    });
});
