import { readdirSync } from 'node:fs';
import { fileURLToPath, pathToFileURL } from 'node:url';

// Electron E2E lanes are directories. Every directory of tests/e2e/electron
// except helpers and nightly is a lane of the required CI verdict
// (.github/workflows/ci.yml reads this list). A test file joins a lane by
// where it is saved.
// Each directory under nightly is a lane outside that verdict: ci-nightly.yml
// runs search, large-pdf and visible-window by name, and a person runs
// discovery against a private document corpus.
const E2E_ROOT = 'tests/e2e/electron';
const NOT_LANES = new Set(['helpers', 'nightly']);
const MAX_CROSS_LANE_SHARDS = 8;
const TARGET_SHARD_SECONDS = 190;
const DEFAULT_SPEC_SECONDS = 25;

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
            partOneSeconds: 104,
            partTwoSeconds: 104,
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
            partOneSeconds: 106,
            partTwoSeconds: 100,
        },
    ],
]);

// Cross-lane CI shard case splits keyed by spec basename, balanced from
// per-case durations in CI run 49227675988 (and medians across 49477940874,
// 49227675988, 49306455086). Each split half occupies its own shard bucket so
// every shard still needs at most one --testNamePattern.
export const CROSS_LANE_CASE_SPLITS = new Map([
    [
        'ocrJourney',
        {
            lane: 'e2e-annotations',
            file: 'ocrJourney',
            suite: 'Electron E2E - OCR journey',
            cases: [
                'preserves an accepted note through OCR cancel, crash recovery, resumed OCR and Save',
                'review-b6zk preserves a label accepted during background OCR',
                'keeps accepted bookmark and page-label edits through OCR, on screen and in the saved file',
            ],
            partOneSeconds: 39,
            partTwoSeconds: 24,
        },
    ],
    [
        'annotationLifecycle',
        {
            lane: 'e2e-drawing',
            file: 'annotationLifecycle',
            suite: 'Electron E2E - Annotation Lifecycle',
            cases: [
                '#1686 saves a recovered note draft typed during rotation readback in the rotated page frame',
                'creates every shape, draw preset and markup with matching styles, undo, save and hard reopen',
            ],
            partOneSeconds: 59,
            partTwoSeconds: 49,
        },
    ],
    [
        'unsavedWorkAnnotationRecovery',
        {
            lane: 'e2e-annotations',
            file: 'unsavedWorkAnnotationRecovery',
            suite: 'checkpointed annotation recovery',
            cases: [
                'A46 restores an acknowledged note after a second crash while startup is password-gated',
                'keeps an edit made just before SIGTERM',
                'protects and saves a new label on a document whose annotations alone exceed the draft budget',
                'recovers and saves an admitted large image alongside another dirty document',
            ],
            partOneSeconds: 68,
            partTwoSeconds: 76,
        },
    ],
]);

