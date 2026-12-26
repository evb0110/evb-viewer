import { globSync, statSync } from 'node:fs';
import { resolve, sep } from 'node:path';
import { fileURLToPath } from 'node:url';

const browserSpecsDirectory = 'tests/integration/browser';
export const BROWSER_SPECS_PATTERN = `${browserSpecsDirectory}/**/*.test.ts`;
export const LANDING_BROWSER_ENTRY_TEST = `${browserSpecsDirectory}/landingBrowserEntry.test.ts`;
export const BROWSER_SHARD_MODES = Object.freeze(/** @type {const} */ (['all', 'esbuild', 'nuxt']));
const repoRoot = fileURLToPath(new URL('../../', import.meta.url));
const defaultAllShardCount = 4;
const defaultEsbuildShardCount = 1;
const defaultNuxtShardCount = 4;

// Specs that bundle tiny entries with esbuild and serve their own local HTTP
// harness without touching the Nuxt app server, tessdata, or djvulibre-bin.
export const ESBUILD_ONLY_BROWSER_SPECS = Object.freeze([
    `${browserSpecsDirectory}/browserAnnotationSaveAcceptance.test.ts`,
    `${browserSpecsDirectory}/browserDjvuFinalizationAcceptance.test.ts`,
    `${browserSpecsDirectory}/browserDjvuPngExportAcceptance.test.ts`,
    `${browserSpecsDirectory}/browserDjvuRasterContentAcceptance.test.ts`,
    `${browserSpecsDirectory}/browserImageCombineHostAcceptance.test.ts`,
    `${browserSpecsDirectory}/browserOptimizeAcceptance.test.ts`,
    `${browserSpecsDirectory}/browserPageOpsAcceptance.test.ts`,
    `${browserSpecsDirectory}/browserRasterIoAcceptance.test.ts`,
    `${browserSpecsDirectory}/browserScanCleanupLosslessAcceptance.test.ts`,
    `${browserSpecsDirectory}/browserScanCleanupMrcAcceptance.test.ts`,
    `${browserSpecsDirectory}/browserStorePortAcceptance.test.ts`,
    `${browserSpecsDirectory}/viewerInvariants.test.ts`,
    `${browserSpecsDirectory}/yandexWasmRollover.test.ts`,
]);

const esbuildOnlyBrowserSpecSet = new Set(ESBUILD_ONLY_BROWSER_SPECS);

// Specs that read staged Tesseract language models from resources/tesseract/tessdata.
export const TESSDATA_BROWSER_SPECS = Object.freeze([
    `${browserSpecsDirectory}/browserPanelCompilePrewarm.test.ts`,
    `${browserSpecsDirectory}/documentOcrLargeOutputUi.test.ts`,
    `${browserSpecsDirectory}/documentOcrPreprocessingUi.test.ts`,
    `${browserSpecsDirectory}/documentOcrProgressUi.test.ts`,
    `${browserSpecsDirectory}/documentSearchHighlightsUi.test.ts`,
]);

const tessdataBrowserSpecSet = new Set(TESSDATA_BROWSER_SPECS);

// Specs that invoke djvulibre-bin (`c44` / `djvm`) to synthesize DjVu fixtures.
export const DJVU_BROWSER_SPECS = Object.freeze([`${browserSpecsDirectory}/browserDjvuConversionUi.test.ts`]);

const djvuBrowserSpecSet = new Set(DJVU_BROWSER_SPECS);

