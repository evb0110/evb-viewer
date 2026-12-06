import {execFile} from 'node:child_process';
import {basename, resolve} from 'node:path';
import {promisify} from 'node:util';
import {describe, expect, it} from 'vitest';
import {resolveElectronE2EShardArguments} from '@scripts/electron-e2e-lanes.mjs';

interface ICollectedCase {
    file: string;
    name: string;
}

// Median per-file case totals in seconds (CI runs 47623382103, 47653991751,
// 47660238971). Static collection below checks actual selectors without an app
// build. Runtime collection additionally expands parameterized tests.
const fileSeconds: Readonly<Record<string, number>> = {
    interopVpsAcceptance: 19.861,
    ocrJourney: 182.662,
    ocrSkewedColumnsDocx: 13.553,
    project8RecoveryCloseAcceptance: 83.174,
    squigglyMarkup: 8.659,
    textSelectOverHighlight: 5.969,
    unsavedWorkAnnotationRecovery: 157.846,
    annotationControls: 43.475,
    annotationLifecycle: 205.911,
    annotationTextInteraction: 34.245,
    drawShapeLifecycle: 30.758,
    sharedPdfSplit: 74.045,
};
const lifecycleCaseSeconds: Readonly<Record<string, number>> = {
    '#1686 saves a recovered note draft typed during rotation readback in the rotated page frame': 18.66,
    'preserves imported annotation geometry when Save is pressed during rotation readback': 12.764,
    'creates every shape, draw preset and markup with matching styles, undo, save and hard reopen': 68.212,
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
        if (file !== 'annotationLifecycle') {
            return duration;
        }
        const caseTimes = collected.map(({name}) => lifecycleCaseSeconds[name.split(' > ').at(-1)!]);
        const movedSeconds = caseTimes.reduce<number>((sum, time) => sum + (time ?? 0), 0);
        const measuredMovedTotal = Object.values(lifecycleCaseSeconds).reduce((sum, time) => sum + time, 0);
        return movedSeconds + (caseTimes.includes(undefined) ? duration - measuredMovedTotal : 0);
    });
    // In both measured partitions the longest file fits on one worker and
    // everything else fits on the second. Include that other worker's total.
    const longest = Math.max(...durations);
    return Math.max(longest, durations.reduce((sum, duration) => sum + duration, 0) - longest);
}

describe('Electron E2E lane shards', () => {
    it.each([
        {lane: 'e2e-annotations', maxGapSeconds: 26, maxShardSeconds: 183},
        {lane: 'e2e-drawing', maxGapSeconds: 2, maxShardSeconds: 107},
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

    it.each([
        ['e2e-annotations', ''],
        ['e2e-drawing', '3'],
        ['e2e-save', '1'],
    ])('rejects an unsupported shard %s:%s', (lane, shard) => {
        expect(() => resolveElectronE2EShardArguments(lane, shard)).toThrow('Invalid Electron E2E lane shard');
    });
});