// Measured per-file durations (seconds) refreshed from CI run 50780722891
// after lightweight fixture cleanup (remaining specs from 49477940874,
// 49227675988, and 49306455086).
export const E2E_FILE_DURATION_SECONDS = new Map(
    Object.entries({
        interopVpsAcceptance: 16,
        ocrJourney: 63,
        ocrSelectionGeometry: 10,
        ocrSkewedColumnsDocx: 15,
        project8RecoveryCloseAcceptance: 99,
        squigglyMarkup: 12,
        textSelectOverHighlight: 12,
        unsavedWorkAnnotationRecovery: 144,
        bookmarkRenameDestinations: 32,
        djvuBookmarkDestinations: 12,
        djvuConversionLifecycle: 11,
        djvuConvertScratch: 10,
        djvuOpeningPageRead: 3,
        djvuVisiblePageIndicator: 10,
        fileOpenLoaderContinuity: 22,
        inactivePdfTabs: 20,
        jp2Open: 8,
        pdfConformanceQuiet: 6,
        prBlockingSmoke: 14,
        recentFiles: 50,
        recentHistoryResume: 14,
        annotationControls: 23,
        annotationLifecycle: 108,
        annotationTextInteraction: 28,
        drawShapeLifecycle: 25,
        // 8.8 s on a warm macOS arm64 run; doubled for 4-vCPU Linux runners.
        penTabletMode: 18,
        // 5.9 s on a warm macOS arm64 run; doubled for 4-vCPU Linux runners.
        whiteboard: 12,
        sharedPdfSplit: 71,
        compactPageLabelsStructuralOperations: 36,
        heavyInkSave: 24,
        moveDirtyTabSave: 15,
        moveTabViewState: 22,
        nativeSaveReopen: 56,
        optimizePdfDialog: 56,
        rendererCrashRecovery: 38,
        savedAnnotationPageOperation: 34,
        savePipeline: 92,
        unsavedWorkDraftRecovery: 40,
        unsavedWorkQuit: 21,
        assistantDraftRevision: 14,
        scanCleanupBornDigitalSpreads: 19,
        scanCleanupCatalogNavigation: 25,
        scanCleanupFinalAnnotationGraph: 20,
        scanCleanupInkPlacement: 20,
        scanCleanupLowDpiLargePage: 15,
        scanCleanupTabRestore: 14,
        scanCleanupTonalPreservation: 12,
        scanCleanupToolbarContract: 12,
        appUpdaterUx: 20,
        blockingPdfSaveSmoke: 39,
        djvuPrintHandoff: 9,
        emptyWorkspaceToolbar: 18,
        ocrLanguageModels: 25,
        scanCleanupRequiredPageOps: 15,
        startupHydration: 14,
        userInput: 7,
        pageNumberEditorCaret: 9,
        pageNumberingStartLimit: 10,
        printNativeFallback: 8,
        rapidPdfNavigation: 5,
        standardPdfFitModeContinuity: 15,
        viewerInvariantJourney: 14,
        viewerSmoke: 47,
    }),
);

// System-dependency and CPU-contention annotations per spec basename.
const IMAGEMAGICK_SPECS = new Set(['interopVpsAcceptance']);
const XDOTOOL_SPECS = new Set(['unsavedWorkQuit']);
const FFMPEG_SPECS = new Set(['drawShapeLifecycle', 'compactPageLabelsStructuralOperations']);
const TESSDATA_SPECS = new Set(['ocrJourney', 'ocrSelectionGeometry', 'ocrSkewedColumnsDocx', 'ocrLanguageModels']);
const HEAVY_SCAN_CLEANUP_SPECS = new Set([
    'scanCleanupBornDigitalSpreads',
    'scanCleanupToolbarContract',
    'scanCleanupInkPlacement',
    'scanCleanupLowDpiLargePage',
]);

/**
 * @typedef {{
 *   lane: string,
 *   file: string,
 *   baseName: string,
 *   seconds: number,
 *   needsImageMagick: boolean,
 *   needsXdotool: boolean,
 *   needsFfmpeg: boolean,
 *   needsTessdata: boolean,
 *   heavyScanCleanup: boolean,
 *   caseSplitPart?: {suite: string, cases: string[], part: 1 | 2},
 * }} IElectronE2EWorkUnit
 * @typedef {{
 *   id: string,
 *   label: string,
 *   primaryLane: string,
 *   lanes: string[],
 *   aptGroup: 'pdf' | 'pdf-ffmpeg' | 'pdf-imagemagick' | 'pdf-xdotool',
 *   needsTessdata: boolean,
 *   shardSpec: string,
 * }} IElectronE2EMatrixShard
 * @typedef {IElectronE2EMatrixShard & {
 *   shardIndex: number,
 *   shardCount: number,
 *   estimatedSeconds: number,
 *   files: string[],
 *   testNamePattern: string | null,
 * }} IElectronE2EShardPlan
 */

/** @param {string} value */
function escapeRegExp(value) {
    return typeof RegExp.escape === 'function' ? RegExp.escape(value) : value.replace(/[.*+?^${}()|[\]\\]/gu, '\\$&');
}

/** @param {{suite: string, cases: readonly string[]}} caseSplit @param {1 | 2} part */
function buildCaseSplitTestNamePattern(caseSplit, part) {
    const suite = escapeRegExp(caseSplit.suite);
    const cases = caseSplit.cases.map((name) => escapeRegExp(name)).join('|');
    const suitePrefix = `${suite} > `;
    const movedCases = `${suitePrefix}(?:${cases})$`;
    return part === 1 ? `^(?!${movedCases})` : `^(?:(?!${suitePrefix})|${movedCases})`;
}

