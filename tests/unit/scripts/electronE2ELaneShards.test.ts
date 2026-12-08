import {execFile} from 'node:child_process';
import {basename, resolve} from 'node:path';
import {promisify} from 'node:util';
import {describe, expect, it} from 'vitest';
import {resolveElectronE2EShardArguments} from '@scripts/electron-e2e-lanes.mjs';

interface ICollectedCase {
    file: string;
    name: string;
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

async function listCases(lane: string, args: string[]) {
    const vitest = resolve(process.cwd(), 'node_modules/vitest/vitest.mjs');
    const {stdout} = await exec(process.execPath, [vitest, 'list', '--project', lane, ...args, '--json']);
    return JSON.parse(stdout) as ICollectedCase[];
}

function twoWorkerSeconds(cases: ICollectedCase[]) {
    const casesByFile = Map.groupBy(cases, ({file}) => basename(file, '.e2e.test.ts'));
    const durations = [...casesByFile].map(([file, collected]) => {
        const duration = fileSeconds[file] ?? 0;
        const movedCases = movedCaseSecondsByFile[file];
        if (!movedCases) {
            return duration;
        }
        const caseTimes = collected.map(({name}) => movedCases[name.split(' > ').at(-1)!]);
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
    it.each([
        {lane: 'e2e-annotations', maxGapSeconds: 8, maxShardSeconds: 130},
        {lane: 'e2e-drawing', maxGapSeconds: 2, maxShardSeconds: 107},
        {lane: 'e2e-save', maxGapSeconds: 2, maxShardSeconds: 116},
        {lane: 'e2e-scan-cleanup', maxGapSeconds: 2, maxShardSeconds: 120},
    ])('partitions every collected $lane case and balances the measured files', async ({lane, maxGapSeconds, maxShardSeconds}) => {
        const [full, first, second] = await Promise.all([
            listCases(lane, []),
            listCases(lane, resolveElectronE2EShardArguments(lane, '1')),
            listCases(lane, resolveElectronE2EShardArguments(lane, '2')),
        ]);
        const caseIds = (cases: ICollectedCase[]) => cases.map(({file, name}) => `${file}:${name}`).sort();
        expect(first.length).toBeGreaterThan(0);
        expect(second.length).toBeGreaterThan(0);
        expect(caseIds([...first, ...second])).toEqual(caseIds(full));
        expect(new Set(caseIds([...first, ...second])).size).toBe(full.length);

        const firstSeconds = twoWorkerSeconds(first);
        const secondSeconds = twoWorkerSeconds(second);
        expect(Math.abs(firstSeconds - secondSeconds)).toBeLessThanOrEqual(maxGapSeconds);
        expect(Math.max(firstSeconds, secondSeconds)).toBeLessThanOrEqual(maxShardSeconds);
    });

    it('places the heaviest paired files on separate shards in save and scan-cleanup', async () => {
        const fileSet = (cases: ICollectedCase[]) => new Set(cases.map(({file}) => basename(file, '.e2e.test.ts')));
        const [scanFirst, scanSecond, saveFirst, saveSecond] = await Promise.all([
            listCases('e2e-scan-cleanup', resolveElectronE2EShardArguments('e2e-scan-cleanup', '1')),
            listCases('e2e-scan-cleanup', resolveElectronE2EShardArguments('e2e-scan-cleanup', '2')),
            listCases('e2e-save', resolveElectronE2EShardArguments('e2e-save', '1')),
            listCases('e2e-save', resolveElectronE2EShardArguments('e2e-save', '2')),
        ]);
        expect(fileSet(scanFirst).has('scanCleanupInkPlacement')).toBe(true);
        expect(fileSet(scanSecond).has('scanCleanupBornDigitalSpreads')).toBe(true);
        expect(fileSet(saveFirst).has('compactPageLabelsStructuralOperations')).toBe(true);
        expect(fileSet(saveSecond).has('savePipeline')).toBe(true);
    });

    it.each([
        ['e2e-annotations', ''],
        ['e2e-drawing', '3'],
        ['e2e-save', '0'],
        ['e2e-scan-cleanup', '3'],
        ['e2e-smoke', '1'],
    ])('rejects an unsupported shard %s:%s', (lane, shard) => {
        expect(() => resolveElectronE2EShardArguments(lane, shard)).toThrow('Invalid Electron E2E lane shard');
    });
});
