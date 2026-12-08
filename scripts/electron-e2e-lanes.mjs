import {readdirSync} from 'node:fs';
import {fileURLToPath, pathToFileURL} from 'node:url';

// Electron E2E lanes are directories. Every directory of tests/e2e/electron
// except helpers and nightly is a lane of the required CI verdict
// (.github/workflows/ci.yml reads this list). A test file joins a lane by
// where it is saved.
// Each directory under nightly is a lane outside that verdict: ci-nightly.yml
// runs search, large-pdf and visible-window by name, and a person runs
// discovery against a private document corpus.
const E2E_ROOT = 'tests/e2e/electron';
const NOT_LANES = new Set(['helpers', 'nightly']);

// Balanced two-shard partitions by measured verbose case durations across
// warm CI runs: 48084635783 for annotations; 47623382103, 47653991751 and
// 47660238971 for drawing; 47894863225, 47915188108 and 47918332836 for save
// and scan-cleanup. Unlisted files stay on shard 1.
const SHARD_TWO_FILES = new Map([
    ['e2e-annotations', ['unsavedWorkAnnotationRecovery', 'interopVpsAcceptance', 'ocrSkewedColumnsDocx']],
    ['e2e-drawing', ['sharedPdfSplit', 'drawShapeLifecycle']],
    [
        'e2e-save',
        ['savePipeline', 'unsavedWorkDraftRecovery', 'optimizePdfDialog', 'rendererCrashRecovery', 'moveTabViewState', 'moveDirtyTabSave'],
    ],
    ['e2e-scan-cleanup', ['scanCleanupBornDigitalSpreads', 'scanCleanupToolbarContract']],
]);

// Single heavy spec files can exceed the rest of their lane combined. Moving
// named cases to shard 2 balances wall time without renaming any test IDs.
const SHARD_TWO_CASE_SPLITS = new Map([
    [
        'e2e-annotations',
        {
            file: 'ocrJourney',
            suite: 'Electron E2E - OCR journey',
            cases: [
                'preserves an accepted note through OCR cancel, crash recovery, resumed OCR and Save',
                'review-b6zk preserves a label accepted during background OCR',
            ],
        },
    ],
    [
        'e2e-drawing',
        {
            file: 'annotationLifecycle',
            suite: 'Electron E2E - Annotation Lifecycle',
            cases: [
                '#1686 saves a recovered note draft typed during rotation readback in the rotated page frame',
                'preserves imported annotation geometry when Save is pressed during rotation readback',
                'creates every shape, draw preset and markup with matching styles, undo, save and hard reopen',
            ],
        },
    ],
]);

/** @param {string[]} lanes */
export function expandElectronE2ELaneMatrix(lanes) {
    return lanes.flatMap((lane) => (SHARD_TWO_FILES.has(lane) ? [1, 2] : [0]).map((shard) => ({lane, shard})));
}

/** @param {string} lane @param {string} shard */
export function resolveElectronE2EShardArguments(lane, shard) {
    const shardTwo = SHARD_TWO_FILES.get(lane);
    if (!shardTwo || (shard !== '1' && shard !== '2')) {
        throw new Error(`Invalid Electron E2E lane shard ${lane}:${shard}. Expected shard 1 or 2 of a sharded lane.`);
    }
    const directory = `${E2E_ROOT}/${lane.slice('e2e-'.length)}`;
    const shardTwoPaths = shardTwo.map((file) => `${directory}/${file}.e2e.test.ts`);
    const args = shard === '1' ? shardTwoPaths.flatMap((file) => ['--exclude', file]) : [...shardTwoPaths];
    const caseSplit = SHARD_TWO_CASE_SPLITS.get(lane);
    if (caseSplit) {
        if (shard === '2') {
            args.push(`${directory}/${caseSplit.file}.e2e.test.ts`);
        }
        const suite = RegExp.escape(caseSplit.suite);
        const cases = caseSplit.cases.map((name) => RegExp.escape(name)).join('|');
        const suitePrefix = `${suite} > `;
        const movedCases = `${suitePrefix}(?:${cases})$`;
        const pattern = shard === '1' ? `^(?!${movedCases})` : `^(?:(?!${suitePrefix})|${movedCases})`;
        args.push('--testNamePattern', pattern);
    }
    return args;
}

/** @param {string} directory */
function listLaneDirectories(directory) {
    const entries = readdirSync(fileURLToPath(new URL(`../${directory}/`, import.meta.url)), {withFileTypes: true});
    const strayTest = entries.find((entry) => entry.isFile() && entry.name.endsWith('.e2e.test.ts'));
    if (strayTest) {
        throw new Error(`${directory}/${strayTest.name} is in no lane; move it into a lane directory`);
    }
    return entries
        .filter((entry) => entry.isDirectory() && !NOT_LANES.has(entry.name))
        .map((entry) => ({
            name: `e2e-${entry.name}`,
            directory: `${directory}/${entry.name}`,
        }))
        .sort((left, right) => left.name.localeCompare(right.name));
}

export function listRequiredElectronE2ELanes() {
    return listLaneDirectories(E2E_ROOT);
}

export function listNightlyElectronE2ELanes() {
    return listLaneDirectories(`${E2E_ROOT}/nightly`);
}

if (process.argv[1] && import.meta.url === pathToFileURL(process.argv[1]).href) {
    const [, , command, lane = '', shard = ''] = process.argv;
    if (command === '--lane-shard') {
        console.log(resolveElectronE2EShardArguments(lane, shard).join('\n'));
    } else {
        // The nightly workflow still runs each required lane unsharded.
        console.log(`lanes=${JSON.stringify(listRequiredElectronE2ELanes().map((requiredLane) => requiredLane.name))}`);
    }
}