/** @param {string} lane */
function listLaneSpecFiles(lane) {
    const directory = `${E2E_ROOT}/${lane.slice('e2e-'.length)}`;
    const entries = readdirSync(fileURLToPath(new URL(`../${directory}/`, import.meta.url)), { withFileTypes: true });
    return entries
        .filter((entry) => entry.isFile() && entry.name.endsWith('.e2e.test.ts'))
        .map((entry) => `${directory}/${entry.name}`)
        .sort();
}

/**
 * Plans duration-balanced cross-lane Electron E2E shards for CI, packing up to
 * 8 shards at `EVB_E2E_MAX_WORKERS=3` while spreading heavy scan-cleanup files
 * across separate shards and installing `imagemagick`, `xdotool`, and
 * `tessdata` only on the shards that actually need them.
 *
 * @param {readonly string[]} selectedLanes
 * @returns {IElectronE2EShardPlan[]}
 */
export function planElectronE2EShards(selectedLanes) {
    const sortedLanes = [...new Set(selectedLanes)].sort();
    if (sortedLanes.length === 0) {
        return [];
    }

    /** @type {Array<{lane: string, file: string, baseName: string, seconds: number}>} */
    const rawFiles = [];
    for (const lane of sortedLanes) {
        for (const file of listLaneSpecFiles(lane)) {
            const baseName = file.slice(file.lastIndexOf('/') + 1, -'.e2e.test.ts'.length);
            rawFiles.push({
                lane,
                file,
                baseName,
                seconds: E2E_FILE_DURATION_SECONDS.get(baseName) ?? DEFAULT_SPEC_SECONDS,
            });
        }
    }
    if (rawFiles.length === 0) {
        return [];
    }

    const totalSeconds = rawFiles.reduce((sum, entry) => sum + entry.seconds, 0);
    const hasImageMagick = rawFiles.some((entry) => IMAGEMAGICK_SPECS.has(entry.baseName));
    const hasXdotool = rawFiles.some((entry) => XDOTOOL_SPECS.has(entry.baseName));
    const hasFfmpeg = rawFiles.some((entry) => FFMPEG_SPECS.has(entry.baseName));
    const heavyScanCount = rawFiles.filter((entry) => HEAVY_SCAN_CLEANUP_SPECS.has(entry.baseName)).length;
    const hasOcrSplit = rawFiles.some((entry) => entry.lane === 'e2e-annotations' && entry.baseName === 'ocrJourney');
    const hasDrawingSplit = rawFiles.some((entry) => entry.lane === 'e2e-drawing' && entry.baseName === 'annotationLifecycle');
    const hasRecoverySplit = rawFiles.some(
        (entry) => entry.lane === 'e2e-annotations' && entry.baseName === 'unsavedWorkAnnotationRecovery',
    );

    const distinctToolGroups = Number(hasImageMagick) + Number(hasXdotool) + Number(hasFfmpeg);
    const minShardsForConstraints = Math.max(1, distinctToolGroups, heavyScanCount);
    const shardCount = Math.min(MAX_CROSS_LANE_SHARDS, Math.max(minShardsForConstraints, Math.ceil(totalSeconds / TARGET_SHARD_SECONDS)));
    // Keep case-split mega-files separated so each shard needs at most one --testNamePattern.
    let availableSplitBuckets = shardCount;
    const splitOcr = hasOcrSplit && availableSplitBuckets >= 2;
    if (splitOcr) {
        availableSplitBuckets -= 2;
    }
    const splitDrawing = hasDrawingSplit && availableSplitBuckets >= 2;
    if (splitDrawing) {
        availableSplitBuckets -= 2;
    }
    const splitRecovery = hasRecoverySplit && availableSplitBuckets >= 2;

    /** @type {IElectronE2EWorkUnit[]} */
    const units = [];
    for (const entry of rawFiles) {
        const splitConfig = CROSS_LANE_CASE_SPLITS.get(entry.baseName);
        const shouldSplit =
            splitConfig &&
            splitConfig.lane === entry.lane &&
            ((entry.baseName === 'ocrJourney' && splitOcr) ||
                (entry.baseName === 'annotationLifecycle' && splitDrawing) ||
                (entry.baseName === 'unsavedWorkAnnotationRecovery' && splitRecovery));
        const sharedFlags = {
            lane: entry.lane,
            file: entry.file,
            baseName: entry.baseName,
            needsImageMagick: IMAGEMAGICK_SPECS.has(entry.baseName),
            needsXdotool: XDOTOOL_SPECS.has(entry.baseName),
            needsFfmpeg: FFMPEG_SPECS.has(entry.baseName),
            needsTessdata: TESSDATA_SPECS.has(entry.baseName),
            heavyScanCleanup: HEAVY_SCAN_CLEANUP_SPECS.has(entry.baseName),
        };
        if (shouldSplit) {
            units.push(
                {
                    ...sharedFlags,
                    seconds: splitConfig.partOneSeconds,
                    caseSplitPart: { suite: splitConfig.suite, cases: splitConfig.cases, part: 1 },
                },
                {
                    ...sharedFlags,
                    seconds: splitConfig.partTwoSeconds,
                    caseSplitPart: { suite: splitConfig.suite, cases: splitConfig.cases, part: 2 },
                },
            );
        } else {
            units.push({
                ...sharedFlags,
                seconds: entry.seconds,
            });
        }
    }

    const buckets = Array.from({ length: shardCount }, () => ({
        units: /** @type {IElectronE2EWorkUnit[]} */ ([]),
        seconds: 0,
        hasCaseSplit: false,
        hasImageMagick: false,
        hasXdotool: false,
        hasFfmpeg: false,
        heavyScanCount: 0,
    }));

    /** @param {number} index @param {IElectronE2EWorkUnit} unit */
    const assign = (index, unit) => {
        const bucket = buckets[index];
        if (!bucket) {
            throw new Error(`Invalid shard bucket index ${String(index)}`);
        }
        bucket.units.push(unit);
        bucket.seconds += unit.seconds;
        if (unit.caseSplitPart) {
            bucket.hasCaseSplit = true;
        }
        if (unit.needsImageMagick) {
            bucket.hasImageMagick = true;
        }
        if (unit.needsXdotool) {
            bucket.hasXdotool = true;
        }
        if (unit.needsFfmpeg) {
            bucket.hasFfmpeg = true;
        }
        if (unit.heavyScanCleanup) {
            bucket.heavyScanCount += 1;
        }
    };

    /** @type {Set<IElectronE2EWorkUnit>} */
    const placed = new Set();
    const xdotoolBucketIndex = shardCount >= 3 ? 2 : shardCount - 1;
    const ffmpegBucketIndex = hasImageMagick
        ? hasXdotool
            ? shardCount >= 4
                ? 3
                : 1
            : shardCount >= 2
              ? 1
              : 0
        : hasXdotool && xdotoolBucketIndex === 0 && shardCount >= 2
          ? 1
          : 0;

    // 1. Pin imagemagick, xdotool, and ffmpeg specs onto distinct buckets so
    // each apt group installs only the single extra tool its shard uses.
    for (const unit of units) {
        if (unit.needsImageMagick) {
            assign(0, unit);
            placed.add(unit);
        } else if (unit.needsXdotool) {
            assign(xdotoolBucketIndex, unit);
            placed.add(unit);
        } else if (unit.needsFfmpeg) {
            assign(ffmpegBucketIndex, unit);
            placed.add(unit);
        }
    }

    /** @param {number} index */
    const bucketSeconds = (index) => buckets[index]?.seconds ?? Number.POSITIVE_INFINITY;
    /** @param {number} index */
    const bucketHeavyScanCount = (index) => buckets[index]?.heavyScanCount ?? Number.POSITIVE_INFINITY;

    // 2. Pin tessdata specs onto buckets 0 and 1 (so at most 2 shards stage tessdata).
    const tessdataBucketIndices = shardCount >= 2 ? [0, 1] : [0];
    const tessdataUnits = units
        .filter((unit) => unit.needsTessdata && !placed.has(unit))
        .sort((left, right) => right.seconds - left.seconds || left.file.localeCompare(right.file));
    for (const unit of tessdataUnits) {
        const candidateIndices = unit.caseSplitPart
            ? tessdataBucketIndices.filter((index) => !buckets[index]?.hasCaseSplit)
            : tessdataBucketIndices;
        const targetIndex = (candidateIndices.length > 0 ? candidateIndices : tessdataBucketIndices).reduce((best, index) =>
            bucketSeconds(index) < bucketSeconds(best) ? index : best,
        );
        assign(targetIndex, unit);
        placed.add(unit);
    }

    // 3. Pin remaining case-split halves (e.g. annotationLifecycle) onto distinct non-case-split buckets.
    const remainingSplitUnits = units
        .filter((unit) => unit.caseSplitPart && !placed.has(unit))
        .sort((left, right) => right.seconds - left.seconds || left.file.localeCompare(right.file));
    for (const unit of remainingSplitUnits) {
        const eligible = buckets
            .map((_, index) => index)
            .filter((index) => !buckets[index]?.hasCaseSplit)
            .sort((left, right) => {
                // Prefer non-tessdata buckets so tessdata shards don't overload.
                const leftPreferred = tessdataBucketIndices.includes(left) ? 1 : 0;
                const rightPreferred = tessdataBucketIndices.includes(right) ? 1 : 0;
                return leftPreferred - rightPreferred || bucketSeconds(left) - bucketSeconds(right);
            });
        assign(eligible[0] ?? 0, unit);
        placed.add(unit);
    }

    // 4. Spread heavy scan-cleanup files across distinct buckets so two heavy
    // scan-cleanup pipelines never contend on the same 4-vCPU runner.
    const heavyScanUnits = units
        .filter((unit) => unit.heavyScanCleanup && !placed.has(unit))
        .sort((left, right) => right.seconds - left.seconds || left.file.localeCompare(right.file));
    for (const unit of heavyScanUnits) {
        const eligible = buckets
            .map((_, index) => index)
            .sort((left, right) => bucketHeavyScanCount(left) - bucketHeavyScanCount(right) || bucketSeconds(left) - bucketSeconds(right));
        assign(eligible[0] ?? 0, unit);
        placed.add(unit);
    }

    // 5. Pack remaining work units with longest-processing-time-first greedy balance.
    const remainingUnits = units
        .filter((unit) => !placed.has(unit))
        .sort((left, right) => right.seconds - left.seconds || left.file.localeCompare(right.file));
    for (const unit of remainingUnits) {
        const targetIndex = buckets
            .map((_, index) => index)
            .reduce((best, index) => (bucketSeconds(index) < bucketSeconds(best) ? index : best));
        assign(targetIndex, unit);
    }

    const activeBuckets = buckets.filter((bucket) => bucket.units.length > 0);
    const activeCount = activeBuckets.length;
    const laneSetSpec = sortedLanes.join(',');

    return activeBuckets.map((bucket, index) => {
        const lanes = [...new Set(bucket.units.map((unit) => unit.lane))].sort();
        const files = [...new Set(bucket.units.map((unit) => unit.file))].sort();
        const splitUnit = bucket.units.find((unit) => unit.caseSplitPart);
        /** @type {'pdf' | 'pdf-ffmpeg' | 'pdf-imagemagick' | 'pdf-xdotool'} */
        const aptGroup = bucket.hasImageMagick
            ? 'pdf-imagemagick'
            : bucket.hasXdotool
              ? 'pdf-xdotool'
              : bucket.hasFfmpeg
                ? 'pdf-ffmpeg'
                : 'pdf';
        const needsTessdata = bucket.units.some((unit) => unit.needsTessdata);
        const shardIndex = index + 1;
        return {
            id: `shard-${String(shardIndex)}`,
            label: `${String(shardIndex)}/${String(activeCount)}`,
            shardIndex,
            shardCount: activeCount,
            primaryLane: lanes[0] ?? sortedLanes[0] ?? 'e2e-smoke',
            lanes,
            aptGroup,
            needsTessdata,
            shardSpec: `plan:${String(shardIndex)}/${String(activeCount)}:${laneSetSpec}`,
            estimatedSeconds: bucket.seconds,
            files,
            testNamePattern: splitUnit?.caseSplitPart
                ? buildCaseSplitTestNamePattern(splitUnit.caseSplitPart, splitUnit.caseSplitPart.part)
                : null,
        };
    });
}

