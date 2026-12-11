#!/usr/bin/env node

import {appendFileSync, readFileSync, statSync} from 'node:fs';
import {execFileSync, spawnSync} from 'node:child_process';
import path from 'node:path';
import process from 'node:process';
import {fileURLToPath} from 'node:url';
import {isDeepStrictEqual} from 'node:util';
import {expandElectronE2ELaneMatrix, listRequiredElectronE2ELanes} from '../electron-e2e-lanes.mjs';
import {
    BROWSER_SPECS_PATTERN,
    expandBrowserIntegrationShardMatrix,
    LANDING_BROWSER_ENTRY_TEST,
    listBrowserSpecs,
} from '../lib/browser-integration-shards.mjs';
import {expandUnitAppShardMatrix} from '../lib/unit-app-shards.mjs';

export {expandBrowserIntegrationShardMatrix, expandUnitAppShardMatrix};

const diffNameOnlyArguments = ['--no-renames', '--name-only', '--diff-filter=ACDMRT', '-z'];

export const ALL_GATED_JOBS = Object.freeze([
    'lint',
    'typecheck',
    'unit_app',
    'unit',
    'build_wasm',
    'rust',
    'scan_cleanup_catastrophe',
    'strict_build',
    'native_pdf_integration',
    'windows_atomic_pdf_replacement',
    'browser_integration',
    'scan_cleanup_oracles',
    'landing',
    'electron_e2e',
]);

const CANONICAL_JOB_ORDER = Object.freeze(['publication_policy', ...ALL_GATED_JOBS]);

// Renderer-only changes keep the desktop and browser gates.
const APP_JOBS = Object.freeze(['build_wasm', 'strict_build', 'electron_e2e', 'browser_integration']);

const PRODUCT_JOBS = Object.freeze([...APP_JOBS, 'native_pdf_integration', 'windows_atomic_pdf_replacement']);

const DESKTOP_PRODUCT_JOBS = Object.freeze([
    'build_wasm',
    'strict_build',
    'electron_e2e',
    'native_pdf_integration',
    'windows_atomic_pdf_replacement',
]);

const STRICT_BUILD_CONSUMERS = Object.freeze(['electron_e2e', 'native_pdf_integration', 'scan_cleanup_oracles']);

const WASM_CONSUMERS = Object.freeze([
    'unit_app',
    'unit',
    'strict_build',
    'browser_integration',
    'native_pdf_integration',
    'windows_atomic_pdf_replacement',
    'scan_cleanup_oracles',
]);

export const REUSABLE_BASELINE_JOBS = Object.freeze(['lint', 'typecheck', 'unit_app', 'unit', 'build_wasm']);
const REUSE_SHA_PATTERN = /^[a-f0-9]{40}$/u;
const REUSE_POSITIVE_INT_PATTERN = /^[1-9][0-9]*$/u;

const DOCS_PATTERNS = Object.freeze(['docs/**', '**/*.md']);

const LANDING_PATTERNS = Object.freeze([
    'landing/**',
    'packages/contracts/**',
    'packages/i18n-core/**',
    'packages/release-selection/**',
    'tests/integration/browser/browserIntegrationChromium.ts',
    LANDING_BROWSER_ENTRY_TEST,
]);

const APP_PATTERNS = Object.freeze(['app/**']);

// Nothing outside the extension imports it; its sources are bundled only by
// scripts/build-browser-extension.mjs, which selects the full gate set.
const CHROME_EXTENSION_PATTERNS = Object.freeze(['packages/chrome-extension/**']);

const PRODUCT_PATTERNS = Object.freeze([
    'packages/**',
    'server/**',
    'public/**',
    'vendor/**',
    'resources/**',
    'build/**',
    'types/**',
    'nuxt.config.ts',
    'tests/fixtures/**',
    'tests/helpers/**',
    'tests/setup*.ts',
    'scripts/evb-mcp-proxy.mjs',
    'scripts/evb-pi-mcp-extension.mjs',
]);

// Electron modules transitively imported by app/, landing/, or tests/integration/browser/.
// Verified by changedAreaClassifier.test.ts against actual static and dynamic imports.
const BROWSER_IMPORTED_ELECTRON_FILES = new Set([
    'electron/features/page-ops/main/readNativePdfCatalog.ts',
    'electron/features/page-ops/main/resolveNativePageOpsPath.ts',
    'electron/features/page-ops/public/nativePageOpsPath.ts',
    'electron/features/search/domPolyfill.ts',
    'electron/features/search/pageText.ts',
    'electron/features/search/pdfjsPageTexts.ts',
    'electron/file-access/assertNoSymlinkPathSegments.ts',
    'electron/file-access/originalPathSaveWitness.ts',
    'electron/file-access/originalPathSnapshot.ts',
    'electron/file-access/readFileChunk.ts',
    'electron/file-access/workingCopyMutationCommitSignal.ts',
    'electron/native-tools/commandCancellationScope.ts',
    'electron/native-tools/desktopWasmWorkerPool.ts',
    'electron/native-tools/pdfPageOpsWorkerClient.ts',
    'electron/native-tools/qpdfWasmWorkerClient.ts',
    'electron/native-tools/resolveNativeResourcesBase.ts',
    'electron/native-tools/resolveNativeToolsBase.ts',
    'electron/pdf/pdfPageCount.ts',
    'electron/pdf/pdfjsSnapshot.ts',
    'electron/platform-ipc/coreContract.ts',
    'electron/resources/hostMemoryPressureMonitor.ts',
    'electron/resources/jobBroker.ts',
    'electron/resources/systemMemoryInfo.ts',
    'electron/runtimeConfig.ts',
    'electron/utils/abort.ts',
    'electron/utils/appTempDir.ts',
    'electron/utils/atomicReplace.ts',
    'electron/utils/boundedPathComponent.ts',
    'electron/utils/captureMainFailure.ts',
    'electron/utils/createLogger.ts',
    'electron/utils/desktopEngineHostClient.ts',
    'electron/utils/desktopEngineHostProtocol.ts',
    'electron/utils/error.ts',
    'electron/utils/fileIdentity.ts',
    'electron/utils/fsyncPath.ts',
    'electron/utils/isNoHardLinkError.ts',
    'electron/utils/managedScratchTemp.ts',
    'electron/utils/nativeTerminationProof.ts',
    'electron/utils/platformArch.ts',
    'electron/utils/processIdentity.ts',
    'electron/utils/workerTask.ts',
]);

// Fuzz crates declare their own [workspace] outside native/Cargo.toml and run only in nightly.
const NATIVE_FUZZ_PATTERNS = Object.freeze(['native/*/fuzz/**']);

const OCR_QUALITY_CORPUS_FIXTURE = 'scripts/fixtures/ocr-quality-corpus.json';

const RUST_WORKSPACE_PATTERNS = Object.freeze(['**/Cargo.*', '**/rust-toolchain*', '**/nextest.toml', '**/.cargo/**']);

const NATIVE_PATTERNS = Object.freeze([
    'native/**',
    ...RUST_WORKSPACE_PATTERNS,
    'packages/contracts/**',
    'public/fonts/annotation/**',
    'public/pdf/standard_fonts/**',
    'tests/fixtures/electron/interop/**',
]);

// Rust tests also embed inputs outside the Cargo dependency graph.
const RUST_EXTERNAL_INPUT_PATTERNS = Object.freeze([
    'packages/contracts/**',
    'public/fonts/annotation/**',
    'public/pdf/standard_fonts/**',
    'tests/fixtures/**',
    'scripts/fixtures/**',
    'scripts/release/assert-packaged-scan-cleanup-fold-clip.mjs',
    'scripts/lib/cli-error.mjs',
    'resources/qpdf/**',
]);

const SCAN_CLEANUP_PATTERNS = Object.freeze([
    'app/modules/scan-cleanup/**',
    'packages/scan-cleanup/**',
    'electron/features/scan-cleanup/**',
    'scripts/scan-cleanup-*',
    'scripts/scanCleanup*.ts',
    'scripts/diagnostics/**',
    'tests/unit/scripts/scanCleanup*.test.ts',
    'tests/unit/electron/scanCleanup*.test.ts',
    'tests/fixtures/release/scan-cleanup-*',
    'tests/fixtures/electron/test-scanned.pdf',
]);

const OXLINT_INVARIANTS_PLUGIN = 'oxlint-plugin-invariants.mjs';

const SCOPED_SCRIPT_UNIT_ONLY_PATTERNS = Object.freeze([
    OXLINT_INVARIANTS_PLUGIN,
    '.coderabbit.yaml',
    '.fallowrc.json',
    '.github/workflows/ci-nightly.yml',
    '.github/workflows/dependency-audit.yml',
    '.github/workflows/cache-cleanup.yml',
    '.github/workflows/process-safety-platform.yml',
    'scripts/release/**',
    'scripts/ci/ci-health.mjs',
    'scripts/ci/eval-history.mjs',
    'scripts/test-ocr-quality-corpus.mjs',
    'scripts/ocrLanguageQualityFixtures.mjs',
    'scripts/ocrQualityMetrics.mjs',
    OCR_QUALITY_CORPUS_FIXTURE,
    'scripts/mutation/**',
    'scripts/deployVercelPrivate.*',
    'scripts/deployYandex.ts',
    'scripts/worktrees-prune.mjs',
    'scripts/devLogs.ts',
    'scripts/checkLocales.ts',
    'scripts/checkProductionDependencyAudit.ts',
    'scripts/checkGithubActionsSyntax.ts',
    'scripts/check-web-deploy-source.*',
    'scripts/check-build-artifacts-hygiene.mjs',
    'scripts/check-dev-environment.mjs',
    'scripts/check-publication-policy.mjs',
    'scripts/lib/added-checks.mjs',
    'scripts/lib/fix-chain.mjs',
    'scripts/lib/local-artifact-policy.mjs',
    'scripts/lib/sha256-file.mjs',
]);