// Measured test-file durations (seconds, rounded up) refreshed from CI run
// 50780722891 after lightweight fixture cleanup (remaining specs from
// 49477940874, 49227675988, 49306455086, 48898188596, and 48895865118).
// New specs start at 30s.
export const BROWSER_SPEC_DURATION_SECONDS = new Map(
    Object.entries({
        browserAnnotationSaveAcceptance: 3,
        browserDjvuConversionUi: 24,
        browserDjvuFinalizationAcceptance: 17,
        browserDjvuPngExportAcceptance: 3,
        browserDjvuRasterContentAcceptance: 2,
        browserDocumentCrashRecoveryUi: 8,
        browserDocumentPreservationUi: 11,
        browserDocumentSaveUi: 11,
        browserImageCombineHostAcceptance: 2,
        browserOptimizeAcceptance: 3,
        browserPageOpsAcceptance: 35,
        browserPanelCompilePrewarm: 28,
        browserRasterIoAcceptance: 2,
        browserRecentFileAvailabilityUi: 19,
        browserRecentFilesUi: 15,
        browserScanCleanupLosslessAcceptance: 5,
        browserScanCleanupMrcAcceptance: 14,
        browserScanCleanupUi: 79,
        browserSearchCanonicalParityUi: 6,
        browserStorePortAcceptance: 4,
        compactPageWidths: 4,
        documentAnnotationSaveUi: 13,
        documentAnnotationsUi: 23,
        documentCamera: 5,
        documentDamagedPdfRepairUi: 4,
        documentDetailCoverageUi: 14,
        documentEditingToolsUi: 9,
        documentLargeImageImportUi: 7,
        documentLinkedRecoveryUi: 13,
        documentOcrLargeOutputUi: 16,
        documentOcrPreprocessingUi: 12,
        documentOcrProgressUi: 16,
        documentOptimizeSaveUi: 9,
        documentPhysicalSourceSaveUi: 22,
        documentPrintUi: 26,
        documentReadingViewUi: 75,
        documentRecoveryUi: 19,
        documentRtlSearchUi: 13,
        documentSearchHighlightsUi: 21,
        documentSettingsUi: 17,
        documentSplitTaggedAccessibilityUi: 21,
        documentStartupUi: 13,
        documentTransfersUi: 16,
        pdfRegionSnipUi: 6,
        viewerInvariants: 2,
        workspaceMenuCommandsUi: 14,
        workspacePanesUi: 6,
        yandexWasmRollover: 11,
    }),
);

/** @param {string} file */
function specDurationSeconds(file) {
    return BROWSER_SPEC_DURATION_SECONDS.get(file.slice(browserSpecsDirectory.length + 1, -'.test.ts'.length)) ?? 30;
}

/** @param {string} file */
export function isEsbuildOnlyBrowserSpec(file) {
    return esbuildOnlyBrowserSpecSet.has(file);
}

export function listBrowserSpecs() {
    return globSync(BROWSER_SPECS_PATTERN, { cwd: repoRoot })
        .map((file) => file.split(sep).join('/'))
        .filter((file) => file !== LANDING_BROWSER_ENTRY_TEST && statSync(resolve(repoRoot, file), { throwIfNoEntry: false })?.isFile())
        .sort();
}

export function listEsbuildOnlyBrowserSpecs() {
    return listBrowserSpecs().filter((file) => isEsbuildOnlyBrowserSpec(file));
}

export function listNuxtAppBrowserSpecs() {
    return listBrowserSpecs().filter((file) => !isEsbuildOnlyBrowserSpec(file));
}

/**
 * @param {readonly string[]} specs
 * @param {number} count
 */
function packSpecsIntoShards(specs, count) {
    if (!Number.isInteger(count) || count < 1) {
        throw new Error(`Expected a positive integer shard count, got ${String(count)}`);
    }
    const shards = Array.from({ length: count }, () => ({ seconds: 0, files: /** @type {string[]} */ ([]) }));
    const weighted = specs.map((file) => ({ file, seconds: specDurationSeconds(file) })).sort((a, b) => b.seconds - a.seconds);
    // Assign longest files first, with stable ties from the sorted inventory.
    // Filtering afterwards keeps each file on the same shard for scoped PRs.
    for (const { file, seconds } of weighted) {
        const shard = shards.reduce((lightest, candidate) => (candidate.seconds < lightest.seconds ? candidate : lightest));
        shard.files.push(file);
        shard.seconds += seconds;
    }
    return shards;
}

/**
 * @param {string} mode
 * @returns {'all' | 'esbuild' | 'nuxt'}
 */
function normalizeShardMode(mode) {
    if (mode === 'all' || mode === 'esbuild' || mode === 'nuxt') {
        return mode;
    }
    throw new Error(`Expected a browser integration shard mode of ${BROWSER_SHARD_MODES.join(', ')}, got ${mode}`);
}

/** @param {'all' | 'esbuild' | 'nuxt'} mode */
function defaultShardCountForMode(mode) {
    if (mode === 'esbuild') {
        return defaultEsbuildShardCount;
    }
    if (mode === 'nuxt') {
        return defaultNuxtShardCount;
    }
    return defaultAllShardCount;
}

/**
 * @param {string} specsJson
 * @param {string} shardNumber
 * @param {{mode?: 'all' | 'esbuild' | 'nuxt', shardCount?: number}} [options]
 */