/**
 * Compact CI matrix payload for `.github/workflows/ci.yml` `electron_e2e`.
 * @param {readonly string[]} lanes
 * @returns {IElectronE2EMatrixShard[]}
 */
export function expandElectronE2ELaneMatrix(lanes) {
    return planElectronE2EShards(lanes).map(({ id, label, primaryLane, lanes: shardLanes, aptGroup, needsTessdata, shardSpec }) => ({
        id,
        label,
        primaryLane,
        lanes: shardLanes,
        aptGroup,
        needsTessdata,
        shardSpec,
    }));
}

/** @param {string} primaryLane @param {string} shardSpec */
export function resolveElectronE2EPlanArguments(primaryLane, shardSpec) {
    const match = /^plan:([1-9][0-9]*)\/([1-9][0-9]*):([a-z0-9,-]+)$/u.exec(shardSpec);
    if (!match) {
        throw new Error(`Invalid Electron E2E shard plan spec: ${shardSpec}`);
    }
    const shardIndex = Number(match[1]);
    const expectedCount = Number(match[2]);
    const selectedLanes = (match[3] ?? '').split(',').filter(Boolean);
    const plan = planElectronE2EShards(selectedLanes);
    if (plan.length !== expectedCount || shardIndex < 1 || shardIndex > plan.length) {
        throw new Error(`Electron E2E shard plan mismatch for ${shardSpec}: planned ${String(plan.length)} shard(s)`);
    }
    const target = plan[shardIndex - 1];
    if (!target || target.primaryLane !== primaryLane) {
        throw new Error(`Electron E2E shard primary lane mismatch: expected ${target?.primaryLane ?? 'none'}, got ${primaryLane}`);
    }
    /** @type {string[]} */
    const args = [];
    for (const lane of target.lanes) {
        if (lane !== primaryLane) {
            args.push('--project', lane);
        }
    }
    args.push(...target.files);
    if (target.testNamePattern) {
        args.push('--testNamePattern', target.testNamePattern);
    }
    return args;
}