const DESKTOP_WASM_MANIFEST = 'scripts/desktopWasmManifest.mjs';

const BUILD_AND_PACKAGING_PATTERNS = Object.freeze([
    'electron-builder.yml',
    'electron/pdf/**',
    'electron/features/search/pdfjsPageTexts.ts',
    'packages/electron-worker-bundles/**',
    'public/pdf/**',
    'scripts/package-pdfjs.cjs',
    'scripts/release/**',
    'scripts/run-build-strict.mjs',
    'scripts/build-electron.mjs',
    'scripts/check-build-warnings.mjs',
    'scripts/build-warning-allowlist.json',
    'scripts/prune-build-artifacts.mjs',
    'scripts/generateBuildArtifacts.ts',
    'scripts/sync-pdfjs-viewer-css.mjs',
    'scripts/verify-pdfjs-provenance.mjs',
    'scripts/upload-sentry-sourcemaps.mjs',
    'scripts/check-electron-builder-asar-unpack.mjs',
    'scripts/check-electron-install.mjs',
]);

const WASM_ARTIFACT_PATTERNS = Object.freeze(['public/wasm/**', 'resources/wasm/**']);

const SCOPED_SCRIPT_BROWSER_PATTERNS = Object.freeze(['scripts/run-browser-integration.mjs', 'scripts/lib/browser-integration-shards.mjs']);

const SCOPED_SCRIPT_ELECTRON_RUN_PATTERNS = Object.freeze([
    'scripts/electron-run/**',
    'scripts/electronRun.ts',
    'scripts/electron-run-headless.sh',
    'scripts/test-electron-e2e-headless.sh',
]);

const WINDOWS_ATOMIC_WITNESS_TEST_PATTERNS = Object.freeze([
    'tests/unit/electron/atomicReplace.test.ts',
    'tests/unit/electron/atomicReplaceRealFilesystem.test.ts',
    'tests/unit/electron/documentStore.test.ts',
    'tests/unit/electron/utils/nativeChildProcess.test.ts',
    'tests/unit/packages/documentStore.test.ts',
]);

const SCOPED_NIGHTLY_TEST_PATTERNS = Object.freeze(['tests/e2e/electron/nightly/**/*.test.ts']);

// Unit-directory helpers imported by browser or native integration tests.
// Verified by changedAreaClassifier.test.ts against actual imports.
const CROSS_SUITE_UNIT_HELPERS = Object.freeze(['tests/unit/app/platform/browserPlatformTestDoubles.ts']);

// Electron E2E helpers are imported by Electron E2E lanes, browser integration,
// native PDF integration, integration-wasm, and unit tests, never Rust or Landing.
const ELECTRON_E2E_HELPER_PATTERNS = Object.freeze(['tests/e2e/electron/helpers/**']);
const ELECTRON_E2E_GLOBAL_SETUP = 'tests/e2e/electron/globalSetup.ts';

const SCOPED_BROWSER_TEST_PATTERNS = Object.freeze(['tests/integration/browser/**']);

const SHARED_WASM_TEST_FIXTURES = Object.freeze(['tests/integration/stagedWasmFixture.ts', 'tests/integration/pdfPageOpsWasmFixture.ts']);

const WASM_INTEGRATION_INPUT_PATTERNS = Object.freeze([
    'tests/integration/wasm/**',
    ...SHARED_WASM_TEST_FIXTURES,
    'native/**',
    '.cargo/**',
    'rust-toolchain.toml',
    'scripts/*wasm*.mjs',
    'scripts/build-*-wasm*.sh',
    'scripts/native-build-id.mjs',
    'scripts/lib/build-environment.mjs',
    'scripts/lib/lower-wasm-bulk-memory.mjs',
    'packages/node-runtime/**',
    'packages/wasm-runtime/**',
    'packages/djvu-core/**',
    'packages/contracts/**',
    'packages/pdf-core/qpdfCommands.ts',
    'packages/pdf-core/qpdfPositionalFileSystem.ts',
    'electron/native-tools/**',
    'electron/image/**',
    'electron/pdf/**',
    'electron/features/page-ops/**',
    'electron/features/djvu/**',
    'electron/features/image-export/**',
    'app/platform/browser/**/*Wasm*.ts',
    'app/platform/browser-api/**/*Wasm*.ts',
    ...WASM_ARTIFACT_PATTERNS,
    'tests/fixtures/djvu/**',
    'tests/fixtures/electron/latin-ligatures/missale-1835-urbanus.jpg',
    'tests/setup.ts',
]);

const ALL_UNIT_PROJECTS = Object.freeze(['unit-core', 'unit-app', 'unit-electron', 'unit-scripts', 'unit-policy', 'integration-wasm']);

// These test bodies cover PDF contents and independent readers. The Windows
// gate runs its own publication, process and filesystem witnesses.
const REVIEWED_NATIVE_PDF_TESTS = new Set([
    'tests/integration/native/nativeBookmarkContinuation.test.ts',
    'tests/integration/native/ocrTextLayerReaders.test.ts',
]);

// PdfOptimizeDialog is the only production importer. The comparison controls
// are exercised by documentOptimizeSaveUi and save/optimizePdfDialog.
const PRESENTATION_LEAVES = new Map([
    [
        'app/modules/pdf-viewer/components/PdfOptimizePreviewCompare.vue',
        {
            browserSpecs: ['tests/integration/browser/documentOptimizeSaveUi.test.ts'],
            electronLanes: ['e2e-save'],
        },
    ],
]);

/** @typedef {{runId: string, attempt: string, wasmAttempt: string, commit: string}} IReusedBaseline */
/** @typedef {{shard: string, cache_key: string, save_cache: boolean, crates: string[], exclude: string[], targets: 'all' | 'lib-bins' | 'suite', clippy: boolean, workspace_checks: boolean, needs_pdf_tools: boolean}} IRustShard */
/** @typedef {{rustShards: IRustShard[], catastrophe: boolean}} IProvedRust */
/** @typedef {{changed_electron_tests: Record<string, string[]>, changed_browser_tests: string[], burn_in_landing: boolean}} IChangedRealAppTests */
/** @typedef {{rust_crates: string[], rust_catastrophe: boolean}} IRustTestSelection */
/** @typedef {{file: string | null, pattern: string, selected: string}} IFallbackReason */
/** @typedef {IChangedRealAppTests & IRustTestSelection & {browser_specs: string[], docsOnly: boolean, fallback_reasons: IFallbackReason[], lanes: string[], packaged_smoke: boolean, reusedBaseline: IReusedBaseline | null, rust_proved_shards: string[], rust_shards: IRustShard[], selected: string[], verifiedTree: boolean}} IChangedAreaSelection */
/** @typedef {{event?: string, fastGateOnly?: boolean, fileExists?: (file: string) => boolean, hasBurnInChanges?: (file: string) => boolean, lanes?: Array<{directory: string, name: string}>, provedRust?: IProvedRust | null, readCargoWorkspace?: () => ICargoWorkspacePackage[], reusedBaseline?: IReusedBaseline | null, verifiedTree?: boolean}} IClassifyOptions */
/** @typedef {{unit_projects: string[], browser_specs: string[], electron_lanes: string[], needs_wasm: boolean, needs_rust: boolean, needs_desktop_build: boolean, needs_native_integration: boolean, needs_scan_cleanup_oracles: boolean, required_host_gates: {host: string, gates: string[]}[], recommend_linux_host: boolean, fallback_reasons: IFallbackReason[], commands: string[]}} ILocalPrelandPlan */

