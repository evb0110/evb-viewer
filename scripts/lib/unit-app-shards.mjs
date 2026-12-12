import { globSync, statSync } from 'node:fs';
import { resolve, sep } from 'node:path';
import { fileURLToPath } from 'node:url';

const unitAppDirectory = 'tests/unit/app';
export const UNIT_APP_TEST_PATTERN = `${unitAppDirectory}/**/*.test.ts`;
export const UNIT_APP_SHARD_COUNT = 2;
const repoRoot = fileURLToPath(new URL('../../', import.meta.url));

/** @type {readonly (readonly string[])[]} */
export const UNIT_APP_SHARD_PROJECTS = Object.freeze([
    Object.freeze(['unit-core', 'unit-app', 'unit-policy']),
    Object.freeze(['unit-app']),
]);

// Per-file isolation overhead baseline for an ordinary unit-app file (threads
// pool with isolate: true) and the combined scheduling weight of unit-core +
// unit-policy on shard 1. Derived from CI run 47912253529 (165.54s wall across
// 611 files) and local Vitest JSON profiling.
const DEFAULT_APP_FILE_WEIGHT = 1;
const CORE_AND_POLICY_BASE_WEIGHT = 90;

// Extra execution weight (seconds above the ordinary isolated file baseline)
// for the slowest unit-app files. Phase 1 balances these heavy files evenly
// across shards before Phase 2 applies the core+policy offset to ordinary files.
const HEAVY_APP_FILE_EXTRA_WEIGHTS = new Map(
    Object.entries({
        'tests/unit/app/platform/browserPageOpsWasm.test.ts': 11,
        'tests/unit/app/platform/browserDocumentsFileCapability.test.ts': 9,
        'tests/unit/app/modules/scan-cleanup/scanCleanupWorkspaceSession.test.ts': 7,
        'tests/unit/app/platform/browserWindowTabs.test.ts': 6,
        'tests/unit/app/platform/searchCapability.test.ts': 5,
        'tests/unit/app/modules/scan-cleanup/scanCleanupRunCoordinator.test.ts': 3,
        'tests/unit/app/modules/pdf-viewer/runtime/sessions/pdfViewportSessionBehavior.test.ts': 2.5,
        'tests/unit/app/modules/scan-cleanup/scanCleanupPreferencesStore.test.ts': 2.5,
        'tests/unit/app/platform/browserPdfValidation.test.ts': 2,
        'tests/unit/app/platform/browserDocumentRepository.test.ts': 1.5,
        'tests/unit/app/platform/browserWorkingCopyService.test.ts': 1.5,
        'tests/unit/app/modules/pdf-viewer/runtime/sessions/pdfDocumentSession.test.ts': 1.5,
        'tests/unit/app/modules/pdf-viewer/engine/pdfPageRasterScheduler.test.ts': 1.2,
        'tests/unit/app/platform/browserQpdfEngine.test.ts': 1.2,
        'tests/unit/app/modules/workspace-shell/composables/useWorkspacePrintOmittedAnnotations.test.ts': 1.1,
        'tests/unit/app/platform/browserDjvuWorkerClient.test.ts': 1.1,
        'tests/unit/app/platform/browserScanCleanupTrustedMrc.test.ts': 1,
        'tests/unit/app/platform/browserSearchWorker.test.ts': 1,
        'tests/unit/app/modules/pdf-viewer/runtime/sessions/pdfSessionTransitions.test.ts': 1,
        'tests/unit/app/modules/workspace-shell/composables/workspaceRasterExportLifecycle.test.ts': 1,
        'tests/unit/app/platform/browserOcrCapability.test.ts': 1,
    }),
);

/** @typedef {{shard: number, projects: string[]}} IUnitAppShardMatrixEntry */
/** @typedef {{shard: number, projects: readonly string[], files: string[], appWeight: number, totalWeight: number}} IUnitAppShardPartition */

/** @param {string} value @returns {number} */
function fnv1a32(value) {
    let hash = 0x81_1c_9d_c5;
    for (let index = 0; index < value.length; index += 1) {
        hash ^= value.charCodeAt(index);
        hash = Math.imul(hash, 0x01_00_01_93) >>> 0;
    }
    return hash;
}

/**
 * Expands the CI matrix entries for the `unit_app` job.
 * Shard 1 runs `unit-core`, `unit-policy`, and its weight-balanced share of `unit-app`.
 * Shard 2 runs the remaining weight-balanced share of `unit-app`.
 * @param {boolean} unitAppSelected
 * @returns {IUnitAppShardMatrixEntry[]}
 */