export function selectBrowserShardSpecs(specsJson, shardNumber, options = {}) {
    const mode = normalizeShardMode(options.mode ?? 'all');
    const resolvedShardCount = options.shardCount ?? defaultShardCountForMode(mode);
    const allSpecs = listBrowserSpecs();
    const requested = JSON.parse(specsJson);
    if (!Array.isArray(requested) || requested.some((file) => !allSpecs.includes(file)) || new Set(requested).size !== requested.length) {
        throw new Error('Expected browser_specs to contain unique, existing non-landing spec paths');
    }

    const modeSpecs =
        mode === 'esbuild'
            ? allSpecs.filter((file) => isEsbuildOnlyBrowserSpec(file))
            : mode === 'nuxt'
              ? allSpecs.filter((file) => !isEsbuildOnlyBrowserSpec(file))
              : allSpecs;
    const shards = packSpecsIntoShards(modeSpecs, resolvedShardCount);
    const target = shards[Number(shardNumber) - 1];
    if (!target) {
        throw new Error(`Expected a browser integration shard number from 1 to ${resolvedShardCount}, got ${shardNumber}`);
    }
    return target.files.filter((file) => requested.includes(file));
}

/** @param {readonly string[]} browserSpecs @returns {number[]} */
export function expandBrowserIntegrationShardMatrix(browserSpecs) {
    if (browserSpecs.length === 0) {
        return [];
    }
    const specsJson = JSON.stringify(browserSpecs);
    /** @type {number[]} */
    const shards = [];
    for (let shard = 1; shard <= defaultAllShardCount; shard += 1) {
        if (selectBrowserShardSpecs(specsJson, String(shard)).length > 0) {
            shards.push(shard);
        }
    }
    return shards;
}

/**
 * @typedef {{
 *   id: string,
 *   mode: 'esbuild' | 'nuxt',
 *   shard: number,
 *   shardCount: number,
 *   maxWorkers: number,
 *   needsAppServer: boolean,
 *   needsTessdata: boolean,
 *   needsDjvu: boolean,
 *   estimatedSeconds: number,
 *   files: string[],
 * }} IBrowserIntegrationShardPlan
 */

/**
 * Builds the split browser integration shard plan separating the 13 esbuild-only
 * specs (no Nitro/Nuxt server, no tessdata, no djvulibre-bin) from the Nuxt UI
 * specs (prebuilt Nitro server with per-worker Chromium).
 *
 * @param {readonly string[]} browserSpecs
 * @param {{esbuildShardCount?: number, nuxtShardCount?: number}} [options]
 * @returns {IBrowserIntegrationShardPlan[]}
 */
export function planBrowserIntegrationShards(browserSpecs, options = {}) {
    if (browserSpecs.length === 0) {
        return [];
    }
    const specsJson = JSON.stringify(browserSpecs);
    const esbuildShardCount = options.esbuildShardCount ?? defaultEsbuildShardCount;
    const nuxtShardCount = options.nuxtShardCount ?? defaultNuxtShardCount;
    if (!Number.isInteger(esbuildShardCount) || esbuildShardCount < 1) {
        throw new Error(`Invalid esbuildShardCount "${String(esbuildShardCount)}". Expected a positive integer.`);
    }
    if (!Number.isInteger(nuxtShardCount) || nuxtShardCount < 1) {
        throw new Error(`Invalid nuxtShardCount "${String(nuxtShardCount)}". Expected a positive integer.`);
    }
    /** @type {IBrowserIntegrationShardPlan[]} */
    const plan = [];

    for (let shard = 1; shard <= esbuildShardCount; shard += 1) {
        const files = selectBrowserShardSpecs(specsJson, String(shard), {
            mode: 'esbuild',
            shardCount: esbuildShardCount,
        });
        if (files.length === 0) {
            continue;
        }
        plan.push({
            id: `esbuild-${String(shard)}`,
            mode: 'esbuild',
            shard,
            shardCount: esbuildShardCount,
            maxWorkers: 3,
            needsAppServer: false,
            needsTessdata: files.some((file) => tessdataBrowserSpecSet.has(file)),
            needsDjvu: files.some((file) => djvuBrowserSpecSet.has(file)),
            estimatedSeconds: files.reduce((total, file) => total + specDurationSeconds(file), 0),
            files,
        });
    }

    for (let shard = 1; shard <= nuxtShardCount; shard += 1) {
        const files = selectBrowserShardSpecs(specsJson, String(shard), {
            mode: 'nuxt',
            shardCount: nuxtShardCount,
        });
        if (files.length === 0) {
            continue;
        }
        plan.push({
            id: `nuxt-${String(shard)}`,
            mode: 'nuxt',
            shard,
            shardCount: nuxtShardCount,
            maxWorkers: 2,
            needsAppServer: true,
            needsTessdata: files.some((file) => tessdataBrowserSpecSet.has(file)),
            needsDjvu: files.some((file) => djvuBrowserSpecSet.has(file)),
            estimatedSeconds: files.reduce((total, file) => total + specDurationSeconds(file), 0),
            files,
        });
    }

    return plan;
}