/** @param {string} filePath @returns {string} */
function normalizePath(filePath) {
    return filePath.split(path.sep).join('/').replace(/^\.\//u, '');
}

/** @param {string} filePath @param {string} pattern @returns {boolean} */
export function matchesChangedAreaPattern(filePath, pattern) {
    const normalizedPath = normalizePath(filePath);
    const normalizedPattern = normalizePath(pattern);
    let expression = '^';
    for (let index = 0; index < normalizedPattern.length; index += 1) {
        const character = normalizedPattern[index] ?? '';
        if (character === '*' && normalizedPattern[index + 1] === '*') {
            if (normalizedPattern[index + 2] === '/') {
                expression += '(?:.*/)?';
                index += 2;
                continue;
            }
            expression += '.*';
            index += 1;
            continue;
        }
        if (character === '*') {
            expression += '[^/]*';
            continue;
        }
        expression += character.replace(/[|\\{}()[\]^$+?.]/gu, '\\$&');
    }
    return new RegExp(`${expression}$`, 'u').test(normalizedPath);
}

/** @param {string} file @param {readonly string[]} patterns @returns {boolean} */
function matchesAny(file, patterns) {
    return patterns.some((pattern) => matchesChangedAreaPattern(file, pattern));
}

/** @param {string} file @returns {boolean} */
function isDocsPath(file) {
    if (matchesAny(file, WASM_ARTIFACT_PATTERNS) || matchesAny(file, RUST_WORKSPACE_PATTERNS)) {
        return false;
    }
    if (matchesAny(file, DOCS_PATTERNS) || matchesChangedAreaPattern(file, '.husky/**')) {
        return true;
    }
    return matchesChangedAreaPattern(file, '.github/workflows/**') && file !== '.github/workflows/ci.yml';
}

/** @param {Set<string>} selected @param {readonly string[]} jobs */
function addJobs(selected, jobs) {
    for (const job of jobs) {
        selected.add(job);
    }
}

/** @param {Set<string>} jobs @returns {string[]} */
function finalizeSelectedJobs(jobs) {
    const selected = new Set(jobs);
    if (STRICT_BUILD_CONSUMERS.some((job) => selected.has(job))) {
        selected.add('strict_build');
    }
    if (WASM_CONSUMERS.some((job) => selected.has(job))) {
        selected.add('build_wasm');
    }
    return CANONICAL_JOB_ORDER.filter((job) => selected.has(job));
}

/** @param {IReusedBaseline | null | undefined} value @returns {value is IReusedBaseline} */
function isValidReusedBaseline(value) {
    return Boolean(
        value &&
        REUSE_POSITIVE_INT_PATTERN.test(value.runId) &&
        REUSE_POSITIVE_INT_PATTERN.test(value.attempt) &&
        REUSE_POSITIVE_INT_PATTERN.test(value.wasmAttempt) &&
        Number(value.wasmAttempt) <= Number(value.attempt) &&
        REUSE_SHA_PATTERN.test(value.commit),
    );
}

/** @param {IChangedAreaSelection} selection @param {IReusedBaseline | null} reusedBaseline @returns {IChangedAreaSelection} */
function applyReusedBaseline(selection, reusedBaseline) {
    if (!reusedBaseline) {
        return selection;
    }
    return {
        ...selection,
        reusedBaseline,
        selected: selection.selected.filter((job) => !REUSABLE_BASELINE_JOBS.includes(job)),
    };
}

/** @param {unknown} values @param {readonly string[]} allowed @returns {values is string[]} */
function isUniqueSubset(values, allowed) {
    return Array.isArray(values) && new Set(values).size === values.length && values.every((value) => allowed.includes(value));
}

const DEDICATED_RUST_SHARD_CRATES = Object.freeze(['evb-scan-cleanup', 'evb-pdf-page-ops']);
const RUST_SHARD_TARGETS = new Set(['all', 'lib-bins', 'suite']);
const VERIFIED_TREE_ALLOWED_JOBS = new Set(['publication_policy', 'build_wasm', 'rust', 'scan_cleanup_catastrophe']);

/** @param {unknown} value */
function isArrayOfNonEmptyStrings(value) {
    return Array.isArray(value) && value.every((entry) => typeof entry === 'string' && entry.length > 0);
}

/** @param {unknown} value @returns {value is IRustShard} */
export function isValidRustShard(value) {
    if (!value || typeof value !== 'object') {
        return false;
    }
    const candidate = /** @type {Record<string, unknown>} */ (value);
    return (
        typeof candidate.shard === 'string' &&
        candidate.shard.length > 0 &&
        typeof candidate.cache_key === 'string' &&
        candidate.cache_key.length > 0 &&
        typeof candidate.save_cache === 'boolean' &&
        isArrayOfNonEmptyStrings(candidate.crates) &&
        isArrayOfNonEmptyStrings(candidate.exclude) &&
        typeof candidate.targets === 'string' &&
        RUST_SHARD_TARGETS.has(candidate.targets) &&
        typeof candidate.clippy === 'boolean' &&
        typeof candidate.workspace_checks === 'boolean' &&
        typeof candidate.needs_pdf_tools === 'boolean'
    );
}

/** @param {unknown} value @returns {IProvedRust} */
function normalizeProvedRust(value) {
    if (!value || typeof value !== 'object') {
        return {rustShards: [], catastrophe: false};
    }
    const candidate = /** @type {Record<string, unknown>} */ (value);
    if (!Array.isArray(candidate.rustShards) || !candidate.rustShards.every(isValidRustShard)) {
        return {rustShards: [], catastrophe: false};
    }
    return {
        rustShards: candidate.rustShards,
        catastrophe: candidate.catastrophe === true,
    };
}

/** @param {string | undefined} raw @returns {IProvedRust | null} */
function parseProvedRustArg(raw) {
    if (!raw) {
        return null;
    }
    try {
        return normalizeProvedRust(JSON.parse(raw));
    } catch {
        return null;
    }
}

/** @param {IRustShard} required @param {IRustShard} proven @returns {boolean} */
function isProvenRustShardMatch(required, proven) {
    return (
        proven.shard === required.shard &&
        proven.targets === required.targets &&
        proven.clippy === required.clippy &&
        proven.needs_pdf_tools === required.needs_pdf_tools &&
        isDeepStrictEqual(proven.crates, required.crates) &&
        isDeepStrictEqual(proven.exclude, required.exclude) &&
        (!required.workspace_checks || proven.workspace_checks === true)
    );
}

/**
 * Splits Rust compilation and test execution into balanced parallel shards
 * while preserving single-crate PR scoping and running workspace-wide checks
 * (`cargo fmt --check`, `cargo-deny`) exactly once.
 * @param {boolean} rustSelected
 * @param {readonly string[]} rustCrates
 * @returns {IRustShard[]}
 */
export function expandRustShardMatrix(rustSelected, rustCrates = []) {
    if (!rustSelected) {
        return [];
    }
    const fullWorkspace = rustCrates.length === 0;
    const includeScanCleanup = fullWorkspace || rustCrates.includes('evb-scan-cleanup');
    const includePdfPageOps = fullWorkspace || rustCrates.includes('evb-pdf-page-ops');
    const otherCrates = fullWorkspace ? [] : rustCrates.filter((crate) => !DEDICATED_RUST_SHARD_CRATES.includes(crate));
    const includeOther = fullWorkspace || otherCrates.length > 0;

    /** @type {IRustShard[]} */
    const shards = [];
    if (includeScanCleanup) {
        shards.push(
            {
                shard: 'scan-cleanup-lib',
                cache_key: 'scan-cleanup',
                save_cache: true,
                crates: ['evb-scan-cleanup'],
                exclude: [],
                targets: 'lib-bins',
                clippy: true,
                workspace_checks: false,
                needs_pdf_tools: false,
            },
            {
                shard: 'scan-cleanup-suite',
                cache_key: 'scan-cleanup',
                save_cache: false,
                crates: ['evb-scan-cleanup'],
                exclude: [],
                targets: 'suite',
                clippy: false,
                workspace_checks: false,
                needs_pdf_tools: false,
            },
        );
    }
    if (includePdfPageOps) {
        shards.push({
            shard: 'pdf-page-ops',
            cache_key: 'pdf-page-ops',
            save_cache: true,
            crates: ['evb-pdf-page-ops'],
            exclude: [],
            targets: 'all',
            clippy: true,
            workspace_checks: false,
            needs_pdf_tools: true,
        });
    }
    if (includeOther) {
        shards.push({
            shard: 'other',
            cache_key: 'other',
            save_cache: true,
            crates: otherCrates,
            exclude: fullWorkspace ? [...DEDICATED_RUST_SHARD_CRATES] : [],
            targets: 'all',
            clippy: true,
            workspace_checks: true,
            needs_pdf_tools: true,
        });
    }
    if (shards.length > 0 && !shards.some((entry) => entry.workspace_checks)) {
        const owner = shards.find((entry) => entry.clippy) ?? shards[0];
        if (owner) {
            owner.workspace_checks = true;
        }
    }
    return shards;
}

const CANONICAL_RUST_SHARD_NAMES = Object.freeze(expandRustShardMatrix(true, []).map((entry) => entry.shard));

/**
 * @param {Set<string>} jobs
 * @param {unknown} lanes
 * @param {unknown} browserSpecs
 * @param {NonNullable<IClassifyOptions['lanes']>} availableLanes
 * @param {unknown} [rustCrates]
 * @param {unknown} [rustShards]
 * @param {unknown} [unitAppShards]
 * @param {unknown} [browserShards]
 * @param {unknown} [rustProvedShards]
 * @param {boolean} [verifiedTree]
 */
function validateRequiredMatrices(
    jobs,
    lanes,
    browserSpecs,
    availableLanes,
    rustCrates = [],
    rustShards = undefined,
    unitAppShards = undefined,
    browserShards = undefined,
    rustProvedShards = [],
    verifiedTree = false,
) {
    const laneNames = Array.isArray(lanes) ? [...new Set(lanes.map((entry) => entry?.lane))] : [];
    if (
        !isUniqueSubset(
            laneNames,
            availableLanes.map(({name}) => name),
        ) ||
        !isDeepStrictEqual(lanes, expandElectronE2ELaneMatrix(laneNames)) ||
        Boolean(laneNames.length) !== jobs.has('electron_e2e')
    ) {
        throw new Error('Invalid electron_e2e selection matrix');
    }
    if (
        !Array.isArray(browserSpecs) ||
        !isUniqueSubset(browserSpecs, listBrowserSpecs()) ||
        Boolean(browserSpecs.length) !== jobs.has('browser_integration')
    ) {
        throw new Error('Invalid browser_integration selection matrix');
    }
    if (browserShards !== undefined) {
        if (!isDeepStrictEqual(browserShards, expandBrowserIntegrationShardMatrix(browserSpecs))) {
            throw new Error('Invalid browser_integration shard matrix');
        }
    }
    if (rustShards !== undefined) {
        if (!isUniqueSubset(rustProvedShards, CANONICAL_RUST_SHARD_NAMES)) {
            throw new Error('Invalid rust selection matrix');
        }
        if (verifiedTree) {
            if (!Array.isArray(rustCrates) || rustCrates.length > 0 || !Array.isArray(rustShards)) {
                throw new Error('Invalid rust selection matrix');
            }
            const provedSet = new Set(rustProvedShards);
            const expectedRustShards =
                rustProvedShards.length > 0
                    ? expandRustShardMatrix(true, []).filter((entry) => !provedSet.has(entry.shard))
                    : expandRustShardMatrix(jobs.has('rust'), []);
            if (Boolean(expectedRustShards.length) !== jobs.has('rust') || !isDeepStrictEqual(rustShards, expectedRustShards)) {
                throw new Error('Invalid rust selection matrix');
            }
        } else if (
            !Array.isArray(rustCrates) ||
            !rustCrates.every((crate) => typeof crate === 'string' && crate.length > 0) ||
            rustProvedShards.length > 0 ||
            !isDeepStrictEqual(rustShards, expandRustShardMatrix(jobs.has('rust'), rustCrates))
        ) {
            throw new Error('Invalid rust selection matrix');
        }
    }
    if (unitAppShards !== undefined) {
        if (!isDeepStrictEqual(unitAppShards, expandUnitAppShardMatrix(jobs.has('unit_app')))) {
            throw new Error('Invalid unit_app selection matrix');
        }
    }
}

/**
 * @param {Record<string, {result?: string, outputs?: Record<string, string>}>} needs
 * @param {string} event
 */
function requireWorkflowGates(needs, event) {
    if (needs.changed_areas?.result !== 'success') {
        throw new Error(`changed_areas: ${needs.changed_areas?.result ?? 'missing'}`);
    }
    const outputs = needs.changed_areas.outputs ?? {};
    const selected = JSON.parse(outputs.selected ?? 'null');
    const verifiedTree = JSON.parse(outputs.verified_tree ?? 'null');
    const docsOnly = JSON.parse(outputs.docs_only ?? 'null');
    if (!isUniqueSubset(selected, CANONICAL_JOB_ORDER) || typeof verifiedTree !== 'boolean' || typeof docsOnly !== 'boolean') {
        throw new Error('Invalid changed-area job selection');
    }
    /** @type {Set<string>} */
    const jobs = new Set(selected);
    const publicationRequired = event === 'push' || event === 'pull_request';
    const reusedRunId = outputs.reused_baseline_run_id ?? '';
    const reusedAttempt = outputs.reused_baseline_attempt ?? '';
    const reusedWasmAttempt = outputs.reused_baseline_wasm_attempt ?? '';
    const reusedCommit = outputs.reused_baseline_commit ?? '';
    const hasAnyReuseOutput = Boolean(reusedRunId || reusedAttempt || reusedWasmAttempt || reusedCommit);
    const hasValidReuse =
        REUSE_POSITIVE_INT_PATTERN.test(reusedRunId) &&
        REUSE_POSITIVE_INT_PATTERN.test(reusedAttempt) &&
        REUSE_POSITIVE_INT_PATTERN.test(reusedWasmAttempt) &&
        Number(reusedWasmAttempt) <= Number(reusedAttempt) &&
        REUSE_SHA_PATTERN.test(reusedCommit);
    if (hasAnyReuseOutput && (!hasValidReuse || event !== 'pull_request' || verifiedTree || docsOnly)) {
        throw new Error('Incomplete changed-area job selection');
    }
    const reusedBaseline = hasValidReuse && event === 'pull_request' && !verifiedTree && !docsOnly;
    const coreJobs = verifiedTree ? ['build_wasm'] : docsOnly ? ['lint'] : reusedBaseline ? [] : ['lint', 'typecheck', 'unit_app', 'unit'];
    const catastropheRequired = jobs.has('rust') && outputs.rust_catastrophe !== 'false';
    const verifiedTreeCatastropheValid =
        !verifiedTree ||
        ((outputs.rust_catastrophe === 'true' || outputs.rust_catastrophe === 'false') &&
            jobs.has('scan_cleanup_catastrophe') === (outputs.rust_catastrophe === 'true'));
    const expectedClosureSize = reusedBaseline
        ? finalizeSelectedJobs(new Set([...jobs, 'build_wasm'])).filter((job) => job !== 'build_wasm').length
        : finalizeSelectedJobs(jobs).length;
    if (
        jobs.has('publication_policy') !== publicationRequired ||
        (!verifiedTree && jobs.has('scan_cleanup_catastrophe') !== catastropheRequired) ||
        !verifiedTreeCatastropheValid ||
        coreJobs.some((job) => !jobs.has(job)) ||
        (reusedBaseline && REUSABLE_BASELINE_JOBS.some((job) => jobs.has(job))) ||
        expectedClosureSize !== jobs.size ||
        (verifiedTree && (docsOnly || event !== 'push' || [...jobs].some((job) => !VERIFIED_TREE_ALLOWED_JOBS.has(job)))) ||
        (docsOnly && jobs.size !== 1 + Number(publicationRequired)) ||
        (event === 'workflow_dispatch' && jobs.size !== ALL_GATED_JOBS.length)
    ) {
        throw new Error('Incomplete changed-area job selection');
    }

    validateRequiredMatrices(
        jobs,
        JSON.parse(outputs.lanes ?? 'null'),
        JSON.parse(outputs.browser_specs ?? 'null'),
        listRequiredElectronE2ELanes(),
        JSON.parse(outputs.rust_crates ?? '[]'),
        JSON.parse(outputs.rust_shards ?? 'null'),
        JSON.parse(outputs.unit_app_shards ?? 'null'),
        JSON.parse(outputs.browser_shards ?? 'null'),
        JSON.parse(outputs.rust_proved_shards ?? 'null'),
        verifiedTree,
    );

    const rejected = CANONICAL_JOB_ORDER.flatMap((job) => {
        const result = needs[job]?.result ?? 'missing';
        return result === 'success' || (result === 'skipped' && !jobs.has(job)) ? [] : [`${job}: ${result}`];
    });
    if (rejected.length > 0) {
        throw new Error(`Required CI gates did not pass:\n${rejected.join('\n')}`);
    }
}

/** @type {IRustTestSelection} An empty crate list selects the entire workspace. */
const fullRustTests = {rust_crates: [], rust_catastrophe: true};

/** @typedef {{name: string, manifest_path: string, dependencies: {path?: string | null}[]}} ICargoWorkspacePackage */

/** @returns {ICargoWorkspacePackage[]} */
function readCargoWorkspace() {
    const metadata = execFileSync(
        'cargo',
        ['metadata', '--manifest-path', 'native/Cargo.toml', '--locked', '--offline', '--no-deps', '--format-version', '1'],
        {encoding: 'utf8'},
    );
    return JSON.parse(metadata).packages;
}

/** @param {string[]} files @param {() => ICargoWorkspacePackage[]} loadWorkspace @returns {IRustTestSelection} */
function selectRustTests(files, loadWorkspace) {
    const rustRelevantFiles = files.filter((file) => !matchesAny(file, NATIVE_FUZZ_PATTERNS) && file !== OCR_QUALITY_CORPUS_FIXTURE);
    if (rustRelevantFiles.some((file) => matchesAny(file, [...RUST_WORKSPACE_PATTERNS, ...RUST_EXTERNAL_INPUT_PATTERNS]))) {
        return fullRustTests;
    }

    // A non-source change may affect another crate through an embedded fixture.
    const nativeFiles = rustRelevantFiles.filter((file) => file.startsWith('native/') && !isDocsPath(file));
    if (nativeFiles.length === 0 || nativeFiles.some((file) => !file.endsWith('.rs'))) {
        return fullRustTests;
    }

    /** @type {ICargoWorkspacePackage[]} */
    let packages;
    try {
        packages = loadWorkspace();
    } catch {
        process.stderr.write('Cannot read Cargo workspace metadata. Selecting the full Rust suite.\n');
        return fullRustTests;
    }

    const dependencyPaths = new Set(packages.flatMap(({dependencies}) => dependencies.map((dependency) => dependency.path)));
    const members = new Map(
        packages.map((member) => [normalizePath(path.relative(process.cwd(), path.dirname(member.manifest_path))), member]),
    );
    const crates = new Set();
    for (const file of nativeFiles) {
        const member = members.get(file.split('/').slice(0, 2).join('/'));
        if (!member || dependencyPaths.has(path.dirname(member.manifest_path))) {
            return fullRustTests;
        }
        crates.add(member.name);
    }

    return {rust_crates: [...crates].sort(), rust_catastrophe: crates.has('evb-scan-cleanup')};
}

/** @param {string[] | null} files @param {IClassifyOptions} [options] @returns {IChangedAreaSelection} */
export function classifyChangedFiles(files, options = {}) {
    const event = options.event ?? '';
    const includePublicationPolicy = event === 'pull_request' || event === 'push';
    const normalizedFiles = files?.map(normalizePath).filter(Boolean);
    const docsOnly =
        event !== 'workflow_dispatch' &&
        options.verifiedTree !== true &&
        Boolean(normalizedFiles?.length && normalizedFiles.every((file) => matchesAny(file, DOCS_PATTERNS) && isDocsPath(file)));
    /** @type {IChangedRealAppTests} */
    const changedTests = {changed_electron_tests: {}, changed_browser_tests: [], burn_in_landing: false};
    if (docsOnly || (event === 'pull_request' && options.fastGateOnly === true)) {
        const selected = new Set(['lint']);
        if (includePublicationPolicy) {
            selected.add('publication_policy');
        }
        if (!docsOnly) {
            addJobs(selected, ['typecheck', 'unit_app', 'unit']);
        }
        return {
            ...changedTests,
            ...fullRustTests,
            rust_proved_shards: [],
            rust_shards: [],
            browser_specs: [],
            docsOnly,
            fallback_reasons: [],
            lanes: [],
            packaged_smoke: false,
            reusedBaseline: null,
            selected: finalizeSelectedJobs(selected),
            verifiedTree: false,
        };
    }

    const availableLanes = options.lanes ?? listRequiredElectronE2ELanes();
    const allLaneNames = availableLanes.map((lane) => lane.name).sort();

    if (event === 'workflow_dispatch') {
        return {
            ...changedTests,
            ...fullRustTests,
            rust_proved_shards: [],
            rust_shards: expandRustShardMatrix(true, []),
            browser_specs: listBrowserSpecs(),
            docsOnly,
            fallback_reasons: [],
            lanes: allLaneNames,
            packaged_smoke: false,
            reusedBaseline: null,
            selected: [...ALL_GATED_JOBS],
            verifiedTree: false,
        };
    }

    if (options.verifiedTree === true) {
        const selected = new Set(['build_wasm']);
        if (includePublicationPolicy) {
            selected.add('publication_policy');
        }
        /** @type {IRustShard[]} */
        let rustShards = [];
        /** @type {string[]} */
        let rustProvedShards = [];
        let rustCatastrophe = false;
        // A passing PR can have scoped Rust tests. On a verified tree, run only
        // the Rust shards (and catastrophe oracle) not identically proved by the
        // PR run, and always run the full matrix when workspace or dependency
        // files changed so main's Rust dependency caches stay warm.
        if (classifyChangedFiles(files, {lanes: availableLanes}).selected.includes('rust')) {
            const required = expandRustShardMatrix(true, []);
            const reuseAllowed =
                Array.isArray(normalizedFiles) && !normalizedFiles.some((file) => matchesAny(file, RUST_WORKSPACE_PATTERNS));
            const proof = reuseAllowed ? normalizeProvedRust(options.provedRust) : {rustShards: [], catastrophe: false};
            /** @type {IRustShard[]} */
            const remaining = [];
            /** @type {string[]} */
            const provedShardNames = [];
            for (const shard of required) {
                if (proof.rustShards.some((proven) => isProvenRustShardMatch(shard, proven))) {
                    provedShardNames.push(shard.shard);
                } else {
                    remaining.push(shard);
                }
            }
            rustShards = remaining;
            rustProvedShards = provedShardNames;
            if (remaining.length > 0) {
                selected.add('rust');
            }
            rustCatastrophe = !(reuseAllowed && proof.catastrophe === true);
            if (rustCatastrophe) {
                selected.add('scan_cleanup_catastrophe');
            }
        }
        return {
            ...changedTests,
            rust_crates: [],
            rust_proved_shards: rustProvedShards,
            rust_shards: rustShards,
            rust_catastrophe: rustCatastrophe,
            browser_specs: [],
            docsOnly,
            fallback_reasons: [],
            lanes: [],
            packaged_smoke: false,
            reusedBaseline: null,
            selected: finalizeSelectedJobs(selected),
            verifiedTree: true,
        };
    }

    const activeReusedBaseline =
        event === 'pull_request' && options.fastGateOnly !== true && !docsOnly && isValidReusedBaseline(options.reusedBaseline)
            ? options.reusedBaseline
            : null;

    const packagedSmoke =
        event === 'pull_request' &&
        (normalizedFiles?.some(
            (file) => !isDocsPath(file) && (file === DESKTOP_WASM_MANIFEST || matchesAny(file, BUILD_AND_PACKAGING_PATTERNS)),
        ) ??
            true);

    /** @type {IFallbackReason[]} */
    const fallbackReasons = [];
    /** @param {string | null} file @param {string} pattern @param {string} selectedLabel */
    const recordFallback = (file, pattern, selectedLabel) => {
        fallbackReasons.push({file, pattern, selected: selectedLabel});
    };

    /** @param {string | null} [file] @param {string} [pattern] @returns {IChangedAreaSelection} */
    const selectAll = (file = null, pattern = 'unclassified_fallback') => {
        const selected = new Set(ALL_GATED_JOBS);
        if (includePublicationPolicy) {
            selected.add('publication_policy');
        }
        return applyReusedBaseline(
            {
                ...changedTests,
                ...fullRustTests,
                rust_proved_shards: [],
                rust_shards: expandRustShardMatrix(true, []),
                browser_specs: listBrowserSpecs(),
                docsOnly,
                fallback_reasons: [...fallbackReasons, {file, pattern, selected: 'all_gated_jobs'}],
                lanes: allLaneNames,
                packaged_smoke: packagedSmoke,
                reusedBaseline: null,
                selected: finalizeSelectedJobs(selected),
                verifiedTree: false,
            },
            activeReusedBaseline,
        );
    };

    if (!normalizedFiles) {
        return selectAll(null, 'null_file_list');
    }

    const testsOnly = normalizedFiles.every((file) => isDocsPath(file) || (file.startsWith('tests/') && file.endsWith('.test.ts')));
    const fileExists = options.fileExists ?? ((file) => statSync(file, {throwIfNoEntry: false})?.isFile() ?? false);
    // The job classifier keeps deletions. Burn-in runs surviving tests with added or changed code.
    if (event === 'pull_request') {
        changedTests.burn_in_landing = normalizedFiles.some((file) => !isDocsPath(file) && matchesAny(file, LANDING_PATTERNS));
        const hasBurnInChanges = options.hasBurnInChanges ?? (() => true);
        for (const file of [...new Set(normalizedFiles)].sort()) {
            if (file.endsWith('.e2e.test.ts') && !file.startsWith('tests/e2e/electron/nightly/')) {
                const lane = availableLanes.find(({directory}) => path.posix.dirname(file) === directory);
                if (lane && fileExists(file) && hasBurnInChanges(file)) {
                    (changedTests.changed_electron_tests[lane.name] ??= []).push(file);
                }
            }
            if (
                file.startsWith('tests/integration/browser/') &&
                file.endsWith('.test.ts') &&
                file !== LANDING_BROWSER_ENTRY_TEST &&
                fileExists(file) &&
                hasBurnInChanges(file)
            ) {
                changedTests.changed_browser_tests.push(file);
            }
        }
    }

    const selected = new Set(['lint', 'typecheck', 'unit_app', 'unit']);
    if (includePublicationPolicy) {
        selected.add('publication_policy');
    }
    /** @type {Set<string>} */
    const selectedLanes = new Set();
    /** @type {Set<string>} */
    const selectedBrowserSpecs = new Set();
    let allBrowserSpecsRequired = false;
    const selectAllRealAppTests = () => {
        allBrowserSpecsRequired = true;
        for (const lane of allLaneNames) {
            selectedLanes.add(lane);
        }
    };

    for (const file of normalizedFiles) {
        if (isDocsPath(file)) {
            continue;
        }

        // Checked before the generic `packages/**` product pattern so an
        // extension-only edit runs lint and unit tests alone.
        if (matchesAny(file, CHROME_EXTENSION_PATTERNS)) {
            continue;
        }

        // Checked before NATIVE_PATTERNS and RUST_WORKSPACE_PATTERNS (`**/Cargo.*`)
        // so standalone nightly fuzz crates stay on the baseline.
        if (matchesAny(file, NATIVE_FUZZ_PATTERNS)) {
            continue;
        }

        let matched = false;

        if (matchesAny(file, LANDING_PATTERNS)) {
            selected.add('landing');
            matched = true;
        }

        const presentation = PRESENTATION_LEAVES.get(file);
        if (presentation) {
            if (
                presentation.electronLanes.some((lane) => !allLaneNames.includes(lane)) ||
                presentation.browserSpecs.some((spec) => !fileExists(spec))
            ) {
                return selectAll(file, 'presentation_leaf_missing_target');
            }
            addJobs(selected, APP_JOBS);
            for (const lane of presentation.electronLanes) {
                selectedLanes.add(lane);
            }
            for (const spec of presentation.browserSpecs) {
                selectedBrowserSpecs.add(spec);
            }
            continue;
        }

        if (matchesAny(file, APP_PATTERNS)) {
            addJobs(selected, APP_JOBS);
            selectAllRealAppTests();
            recordFallback(file, 'APP_PATTERNS', 'all_real_app_tests');
            matched = true;
        }

        if (matchesChangedAreaPattern(file, 'electron/**')) {
            if (BROWSER_IMPORTED_ELECTRON_FILES.has(file)) {
                addJobs(selected, PRODUCT_JOBS);
                selectAllRealAppTests();
                recordFallback(file, 'BROWSER_IMPORTED_ELECTRON_FILES', 'all_real_app_tests');
            } else {
                addJobs(selected, DESKTOP_PRODUCT_JOBS);
                for (const lane of allLaneNames) {
                    selectedLanes.add(lane);
                }
                recordFallback(file, 'DESKTOP_ELECTRON_PATTERNS', 'all_electron_lanes');
            }
            matched = true;
        }

        if (matchesAny(file, [...PRODUCT_PATTERNS, ...BUILD_AND_PACKAGING_PATTERNS])) {
            addJobs(selected, PRODUCT_JOBS);
            selectAllRealAppTests();
            recordFallback(
                file,
                matchesAny(file, PRODUCT_PATTERNS) ? 'PRODUCT_PATTERNS' : 'BUILD_AND_PACKAGING_PATTERNS',
                'all_real_app_tests',
            );
            matched = true;
        }

        if (file === DESKTOP_WASM_MANIFEST) {
            if (!allLaneNames.includes('e2e-smoke')) {
                return selectAll(file, 'desktop_wasm_manifest_missing_smoke_lane');
            }
            addJobs(selected, ['electron_e2e', 'native_pdf_integration', 'windows_atomic_pdf_replacement']);
            selectedLanes.add('e2e-smoke');
            matched = true;
        }

        if (matchesAny(file, NATIVE_PATTERNS)) {
            addJobs(selected, ['rust', ...PRODUCT_JOBS, 'scan_cleanup_oracles']);
            selectAllRealAppTests();
            recordFallback(file, 'NATIVE_PATTERNS', 'all_real_app_tests');
            matched = true;
        }

        if (matchesAny(file, [...SCAN_CLEANUP_PATTERNS, ...WASM_ARTIFACT_PATTERNS])) {
            selected.add('scan_cleanup_oracles');
            matched = true;
        }

        if (matchesAny(file, SCOPED_SCRIPT_UNIT_ONLY_PATTERNS)) {
            matched = true;
        }

        if (matchesAny(file, SCOPED_SCRIPT_BROWSER_PATTERNS)) {
            addJobs(selected, ['browser_integration', 'landing']);
            allBrowserSpecsRequired = true;
            matched = true;
        }

        if (matchesAny(file, SCOPED_SCRIPT_ELECTRON_RUN_PATTERNS)) {
            addJobs(selected, ['strict_build', 'electron_e2e', 'browser_integration', 'landing']);
            selectAllRealAppTests();
            recordFallback(file, 'SCOPED_SCRIPT_ELECTRON_RUN_PATTERNS', 'all_real_app_tests');
            matched = true;
        }

        if (matchesAny(file, SCOPED_NIGHTLY_TEST_PATTERNS)) {
            matched = true;
        }

        if (matchesChangedAreaPattern(file, 'tests/unit/**')) {
            if (matchesAny(file, CROSS_SUITE_UNIT_HELPERS)) {
                addJobs(selected, ['strict_build', 'browser_integration', 'native_pdf_integration']);
                allBrowserSpecsRequired = true;
            }
            matched = true;
        }

        if (matchesChangedAreaPattern(file, 'tests/integration/wasm/**')) {
            // The baseline unit job runs integration-wasm and pulls build_wasm in its dependency closure.
            matched = true;
        }

        if (matchesAny(file, WINDOWS_ATOMIC_WITNESS_TEST_PATTERNS)) {
            addJobs(selected, ['build_wasm', 'windows_atomic_pdf_replacement']);
            matched = true;
        }

        if (file !== LANDING_BROWSER_ENTRY_TEST && matchesAny(file, SCOPED_BROWSER_TEST_PATTERNS)) {
            selected.add('browser_integration');
            if (matchesChangedAreaPattern(file, BROWSER_SPECS_PATTERN) && fileExists(file)) {
                selectedBrowserSpecs.add(file);
            } else {
                allBrowserSpecsRequired = true;
            }
            matched = true;
        }

        if (matchesChangedAreaPattern(file, 'tests/integration/native/**')) {
            selected.add('native_pdf_integration');
            if (!testsOnly || !REVIEWED_NATIVE_PDF_TESTS.has(file)) {
                selected.add('windows_atomic_pdf_replacement');
            }
            matched = true;
        }

        if (matchesAny(file, ELECTRON_E2E_HELPER_PATTERNS)) {
            addJobs(selected, ['strict_build', 'electron_e2e', 'browser_integration', 'native_pdf_integration']);
            selectAllRealAppTests();
            recordFallback(file, 'ELECTRON_E2E_HELPER_PATTERNS', 'all_real_app_tests');
            matched = true;
        }

        if (file === ELECTRON_E2E_GLOBAL_SETUP) {
            addJobs(selected, ['strict_build', 'electron_e2e']);
            for (const lane of allLaneNames) {
                selectedLanes.add(lane);
            }
            recordFallback(file, 'ELECTRON_E2E_GLOBAL_SETUP', 'all_electron_lanes');
            matched = true;
        }

        const matchedLane = availableLanes.find((lane) => matchesChangedAreaPattern(file, `${lane.directory}/**`));
        if (matchedLane) {
            addJobs(selected, ['strict_build', 'electron_e2e']);
            selectedLanes.add(matchedLane.name);
            matched = true;
        }

        if (!matched) {
            return selectAll(file, 'unmatched_path');
        }
    }

    const rustTests =
        event === 'pull_request' && selected.has('rust')
            ? selectRustTests(normalizedFiles, options.readCargoWorkspace ?? readCargoWorkspace)
            : fullRustTests;
    if (selected.has('rust') && rustTests.rust_catastrophe) {
        selected.add('scan_cleanup_catastrophe');
    }
    const finalSelected = finalizeSelectedJobs(selected);
    return applyReusedBaseline(
        {
            ...changedTests,
            ...rustTests,
            rust_proved_shards: [],
            rust_shards: expandRustShardMatrix(finalSelected.includes('rust'), rustTests.rust_crates),
            browser_specs:
                allBrowserSpecsRequired || (event !== 'pull_request' && selected.has('browser_integration'))
                    ? listBrowserSpecs()
                    : [...selectedBrowserSpecs].sort(),
            docsOnly,
            fallback_reasons: fallbackReasons,
            lanes: [...selectedLanes].sort(),
            packaged_smoke: packagedSmoke,
            reusedBaseline: null,
            selected: finalSelected,
            verifiedTree: false,
        },
        activeReusedBaseline,
    );
}

/** @param {string[] | null} files @param {IClassifyOptions} [options] @returns {ILocalPrelandPlan} */
export function selectLocalPrelandChecks(files, options = {}) {
    const lanes = options.lanes ?? listRequiredElectronE2ELanes();
    const ciSelection = classifyChangedFiles(files, {...options, lanes, event: 'pull_request', fastGateOnly: false, verifiedTree: false});
    const jobs = new Set(ciSelection.selected);
    const sortedBrowserSpecs = ciSelection.browser_specs;
    const sortedElectronLanes = ciSelection.lanes;
    const needsRust = jobs.has('rust');
    const needsNativeIntegration = jobs.has('native_pdf_integration');
    const needsScanCleanupOracles = jobs.has('scan_cleanup_oracles');
    const needsDesktopBuild = jobs.has('strict_build');
    const normalizedFiles = files?.map(normalizePath).filter((file) => Boolean(file) && !isDocsPath(file)) ?? [];

    /** @type {Set<string>} */
    const unitProjects = new Set();
    const ELECTRON_BUNDLE_STATIC_INTEGRITY_TEST = 'tests/unit/electron/bundleIntegrity.test.ts';
    let needsElectronBundleStaticIntegrity = false;
    for (const file of normalizedFiles) {
        if (file === ELECTRON_BUNDLE_STATIC_INTEGRITY_TEST) {
            needsElectronBundleStaticIntegrity = true;
            continue;
        }
        if (matchesAny(file, NATIVE_FUZZ_PATTERNS)) {
            continue;
        }
        if (
            matchesAny(file, [
                'packages/**',
                'server/**',
                'types/**',
                'tests/unit/contracts/**',
                'tests/unit/helpers/**',
                'tests/unit/i18n/**',
                'tests/unit/packages/**',
                'tests/unit/pdf/**',
                'tests/unit/pdf-core/**',
                'tests/unit/pdf-viewer/**',
                'tests/unit/server/**',
            ])
        ) {
            unitProjects.add('unit-core');
        }
        if (matchesAny(file, ['app/**', 'landing/**', 'nuxt.config.ts', 'tests/unit/app/**', ...ELECTRON_E2E_HELPER_PATTERNS])) {
            unitProjects.add('unit-app');
        }
        if (
            matchesAny(file, [
                'electron/**',
                'server/**',
                'native/**',
                'packages/node-runtime/**',
                'packages/document-store/**',
                DESKTOP_WASM_MANIFEST,
                'tests/unit/e2e/**',
                'tests/unit/electron/**',
                ...ELECTRON_E2E_HELPER_PATTERNS,
            ])
        ) {
            unitProjects.add('unit-electron');
        }
        if (
            matchesAny(file, ['scripts/**', '.github/**', 'vitest*.ts', OXLINT_INVARIANTS_PLUGIN]) ||
            (matchesChangedAreaPattern(file, 'tests/unit/scripts/**') &&
                !matchesChangedAreaPattern(file, 'tests/unit/scripts/*Policy.test.ts'))
        ) {
            unitProjects.add('unit-scripts');
        }
        if (
            matchesAny(file, [
                'packages/i18n*/**',
                'scripts/check*',
                'scripts/lib/**',
                'oxlint*',
                '.oxlintrc.json',
                'stylelint*',
                '.dependency-cruiser.cjs',
                'package.json',
                'tests/unit/scripts/*Policy.test.ts',
            ])
        ) {
            unitProjects.add('unit-policy');
        }
        if (matchesAny(file, WASM_INTEGRATION_INPUT_PATTERNS)) {
            unitProjects.add('integration-wasm');
        }
    }
    if (needsNativeIntegration || needsScanCleanupOracles || needsRust || jobs.has('windows_atomic_pdf_replacement')) {
        unitProjects.add('integration-wasm');
    }
    if (ALL_GATED_JOBS.every((job) => jobs.has(job))) {
        for (const project of ALL_UNIT_PROJECTS) {
            unitProjects.add(project);
        }
    }

    const sortedUnitProjects = ALL_UNIT_PROJECTS.filter((project) => unitProjects.has(project));
    const needsWasm =
        needsDesktopBuild ||
        jobs.has('browser_integration') ||
        jobs.has('landing') ||
        jobs.has('windows_atomic_pdf_replacement') ||
        sortedUnitProjects.some((project) => project !== 'unit-policy' && project !== 'unit-scripts');
    const shouldRecommendLinuxHost = jobs.has('browser_integration') || jobs.has('electron_e2e') || needsDesktopBuild || needsRust;

    /** @type {{host: string, gates: string[]}[]} */
    const requiredHostGates = [];
    if (jobs.has('windows_atomic_pdf_replacement')) {
        requiredHostGates.push({host: 'windows', gates: ['windows_atomic_pdf_replacement']});
    }
    const allRequiredElectronLanes = jobs.has('electron_e2e') && sortedElectronLanes.length === lanes.length;
    if (allRequiredElectronLanes) {
        requiredHostGates.push({host: 'macos', gates: ['e2e-smoke', 'e2e-large-pdf', 'e2e-visible-window', 'e2e-exact-pdf']});
    } else {
        const macOsNightlyLanes = ['large-pdf', 'visible-window', 'exact-pdf'].filter((lane) =>
            normalizedFiles.some((file) => file.startsWith(`tests/e2e/electron/nightly/${lane}/`)),
        );
        if (macOsNightlyLanes.length > 0) {
            requiredHostGates.push({host: 'macos', gates: macOsNightlyLanes.map((lane) => `e2e-${lane}`)});
        }
    }
    if (allRequiredElectronLanes || normalizedFiles.some((file) => file.startsWith('tests/e2e/electron/nightly/search/'))) {
        requiredHostGates.push({host: 'linux', gates: ['e2e-search']});
    }

    validateRequiredMatrices(jobs, expandElectronE2ELaneMatrix(sortedElectronLanes), sortedBrowserSpecs, lanes);

    /** @type {string[]} */
    const commands = [];
    if (normalizedFiles.length > 0 || files === null) {
        commands.push('pnpm run lint && pnpm run typecheck');
    }
    if (sortedUnitProjects.length > 0) {
        const projectFlags = sortedUnitProjects.map((project) => `--project ${project}`).join(' ');
        const preparation = [];
        if (needsWasm) {
            preparation.push('node scripts/ensure-wasm-artifacts.mjs');
        }
        if (unitProjects.has('integration-wasm')) {
            preparation.push('node scripts/build-scan-primitives-simd-oracle.mjs');
        }
        if (unitProjects.has('unit-electron')) {
            preparation.push('pnpm run build:electron');
        }
        commands.push([...preparation, `pnpm exec vitest run ${projectFlags}`].join(' && '));
    }
    if (needsElectronBundleStaticIntegrity) {
        commands.push('pnpm run test:electron-bundle-static-integrity');
    }
    if (needsRust) {
        commands.push('pnpm run lint:rust && pnpm run test:rust');
    }
    if (needsDesktopBuild) {
        commands.push('pnpm run build:desktop');
    }
    if (needsNativeIntegration) {
        commands.push('pnpm exec vitest run --project native-integration');
    }
    if (needsScanCleanupOracles) {
        commands.push('pnpm run test:scan-cleanup:affected-oracles');
    }
    if (jobs.has('landing')) {
        commands.push(
            'pnpm --dir landing run typecheck && pnpm --dir landing run build',
            `EVB_BROWSER_INTEGRATION_SKIP_APP_SERVER=1 pnpm exec vitest run --project browser-integration ${LANDING_BROWSER_ENTRY_TEST}`,
        );
    }
    if (sortedBrowserSpecs.length > 0) {
        const specArgs = sortedBrowserSpecs.map((spec) => `'${spec.replaceAll("'", "'\\''")}'`).join(' ');
        commands.push(`node scripts/ensure-wasm-artifacts.mjs --browser-only && node scripts/run-browser-integration.mjs ${specArgs}`);
    }
    for (const laneName of sortedElectronLanes) {
        commands.push(`bash scripts/test-electron-e2e-headless.sh --no-build ${laneName}`);
    }

    return {
        unit_projects: sortedUnitProjects,
        browser_specs: sortedBrowserSpecs,
        electron_lanes: sortedElectronLanes,
        needs_wasm: needsWasm,
        needs_rust: needsRust,
        needs_desktop_build: needsDesktopBuild,
        needs_native_integration: needsNativeIntegration,
        needs_scan_cleanup_oracles: needsScanCleanupOracles,
        required_host_gates: requiredHostGates,
        recommend_linux_host: shouldRecommendLinuxHost,
        fallback_reasons: ciSelection.fallback_reasons ?? [],
        commands,
    };
}

/** @param {string[]} argv @param {string} name @returns {string[]} */
function readArgValues(argv, name) {
    const prefix = `--${name}=`;
    return argv.filter((arg) => arg.startsWith(prefix)).map((arg) => arg.slice(prefix.length));
}

/** @param {string[]} argv @param {string} name @returns {string | undefined} */
function readSingleArg(argv, name) {
    return readArgValues(argv, name).at(-1);
}

/** @param {string[]} arguments_ @returns {string[]} */
function readNullDelimitedGitOutput(arguments_) {
    return execFileSync('git', arguments_, {encoding: 'utf8'}).split('\0').filter(Boolean);
}

const namedImportLine = /^import\s*(type\s+)?\{([^{}]+)\}\s*from\s*('[^']+'|"[^"]+")\s*;?\s*$/u;
const namedImportBinding = /^(?:type\s+)?[$\w]+(?:\s+as\s+[$\w]+)?$/u;
const hunkHeaderPattern = /^@@ -(\d+)(?:,\d+)? \+(\d+)(?:,\d+)? @@/u;
const directiveLine = /^(?:'(?:[^'\\]|\\.)*'|"(?:[^"\\]|\\.)*")\s*;?$/u;
const sideEffectImportLine = /^import\s*(?:'[^']+'|"[^"]+")\s*;?$/u;
const singleLineImport = /^import(?:\s+type)?(?:\s+|\s*(?=\{))[$\w*,\s{}]+\bfrom\s*(?:'[^']+'|"[^"]+")\s*;?$/u;
const multilineImportStart = /^import(?:\s+type)?(?:\s+[$\w]+\s*,)?\s*\{[$\w,\s]*$/u;
const multilineImportBody = /^(?:type\s+)?[$\w]+(?:\s+as\s+[$\w]+)?(?:\s*,\s*(?:type\s+)?[$\w]+(?:\s+as\s+[$\w]+)?)*,?\s*$/u;
const multilineImportEnd = /^(?:(?:type\s+)?[$\w]+(?:\s+as\s+[$\w]+)?,?\s*)*\}\s*from\s*(?:'[^']+'|"[^"]+")\s*;?$/u;

/** @param {string} line @param {boolean} inBlockComment @returns {{code: string, inBlockComment: boolean}} */
function stripCommentsFromLine(line, inBlockComment) {
    let code = '';
    let activeBlockComment = inBlockComment;
    /** @type {string | null} */
    let quote = null;

    for (let index = 0; index < line.length; index += 1) {
        const char = line[index] ?? '';
        const next = line[index + 1] ?? '';

        if (activeBlockComment) {
            if (char === '*' && next === '/') {
                activeBlockComment = false;
                index += 1;
            }
            continue;
        }

        if (quote !== null) {
            code += char;
            if (char === '\\' && index + 1 < line.length) {
                code += next;
                index += 1;
            } else if (char === quote) {
                quote = null;
            }
            continue;
        }

        if (char === '/' && next === '/') {
            break;
        }
        if (char === '/' && next === '*') {
            activeBlockComment = true;
            index += 1;
            continue;
        }
        if (char === "'" || char === '"') {
            quote = char;
        }
        code += char;
    }

    return {code: code.trim(), inBlockComment: activeBlockComment};
}

/** @param {string[]} sourceLines @param {number} targetLineNumber @returns {boolean} */
function isInStaticImportPreamble(sourceLines, targetLineNumber) {
    if (targetLineNumber < 1 || targetLineNumber > sourceLines.length) {
        return false;
    }

    let inBlockComment = false;
    let inMultilineImport = false;

    for (let index = 0; index < targetLineNumber - 1; index += 1) {
        let rawLine = sourceLines[index] ?? '';
        if (index === 0) {
            rawLine = rawLine.replace(/^\uFEFF/u, '');
            if (rawLine.startsWith('#!')) {
                continue;
            }
        }

        const {code, inBlockComment: nextBlockComment} = stripCommentsFromLine(rawLine, inBlockComment);
        inBlockComment = nextBlockComment;
        if (code.length === 0) {
            continue;
        }

        if (inMultilineImport) {
            if (multilineImportEnd.test(code)) {
                inMultilineImport = false;
                continue;
            }
            if (multilineImportBody.test(code)) {
                continue;
            }
            return false;
        }

        if (directiveLine.test(code) || sideEffectImportLine.test(code) || singleLineImport.test(code)) {
            continue;
        }
        if (multilineImportStart.test(code)) {
            inMultilineImport = true;
            continue;
        }
        return false;
    }

    return !inBlockComment && !inMultilineImport;
}

/** @param {string} before @param {string} after @returns {boolean} */
function isNamedImportShrink(before, after) {
    const oldImport = namedImportLine.exec(before);
    const newImport = namedImportLine.exec(after);
    if (!oldImport || !newImport || oldImport[1] !== newImport[1] || oldImport[3] !== newImport[3]) {
        return false;
    }

    const oldBindings = (oldImport[2] ?? '')
        .replace(/,\s*$/u, '')
        .split(',')
        .map((binding) => binding.trim());
    const newBindings = (newImport[2] ?? '')
        .replace(/,\s*$/u, '')
        .split(',')
        .map((binding) => binding.trim());
    return (
        newBindings.length < oldBindings.length &&
        oldBindings.every((binding) => namedImportBinding.test(binding)) &&
        oldBindings.filter((binding) => newBindings.includes(binding)).join(',') === newBindings.join(',')
    );
}

/** @param {string} file @param {string} base @param {string} head @param {boolean} includeWorktree @returns {boolean} */
function testDiffHasBurnInChanges(file, base, head, includeWorktree) {
    try {
        const mergeBase = execFileSync('git', ['merge-base', base, head], {encoding: 'utf8'}).trim();
        const range = includeWorktree ? mergeBase : `${base}...${head}`;
        const patch = execFileSync(
            'git',
            ['diff', '--no-renames', '--no-color', '--no-ext-diff', '--no-textconv', '-U0', range, '--', file],
            {encoding: 'utf8'},
        );
        /** @type {Array<{removed: Array<{text: string, lineNumber: number}>, added: Array<{text: string, lineNumber: number}>}>} */
        const hunks = [];
        /** @type {{removed: Array<{text: string, lineNumber: number}>, added: Array<{text: string, lineNumber: number}>, oldLine: number, newLine: number} | null} */
        let currentHunk = null;

        for (const line of patch.split('\n')) {
            const header = hunkHeaderPattern.exec(line);
            if (header) {
                currentHunk = {
                    removed: [],
                    added: [],
                    oldLine: Number(header[1]),
                    newLine: Number(header[2]),
                };
                hunks.push(currentHunk);
                continue;
            }
            if (!currentHunk) {
                continue;
            }
            if (line.startsWith('-')) {
                currentHunk.removed.push({text: line.slice(1), lineNumber: currentHunk.oldLine});
                currentHunk.oldLine += 1;
            } else if (line.startsWith('+')) {
                currentHunk.added.push({text: line.slice(1), lineNumber: currentHunk.newLine});
                currentHunk.newLine += 1;
            } else if (line.startsWith(' ')) {
                currentHunk.oldLine += 1;
                currentHunk.newLine += 1;
            }
        }

        /** @type {string[] | null} */
        let baseLines = null;
        /** @type {string[] | null} */
        let headLines = null;
        const getBaseLines = () => {
            baseLines ??= execFileSync('git', ['show', `${mergeBase}:${file}`], {encoding: 'utf8'}).split('\n');
            return baseLines;
        };
        const getHeadLines = () => {
            if (headLines === null) {
                if (includeWorktree) {
                    const repoRoot = execFileSync('git', ['rev-parse', '--show-toplevel'], {encoding: 'utf8'}).trim();
                    headLines = readFileSync(path.resolve(repoRoot, file), 'utf8').split('\n');
                } else {
                    headLines = execFileSync('git', ['show', `${head}:${file}`], {encoding: 'utf8'}).split('\n');
                }
            }
            return headLines;
        };

        // An untracked file has no patch. Keep it and other files without a textual diff in burn-in.
        return (
            hunks.length === 0 ||
            hunks.some(({removed, added}) =>
                added.some((after) => {
                    const index = removed.findIndex(
                        (before) =>
                            isNamedImportShrink(before.text, after.text) &&
                            isInStaticImportPreamble(getBaseLines(), before.lineNumber) &&
                            isInStaticImportPreamble(getHeadLines(), after.lineNumber),
                    );
                    if (index < 0) {
                        return true;
                    }
                    removed.splice(0, index + 1);
                    return false;
                }),
            )
        );
    } catch {
        return true;
    }
}

/** @param {{base?: string | undefined, head?: string | undefined, includeWorktree?: boolean}} options @returns {string[] | null} */
export function getChangedFiles({base, head, includeWorktree = false}) {
    if (!base || !head) {
        throw new Error('Both --base=<sha> and --head=<sha> are required when --file is not provided.');
    }
    try {
        const files = readNullDelimitedGitOutput(['diff', ...diffNameOnlyArguments, `${base}...${head}`]);
        if (includeWorktree) {
            files.push(...readNullDelimitedGitOutput(['diff', ...diffNameOnlyArguments, 'HEAD']));
            files.push(...readNullDelimitedGitOutput(['diff', '--cached', ...diffNameOnlyArguments]));
            files.push(...readNullDelimitedGitOutput(['ls-files', '--others', '--exclude-standard', '-z']));
        }
        return [...new Set(files)];
    } catch {
        // A force-push or unresolvable push base leaves no honest diff to
        // classify. Null selects the full gate set.
        return null;
    }
}

/**
 * Executes a planned local preland check sequence in order, stopping on the first failure.
 * @param {ILocalPrelandPlan} plan
 * @param {{runCommand?: (command: string) => number, stdout?: (chunk: string) => void, stderr?: (chunk: string) => void}} [options]
 * @returns {{ok: boolean, exitCode: number, completed: string[], failedCommand: string | null}}
 */
export function runLocalPrelandPlan(plan, options = {}) {
    const stdout = options.stdout ?? ((chunk) => process.stdout.write(chunk));
    const stderr = options.stderr ?? ((chunk) => process.stderr.write(chunk));
    const resolveShell = () => {
        if (process.platform !== 'win32') {
            return true;
        }
        const gitBash = 'C:\\Program Files\\Git\\bin\\bash.exe';
        return statSync(gitBash, {throwIfNoEntry: false})?.isFile() ? gitBash : 'bash';
    };
    const runCommand =
        options.runCommand ??
        ((command) => {
            const result = spawnSync(command, {
                shell: resolveShell(),
                stdio: 'inherit',
            });
            return result.status ?? 1;
        });

    /** @type {string[]} */
    const completed = [];
    if (plan.commands.length === 0) {
        stdout('Local preland: no commands to run.\n');
        return {ok: true, exitCode: 0, completed, failedCommand: null};
    }

    for (let index = 0; index < plan.commands.length; index += 1) {
        const command = plan.commands[index] ?? '';
        stdout(`[local-preland ${index + 1}/${plan.commands.length}] ${command}\n`);
        const exitCode = runCommand(command);
        if (exitCode !== 0) {
            stderr(`[local-preland failed] (${exitCode}) ${command}\n`);
            return {ok: false, exitCode, completed, failedCommand: command};
        }
        completed.push(command);
    }

    stdout(`Local preland: ${completed.length}/${plan.commands.length} command(s) passed.\n`);
    return {ok: true, exitCode: 0, completed, failedCommand: null};
}

/** @param {{argv?: string[], outputFile?: string | undefined}} options @returns {IChangedAreaSelection | ILocalPrelandPlan} */
export function runChangedAreaClassifier({argv = process.argv.slice(2), outputFile = process.env.GITHUB_OUTPUT} = {}) {
    const localPreland = argv.includes('--local-preland');
    const event = readSingleArg(argv, 'event') ?? '';
    const base = readSingleArg(argv, 'base') ?? (localPreland ? 'origin/main' : undefined);
    const head = readSingleArg(argv, 'head') ?? (localPreland ? 'HEAD' : undefined);
    const includeWorktree = argv.includes('--include-worktree') || (localPreland && readSingleArg(argv, 'head') === undefined);
    const explicitFiles = readArgValues(argv, 'file');
    if (localPreland) {
        const files =
            explicitFiles.length > 0
                ? explicitFiles
                : getChangedFiles({
                      base,
                      head,
                      includeWorktree,
                  });
        const plan = selectLocalPrelandChecks(files);
        process.stdout.write(
            `${JSON.stringify(
                {
                    base,
                    head,
                    includeWorktree,
                    files,
                    ...plan,
                },
                null,
                2,
            )}\n`,
        );
        if (argv.includes('--run')) {
            const result = runLocalPrelandPlan(plan);
            if (!result.ok) {
                process.exitCode = result.exitCode;
            }
        }
        return plan;
    }
    const isVerifiedTree =
        event === 'push' &&
        !includeWorktree &&
        explicitFiles.length === 0 &&
        Boolean(base) &&
        base === head &&
        base !== 'unavailable-push-base';

    /** @type {string[] | null} */
    let files = null;
    if (event !== 'workflow_dispatch') {
        files =
            explicitFiles.length > 0
                ? explicitFiles
                : getChangedFiles({
                      base: isVerifiedTree ? `${head}^1` : base,
                      head,
                      includeWorktree,
                  });
    }

    const reusedRunId = readSingleArg(argv, 'reused-baseline-run-id') ?? '';
    const reusedAttempt = readSingleArg(argv, 'reused-baseline-attempt') ?? '';
    const reusedWasmAttempt = readSingleArg(argv, 'reused-baseline-wasm-attempt') ?? '';
    const reusedCommit = readSingleArg(argv, 'reused-baseline-commit') ?? '';
    const reusedBaselineCandidate =
        reusedRunId && reusedAttempt && reusedWasmAttempt && reusedCommit
            ? {runId: reusedRunId, attempt: reusedAttempt, wasmAttempt: reusedWasmAttempt, commit: reusedCommit}
            : null;

    const provedRust = isVerifiedTree ? parseProvedRustArg(readSingleArg(argv, 'proved-rust')) : null;

    const selection = classifyChangedFiles(files, {
        event,
        fastGateOnly: (readSingleArg(argv, 'fast-gate-only') ?? readSingleArg(argv, 'draft')) === 'true',
        ...(base && head ? {hasBurnInChanges: (file) => testDiffHasBurnInChanges(file, base, head, includeWorktree)} : {}),
        provedRust,
        reusedBaseline: isValidReusedBaseline(reusedBaselineCandidate) ? reusedBaselineCandidate : null,
        verifiedTree: isVerifiedTree,
    });
    const {docsOnly, reusedBaseline, ...selectionSummary} = selection;
    const outputLines = [
        `selected=${JSON.stringify(selection.selected)}`,
        `docs_only=${JSON.stringify(docsOnly)}`,
        `verified_tree=${JSON.stringify(selection.verifiedTree)}`,
        `lanes=${JSON.stringify(expandElectronE2ELaneMatrix(selection.lanes))}`,
        `browser_specs=${JSON.stringify(selection.browser_specs)}`,
        `browser_shards=${JSON.stringify(expandBrowserIntegrationShardMatrix(selection.browser_specs))}`,
        `changed_electron_tests=${JSON.stringify(selection.changed_electron_tests)}`,
        `changed_browser_tests=${JSON.stringify(selection.changed_browser_tests)}`,
        `burn_in_landing=${JSON.stringify(selection.burn_in_landing)}`,
        `packaged_smoke=${JSON.stringify(selection.packaged_smoke)}`,
        `rust_crates=${JSON.stringify(selection.rust_crates)}`,
        `rust_shards=${JSON.stringify(selection.rust_shards)}`,
        `rust_proved_shards=${JSON.stringify(selection.rust_proved_shards)}`,
        `rust_catastrophe=${JSON.stringify(selection.rust_catastrophe)}`,
        `unit_app_shards=${JSON.stringify(expandUnitAppShardMatrix(selection.selected.includes('unit_app')))}`,
        `reused_baseline_run_id=${reusedBaseline?.runId ?? ''}`,
        `reused_baseline_attempt=${reusedBaseline?.attempt ?? ''}`,
        `reused_baseline_wasm_attempt=${reusedBaseline?.wasmAttempt ?? ''}`,
        `reused_baseline_commit=${reusedBaseline?.commit ?? ''}`,
    ];

    if (outputFile) {
        appendFileSync(outputFile, `${outputLines.join('\n')}\n`);
    }
    process.stdout.write(
        `${JSON.stringify(
            {
                event: event || undefined,
                files,
                ...selectionSummary,
                ...(docsOnly ? {docsOnly} : {}),
                ...(reusedBaseline ? {reusedBaseline} : {}),
            },
            null,
            2,
        )}\n`,
    );
    return selection;
}

const isDirectRun = process.argv[1] !== undefined && path.resolve(process.argv[1]) === fileURLToPath(import.meta.url);

if (isDirectRun) {
    if (process.argv.includes('--require-workflow-gates')) {
        requireWorkflowGates(JSON.parse(process.env.NEEDS_JSON ?? '{}'), process.env.EVENT_NAME ?? '');
        process.stdout.write('Every applicable gate passed.\n');
    } else {
        runChangedAreaClassifier();
    }
}
