import {globSync, statSync} from 'node:fs';
import {resolve, sep} from 'node:path';
import {fileURLToPath} from 'node:url';

const browserSpecsDirectory = 'tests/integration/browser';
export const BROWSER_SPECS_PATTERN = `${browserSpecsDirectory}/**/*.test.ts`;
export const LANDING_BROWSER_ENTRY_TEST = `${browserSpecsDirectory}/landingBrowserEntry.test.ts`;
const repoRoot = fileURLToPath(new URL('../../', import.meta.url));
const shardCount = 4;

// Maximum ordinary test-file durations (seconds, rounded up) from CI runs
// 47649960225, 47647716850, 47647242299 and 47646821483. New specs start at 30s.
const durations = new Map(
    Object.entries({
        browserAnnotationSaveAcceptance: 3,
        browserDjvuConversionUi: 85,
        browserDjvuFinalizationAcceptance: 25,
        browserDjvuPngExportAcceptance: 3,
        browserDjvuRasterContentAcceptance: 2,
        browserDocumentCrashRecoveryUi: 19,
        browserDocumentPreservationUi: 31,
        browserDocumentSaveUi: 28,
        browserImageCombineHostAcceptance: 2,
        browserOptimizeAcceptance: 3,
        browserPageOpsAcceptance: 33,
        browserPanelCompilePrewarm: 69,
        browserRasterIoAcceptance: 2,
        browserRecentFilesUi: 27,
        browserScanCleanupLosslessAcceptance: 5,
        browserScanCleanupMrcAcceptance: 2,
        browserScanCleanupUi: 119,
        browserSearchCanonicalParityUi: 18,
        browserStorePortAcceptance: 4,
        documentAnnotationSaveUi: 28,
        documentAnnotationsUi: 49,
        documentDamagedPdfRepairUi: 12,
        documentLargeImageImportUi: 16,
        documentLinkedRecoveryUi: 39,
        documentOcrLargeOutputUi: 27,
        documentOcrPreprocessingUi: 33,
        documentOcrProgressUi: 30,
        documentOptimizeSaveUi: 23,
        documentPhysicalSourceSaveUi: 35,
        documentPrintUi: 33,
        documentReadingViewUi: 65,
        documentRecoveryUi: 43,
        documentRtlSearchUi: 39,
        documentSearchHighlightsUi: 26,
        documentSettingsUi: 56,
        documentStartupUi: 48,
        documentTransfersUi: 37,
        pdfRegionSnipUi: 13,
        viewerInvariants: 2,
        workspaceMenuCommandsUi: 23,
        yandexWasmRollover: 4,
    }),
);

export function listBrowserSpecs() {
    return globSync(BROWSER_SPECS_PATTERN, {cwd: repoRoot})
        .map((file) => file.split(sep).join('/'))
        .filter((file) => file !== LANDING_BROWSER_ENTRY_TEST && statSync(resolve(repoRoot, file), {throwIfNoEntry: false})?.isFile())
        .sort();
}

/** @param {string} specsJson @param {string} shardNumber */
export function selectBrowserShardSpecs(specsJson, shardNumber) {
    const shards = Array.from({length: shardCount}, () => ({seconds: 0, files: /** @type {string[]} */ ([])}));
    const target = shards[Number(shardNumber) - 1];
    if (!target) {
        throw new Error(`Expected a browser integration shard number from 1 to ${shardCount}, got ${shardNumber}`);
    }

    const specs = listBrowserSpecs();
    const requested = JSON.parse(specsJson);
    if (!Array.isArray(requested) || requested.some((file) => !specs.includes(file)) || new Set(requested).size !== requested.length) {
        throw new Error('Expected browser_specs to contain unique, existing non-landing spec paths');
    }

    const weighted = specs
        .map((file) => ({file, seconds: durations.get(file.slice(browserSpecsDirectory.length + 1, -'.test.ts'.length)) ?? 30}))
        .sort((a, b) => b.seconds - a.seconds);
    // Assign longest files first, with stable ties from the sorted inventory.
    // Filtering afterwards keeps each file on the same shard for scoped PRs.
    for (const {file, seconds} of weighted) {
        const shard = shards.reduce((lightest, candidate) => (candidate.seconds < lightest.seconds ? candidate : lightest));
        shard.files.push(file);
        shard.seconds += seconds;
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
    for (let shard = 1; shard <= shardCount; shard += 1) {
        if (selectBrowserShardSpecs(specsJson, String(shard)).length > 0) {
            shards.push(shard);
        }
    }
    return shards;
}