/** @param {string} lane @param {string} shard */
export function resolveElectronE2EShardArguments(lane, shard) {
    if (shard.startsWith('plan:')) {
        return resolveElectronE2EPlanArguments(lane, shard);
    }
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
        args.push('--testNamePattern', buildCaseSplitTestNamePattern(caseSplit, shard === '1' ? 1 : 2));
    }
    return args;
}

/** @param {string} directory */
function listLaneDirectories(directory) {
    const entries = readdirSync(fileURLToPath(new URL(`../${directory}/`, import.meta.url)), { withFileTypes: true });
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

/**
 * Resolve Homebrew packages required to run a full required Electron E2E lane on macOS.
 * Derived from the same per-spec tool annotations used by Linux shard planning so
 * macOS nightly lanes cannot drift from spec tool requirements.
 *
 * @param {string} lane
 * @returns {string[]}
 */
export function resolveElectronE2EMacosBrewPackages(lane) {
    const baseNames = listLaneSpecFiles(lane).map((file) => file.slice(file.lastIndexOf('/') + 1, -'.e2e.test.ts'.length));
    const packages = ['poppler', 'qpdf'];
    if (baseNames.some((name) => IMAGEMAGICK_SPECS.has(name))) {
        packages.push('imagemagick');
    }
    if (baseNames.some((name) => FFMPEG_SPECS.has(name))) {
        packages.push('ffmpeg');
    }
    return packages;
}

if (process.argv[1] && import.meta.url === pathToFileURL(process.argv[1]).href) {
    const [, , command, lane = '', shard = ''] = process.argv;
    if (command === '--lane-shard') {
        console.log(resolveElectronE2EShardArguments(lane, shard).join('\n'));
    } else if (command === '--macos-brew-packages') {
        console.log(resolveElectronE2EMacosBrewPackages(lane).join(' '));
    } else {
        // The nightly workflow still runs each required lane unsharded.
        console.log(`lanes=${JSON.stringify(listRequiredElectronE2ELanes().map((requiredLane) => requiredLane.name))}`);
    }
}