export function expandUnitAppShardMatrix(unitAppSelected) {
    if (!unitAppSelected) {
        return [];
    }
    return UNIT_APP_SHARD_PROJECTS.map((projects, index) => ({
        shard: index + 1,
        projects: [...projects],
    }));
}

/** @param {string} [cwd] @returns {string[]} */
export function listUnitAppTestFiles(cwd = repoRoot) {
    return globSync(UNIT_APP_TEST_PATTERN, { cwd })
        .map((file) => file.split(sep).join('/'))
        .filter((file) => statSync(resolve(cwd, file), { throwIfNoEntry: false })?.isFile())
        .sort();
}

/**
 * Deterministically partitions all discovered `unit-app` test files across the
 * configured shards with zero omissions and zero duplicates.
 * @param {readonly string[]} [files]
 * @returns {IUnitAppShardPartition[]}
 */
export function partitionUnitAppTestFiles(files = listUnitAppTestFiles()) {
    const normalized = files.map((file) => file.split(sep).join('/'));
    if (new Set(normalized).size !== normalized.length) {
        throw new Error('Expected unit-app test files to be unique');
    }

    const shards = UNIT_APP_SHARD_PROJECTS.map((projects, index) => ({
        shard: index + 1,
        projects,
        files: /** @type {string[]} */ ([]),
        appWeight: 0,
        totalWeight: 0,
    }));

    /** @type {Array<{file: string, weight: number}>} */
    const heavyFiles = [];
    /** @type {string[]} */
    const ordinaryFiles = [];

    for (const file of [...normalized].sort()) {
        const extraWeight = HEAVY_APP_FILE_EXTRA_WEIGHTS.get(file);
        if (extraWeight !== undefined) {
            heavyFiles.push({ file, weight: DEFAULT_APP_FILE_WEIGHT + extraWeight });
        } else {
            ordinaryFiles.push(file);
        }
    }

    // Phase 1: spread heavy files evenly across shards (LPT, heaviest first)
    // so the slowest suites never pile onto one shard.
    heavyFiles.sort((left, right) => right.weight - left.weight || left.file.localeCompare(right.file));
    for (const { file, weight } of heavyFiles) {
        const target = shards.reduce((lightest, candidate) => (candidate.appWeight < lightest.appWeight ? candidate : lightest));
        target.files.push(file);
        target.appWeight += weight;
        target.totalWeight += weight;
    }

    // Phase 2: account for unit-core + unit-policy on shard 1, then scatter
    // remaining discovered files deterministically by path hash so directory
    // clusters (e.g. Vue SFCs vs pure utilities) distribute evenly.
    if (shards[0]) {
        shards[0].totalWeight += CORE_AND_POLICY_BASE_WEIGHT;
    }
    const scatteredOrdinary = ordinaryFiles
        .map((file) => ({ file, hash: fnv1a32(file) }))
        .sort((left, right) => left.hash - right.hash || left.file.localeCompare(right.file));
    for (const { file } of scatteredOrdinary) {
        const target = shards.reduce((lightest, candidate) => (candidate.totalWeight < lightest.totalWeight ? candidate : lightest));
        target.files.push(file);
        target.appWeight += DEFAULT_APP_FILE_WEIGHT;
        target.totalWeight += DEFAULT_APP_FILE_WEIGHT;
    }

    for (const shard of shards) {
        shard.files.sort();
    }
    return shards;
}

/**
 * Returns the deterministic list of `unit-app` test files assigned to the given shard.
 * @param {string | number} shardNumber
 * @param {readonly string[]} [files]
 * @returns {string[]}
 */
export function selectUnitAppShardFiles(shardNumber, files = listUnitAppTestFiles()) {
    const raw = typeof shardNumber === 'number' ? String(shardNumber) : String(shardNumber).trim();
    const parsed = /^\d+$/u.test(raw) ? Number(raw) : Number.NaN;
    if (!Number.isInteger(parsed) || parsed < 1 || parsed > UNIT_APP_SHARD_COUNT) {
        throw new Error(`Expected a unit-app shard number from 1 to ${UNIT_APP_SHARD_COUNT}, got ${shardNumber}`);
    }
    const partition = partitionUnitAppTestFiles(files)[parsed - 1];
    if (!partition) {
        throw new Error(`Missing unit-app partition for shard ${parsed}`);
    }
    return partition.files;
}
