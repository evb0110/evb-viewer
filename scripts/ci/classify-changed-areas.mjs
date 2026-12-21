#!/usr/bin/env node

import { appendFileSync, existsSync, readdirSync, readFileSync, statSync } from 'node:fs';
import { execFileSync, spawnSync } from 'node:child_process';
import path from 'node:path';
import process from 'node:process';
import { fileURLToPath } from 'node:url';
import { isDeepStrictEqual } from 'node:util';
import { expandElectronE2ELaneMatrix, listRequiredElectronE2ELanes } from '../electron-e2e-lanes.mjs';
import {
    BROWSER_SPECS_PATTERN,
    expandBrowserIntegrationShardMatrix,
    LANDING_BROWSER_ENTRY_TEST,
    listBrowserSpecs,
    planBrowserIntegrationShards,
} from '../lib/browser-integration-shards.mjs';
import { expandUnitAppShardMatrix } from '../lib/unit-app-shards.mjs';

export { expandBrowserIntegrationShardMatrix, expandUnitAppShardMatrix };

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
 * }} IBrowserIntegrationMatrixShard
 */

/**
 * Expands the split Browser Integration shard matrices (lean esbuild shard
 * running without Nuxt/strict_build + prebuilt-Nitro UI shards).
 * @param {readonly string[]} browserSpecs
 * @returns {{esbuild: IBrowserIntegrationMatrixShard[], nuxt: IBrowserIntegrationMatrixShard[]}}
 */
export function expandSplitBrowserIntegrationShards(browserSpecs) {
    const planned = planBrowserIntegrationShards(browserSpecs).map(
        ({ id, mode, shard, shardCount, maxWorkers, needsAppServer, needsTessdata, needsDjvu }) => ({
            id,
            mode,
            shard,
            shardCount,
            maxWorkers,
            needsAppServer,
            needsTessdata,
            needsDjvu,
        }),
    );
    return {
        esbuild: planned.filter((entry) => entry.mode === 'esbuild'),
        nuxt: planned.filter((entry) => entry.mode === 'nuxt'),
    };
}

const diffNameOnlyArguments = ['--no-renames', '--name-only', '--diff-filter=ACDMRT', '-z'];

export const ALL_GATED_JOBS = Object.freeze([
    'lint',
    'typecheck',
    'unit_app',
    'unit',
    'build_wasm',
    'rust',
    'desktop_native',
    'scan_cleanup_catastrophe',
    'strict_build',
    'native_pdf_integration',
    'windows_atomic_pdf_replacement',
    'browser_integration',
    'scan_cleanup_oracles',
    'landing',
    'electron_e2e',
    'android_build',
    'android_e2e',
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
    'scan_cleanup_oracles',
    'android_build',
]);

export const REUSABLE_BASELINE_JOBS = Object.freeze(['lint', 'typecheck', 'unit_app', 'unit', 'build_wasm']);
const REUSE_SHA_PATTERN = /^[a-f0-9]{40}$/u;
const REUSE_POSITIVE_INT_PATTERN = /^[1-9][0-9]*$/u;

const DOCS_PATTERNS = Object.freeze(['docs/**', '**/*.md']);

// The native desktop client is its own Cargo workspace with its own toolchain.
// Nothing else builds from it, so its changes select desktop_native alone.
const DESKTOP_NATIVE_PATTERNS = Object.freeze(['desktop/**']);
// Inputs desktop/ embeds from outside its tree.
const DESKTOP_NATIVE_INPUT_PATTERNS = Object.freeze([
    'public/fonts/annotation/**',
    'packages/i18n-app/messages/**',
    'packages/i18n-app/locales.ts',
    'packages/i18n-core/**',
    'packages/contracts/readerCommands.ts',
    // T3 Code's model manifest, read by the assistant's model catalog.
    'electron/features/agent/t3ModelManifest.json',
]);

const LANDING_PATTERNS = Object.freeze([
    'landing/**',
    'packages/contracts/**',
    'packages/i18n-core/**',
    'packages/release-selection/**',
    'packages/usage-analytics/**',
    'tests/integration/browser/browserIntegrationChromium.ts',
    LANDING_BROWSER_ENTRY_TEST,
]);

const APP_PATTERNS = Object.freeze(['app/**']);

const ANDROID_PATTERNS = Object.freeze([
    'android/**',
    'capacitor.config.ts',
    'app/platform/android/**',
    'app/platform/androidPlatformApi.ts',
    'packages/contracts/android*.ts',
    'packages/contracts/webStorageSchema.ts',
    'scripts/android/**',
    'scripts/build-android-web.mjs',
    'scripts/lib/clientShellBundle.mjs',
    'tests/integration/android/**',
    '.github/actions/setup-android/**',
]);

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

// Browser integration specs that directly or transitively import `@electron/*`.
// Verified by changedAreaClassifier.test.ts against actual static and dynamic imports.
export const ELECTRON_IMPORTING_BROWSER_SPECS = Object.freeze(['tests/integration/browser/browserAnnotationSaveAcceptance.test.ts']);

export const SCAN_CLEANUP_BROWSER_SPECS = Object.freeze([
    'tests/integration/browser/browserScanCleanupLosslessAcceptance.test.ts',
    'tests/integration/browser/browserScanCleanupMrcAcceptance.test.ts',
    'tests/integration/browser/browserScanCleanupUi.test.ts',
]);

// Files in packages/scan-cleanup/ transitively imported outside scan-cleanup
// (by DjVu, OCR, electron/pdf, or printHandoff). All other files under
// packages/scan-cleanup/** are scan-cleanup-only. Verified by import-graph test.
export const SHARED_SCAN_CLEANUP_PACKAGE_FILES = new Set([
    'packages/scan-cleanup/core/pdfPageSizes.ts',
    'packages/scan-cleanup/core/policy/scanCleanupPagePolicy.ts',
    'packages/scan-cleanup/core/types.ts',
]);

// Electron modules transitively imported by app/, landing/, or tests/integration/browser/.
// Verified by changedAreaClassifier.test.ts against actual static and dynamic imports.
const BROWSER_IMPORTED_ELECTRON_FILES = new Set([
    'electron/engine.ts',
    'electron/file-access/assertNoSymlinkPathSegments.ts',
    'electron/file-access/originalPathSaveWitness.ts',
    'electron/file-access/originalPathSnapshot.ts',
    'electron/file-access/readFileChunk.ts',
    'electron/file-access/workingCopyMutationCommitSignal.ts',
    'electron/native-tools/resolveNativeResourcesBase.ts',
    'electron/native-tools/resolveNativeToolsBase.ts',
    'electron/platform-ipc/coreContract.ts',
    'electron/runtimeConfig.ts',
    'electron/utils/appTempDir.ts',
    'electron/utils/atomicReplace.ts',
    'electron/utils/boundedPathComponent.ts',
    'electron/utils/captureMainFailure.ts',
    'electron/utils/createLogger.ts',
    'electron/utils/error.ts',
    'electron/utils/fileIdentity.ts',
    'electron/utils/fsyncPath.ts',
    'electron/utils/isNoHardLinkError.ts',
    'electron/utils/managedScratchTemp.ts',
    'electron/utils/nativeChildProcess.ts',
    'electron/utils/nativeTerminationProof.ts',
    'electron/utils/platformArch.ts',
    'electron/utils/processIdentity.ts',
    'electron/utils/processTree.ts',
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
    'tests/fixtures/fonts/liberation-sans/**',
    'tests/fixtures/electron/interop/**',
]);

// Rust tests also embed inputs outside the Cargo dependency graph.
const RUST_EXTERNAL_INPUT_PATTERNS = Object.freeze([
    'packages/contracts/**',
    'public/fonts/annotation/**',
    'tests/fixtures/**',
    'scripts/fixtures/**',
    'scripts/release/assert-packaged-scan-cleanup-fold-clip.mjs',
    'scripts/lib/cli-error.mjs',
]);

const SCAN_CLEANUP_PATTERNS = Object.freeze([
    'app/modules/scan-cleanup/**',
    'packages/scan-cleanup/**',
    'electron/features/scan-cleanup/**',
    'scripts/scan-cleanup-*',
    'scripts/scan.ts',
    'scripts/pdfOracleTools.ts',
    'packages/document-store/scanSession.ts',
    'native/scan-job/**',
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
    '.github/workflows/cut-release.yml',
    '.github/workflows/dependency-audit.yml',
    '.github/workflows/cache-cleanup.yml',
    '.github/workflows/offload.yml',
    '.github/workflows/process-safety-platform.yml',
    '.github/workflows/release.yml',
    '.github/workflows/store-appx.yml',
    '.github/workflows/warm-ci-caches.yml',
    '.github/actions/setup-cargo-deny/**',
    '.github/actions/setup-release-env/**',
    'scripts/release/**',
    'scripts/run-all-gates.mjs',
    'scripts/ci/ci-health.mjs',
    'scripts/ci/eval-history.mjs',
    'scripts/ci/ghaOffload.ts',
    'scripts/ci/prune-main-caches.mjs',
    'scripts/ci/resolve-offload-e2e-plan.mjs',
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
    'scripts/check-wasm-import-contracts.mjs',
    'scripts/web-deploy-asset-manifest.mjs',
    'scripts/promoteLandingVercelOutput.mjs',
    'scripts/wasm-transfer.*',
    'scripts/run-wasm-transfer.mjs',
    'scripts/promote-ci-browser-wasm.*',
    'scripts/stage-browser-wasm.*',
    'scripts/verify.mjs',
    'scripts/worktree-ready.mjs',
    'scripts/test-rust.mjs',
    'scripts/ensure-python-env.mjs',
    'scripts/run-python.mjs',
    'scripts/python-requirements.txt',
    'scripts/run-nuxt-typecheck.mjs',
    'scripts/run-ts7-typecheck.mjs',
    'scripts/run-workspace-package-typecheck.mjs',
    'scripts/typecheckNodeEnv.mjs',
    'scripts/visual-review/**',
    'scripts/benchmark-*.mjs',
    'scripts/ocrLanguage*Benchmark.ts',
    'scripts/usageReport.ts',
    'scripts/runDevWithOutputTee.ts',
    'scripts/setup-linux-dev-host.sh',
    'scripts/printOcrLanguageCodes.ts',
    'scripts/externalPdfOracle.*',
    'scripts/verify-interop-*.mjs',
    'scripts/generate-interop-corpus.mjs',
    'scripts/generate-djvu-fidelity-corpus.mjs',
    'scripts/test-ocr-language-detection-corpus.mjs',
    'scripts/ocrWordTokens.mjs',
    'scripts/lib/local-artifact-cache.*',
    'scripts/lib/local-artifact-policy.mjs',
    'scripts/lib/python.mjs',
    'scripts/lib/release-version.*',
]);

const DESKTOP_WASM_MANIFEST = 'scripts/desktopWasmManifest.mjs';

// Release scripts that validate or configure packaged app contents.
// Editing them triggers strict_build + native_pdf_integration (with packaged_smoke),
// without dragging in 41 unrelated browser specs or all Electron E2E lanes.
const RELEASE_PACKAGING_VALIDATOR_PATTERNS = Object.freeze([
    'scripts/release/generated-release-targets.cjs',
    'scripts/release/assert-linux-glibc-baseline.mjs',
    'scripts/release/assert-packaged-*',
    'scripts/release/assertNoPackagedRendererFailures.ts',
    'scripts/release/build-provenance.mjs',
    'scripts/release/build-receipt.mjs',
    'scripts/release/native-tool-smoke-policy.mjs',
    'scripts/release/packaged-native-root-set.sh',
    'scripts/release/preparePackagedAutomationLaunch.ts',
    'scripts/release/printPackagedStartupReadyMarker.ts',
    'scripts/release/runPackaged*.ts',
    'scripts/release/verifyPackaged*.ts',
    'scripts/release/waitForPackagedCdpEndpoint.ts',
    'scripts/release/windows-pe-dependencies.mjs',
]);

const BUILD_AND_PACKAGING_PATTERNS = Object.freeze([
    'electron-builder.yml',
    'electron/pdf/**',
    'electron/features/search/pdfTextExtraction.ts',
    'app/platform/browser-api/engine.worker.ts',
    'app/platform/browser-api/rangePdf.worker.ts',
    'scripts/run-build-strict.mjs',
    'scripts/build-electron.mjs',
    'scripts/check-build-warnings.mjs',
    'scripts/build-warning-allowlist.json',
    'scripts/prune-build-artifacts.mjs',
    'scripts/generateBuildArtifacts.ts',
    'scripts/verify-pdfjs-provenance.mjs',
    'scripts/upload-sentry-sourcemaps.mjs',
    'scripts/check-electron-builder-asar-unpack.mjs',
    'scripts/check-electron-install.mjs',
]);

const WASM_ARTIFACT_PATTERNS = Object.freeze(['public/wasm/**', 'resources/wasm/**']);

// Cargo reads desktop/rust-toolchain.toml and desktop/.cargo only from inside desktop/.
const DESKTOP_NATIVE_LOCAL_CHECK =
    'cd desktop && cargo fmt --check && cargo clippy --locked --all-targets -- -D warnings && cargo test --locked';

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

const SHARED_WASM_TEST_FIXTURES = Object.freeze(['tests/integration/stagedWasmFixture.ts']);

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
/** @typedef {{shard: string, cache_key: string, save_cache: boolean, crates: string[], exclude: string[], targets: 'all' | 'lib' | 'lib-bins' | 'suite' | 'suite-bins', clippy: boolean, workspace_checks: boolean, needs_pdf_tools: boolean}} IRustShard */
/** @typedef {{rustShards: IRustShard[], catastrophe: boolean}} IProvedRust */
/** @typedef {{rust_crates: string[], rust_catastrophe: boolean}} IRustTestSelection */
/** @typedef {{file: string | null, pattern: string, selected: string}} IFallbackReason */
/** @typedef {'none' | 'neutral' | 'full'} TDesktopScope */
/** @typedef {{os: string, target: string, mode: 'full' | 'check', label: string}} IDesktopNativeMatrixEntry */
/** @typedef {IRustTestSelection & {browser_specs: string[], desktop_crates: string[], desktop_scope: TDesktopScope, desktop_windows_exe: boolean, docsOnly: boolean, fallback_reasons: IFallbackReason[], lanes: string[], packaged_smoke: boolean, reusedBaseline: IReusedBaseline | null, rust_proved_shards: string[], rust_shards: IRustShard[], selected: string[], verifiedTree: boolean, wasmCacheHit: boolean, desktopOnly?: boolean, desktopFocus?: boolean}} IChangedAreaSelection */
/** @typedef {{event?: string, ref?: string, desktopFocus?: boolean, fileExists?: (file: string) => boolean, readFile?: (file: string) => string | null, prBody?: string, prLabels?: readonly string[], lanes?: Array<{directory: string, name: string}>, provedRust?: IProvedRust | null, readCargoWorkspace?: () => ICargoWorkspacePackage[], reusedBaseline?: IReusedBaseline | null, verifiedTree?: boolean, wasmCacheHit?: boolean}} IClassifyOptions */
/** @typedef {{unit_projects: string[], browser_specs: string[], electron_lanes: string[], selected_ci_jobs: string[], packaged_smoke: boolean, needs_wasm: boolean, needs_rust: boolean, rust_crates: string[], needs_desktop_native: boolean, needs_desktop_build: boolean, needs_native_integration: boolean, needs_scan_cleanup_oracles: boolean, needs_scan_cleanup_catastrophe: boolean, needs_landing: boolean, needs_android_build: boolean, needs_android_e2e: boolean, needs_windows_gate: boolean, needs_windows_packaging: boolean, required_host_gates: {host: string, gates: string[]}[], recommend_linux_host: boolean, fallback_reasons: IFallbackReason[], commands: string[]}} ILocalPrelandPlan */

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
    if (selected.has('android_e2e')) {
        selected.add('android_build');
    }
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
    if (!value) {
        return false;
    }
    const validWasmAttempt =
        value.wasmAttempt === '' ||
        (REUSE_POSITIVE_INT_PATTERN.test(value.wasmAttempt) && Number(value.wasmAttempt) <= Number(value.attempt));
    return Boolean(
        REUSE_POSITIVE_INT_PATTERN.test(value.runId) &&
        REUSE_POSITIVE_INT_PATTERN.test(value.attempt) &&
        validWasmAttempt &&
        REUSE_SHA_PATTERN.test(value.commit),
    );
}

/** @param {IChangedAreaSelection} selection @param {IReusedBaseline | null} reusedBaseline @param {string} event @param {boolean} wasmCacheHit @returns {IChangedAreaSelection} */
function applyBaselineAndWasmCache(selection, reusedBaseline, event, wasmCacheHit) {
    let selected = selection.selected;
    if (reusedBaseline) {
        const skippedJobs = reusedBaseline.wasmAttempt !== '' ? REUSABLE_BASELINE_JOBS : ['lint', 'typecheck', 'unit_app', 'unit'];
        selected = selected.filter((job) => !skippedJobs.includes(job));
    }
    const bypassBuildWasm = event === 'pull_request' && wasmCacheHit === true && selected.includes('build_wasm');
    if (bypassBuildWasm) {
        selected = selected.filter((job) => job !== 'build_wasm');
    }
    return {
        ...selection,
        reusedBaseline,
        selected,
        wasmCacheHit:
            bypassBuildWasm ||
            (Boolean(reusedBaseline) &&
                reusedBaseline?.wasmAttempt === '' &&
                event === 'pull_request' &&
                wasmCacheHit === true &&
                !selected.includes('build_wasm')),
    };
}

/** @param {unknown} values @param {readonly string[]} allowed @returns {values is string[]} */
function isUniqueSubset(values, allowed) {
    return Array.isArray(values) && new Set(values).size === values.length && values.every((value) => allowed.includes(value));
}

const DESKTOP_FULL_WORKSPACE_PATTERNS = Object.freeze([
    'desktop/updater/**',
    'desktop/src/version.rs',
    'desktop/Cargo.toml',
    'desktop/Cargo.lock',
    'desktop/.cargo/**',
    'desktop/rust-toolchain*',
    'desktop/vendor/**',
]);

const CANONICAL_DESKTOP_CRATES = Object.freeze(['evb-desktop', 'evb-updater']);

export const DESKTOP_PLATFORM_SENSITIVE_PATH_RE =
    /(?:^|\/)(?:windows|win32|macos|darwin|apple|cocoa|appkit|metal|linux|unix|wayland|x11|platform|dock|keychain|shutdown|instance)(?:\/|\.|$)|[._-](?:windows|win32|macos|darwin|apple|linux|unix)\./iu;

export const DESKTOP_PLATFORM_CONTENT_RE =
    /\b(?:target_os|target_family|target_arch|objc2|windows_sys|uds_windows|zbus|arboard|raw_window_handle|gpui_platform_macos|gpui_platform_linux)\b|\b(?:cfg|cfg_attr|cfg!)\s*\([^)]*\b(?:windows|unix|macos|linux)\b|\blibc::/u;

const DESKTOP_NEUTRAL_SOURCE_PATTERNS = Object.freeze(['desktop/src/**/*.rs', 'desktop/tests/**/*.rs']);

const DESKTOP_NATIVE_FULL_MATRIX = Object.freeze([
    Object.freeze({
        os: 'ubuntu-22.04',
        target: 'x86_64-unknown-linux-gnu',
        mode: /** @type {'full'} */ ('full'),
        label: 'Desktop Native (x86_64-unknown-linux-gnu)',
    }),
    Object.freeze({
        os: 'macos-15',
        target: 'aarch64-apple-darwin',
        mode: /** @type {'full'} */ ('full'),
        label: 'Desktop Native (aarch64-apple-darwin)',
    }),
    Object.freeze({
        os: 'windows-2025',
        target: 'x86_64-pc-windows-msvc',
        mode: /** @type {'full'} */ ('full'),
        label: 'Desktop Native (x86_64-pc-windows-msvc)',
    }),
]);

const DESKTOP_NATIVE_NEUTRAL_MATRIX = Object.freeze([
    Object.freeze({
        os: 'ubuntu-22.04',
        target: 'x86_64-unknown-linux-gnu',
        mode: /** @type {'full'} */ ('full'),
        label: 'Desktop Native (x86_64-unknown-linux-gnu)',
    }),
    Object.freeze({
        os: 'windows-2025',
        target: 'x86_64-pc-windows-msvc',
        mode: /** @type {'check'} */ ('check'),
        label: 'Desktop Native Check (x86_64-pc-windows-msvc)',
    }),
]);

/**
 * Expands the `desktop_native` runner matrix for the resolved desktop scope.
 * Full scope (main, dispatch, platform-sensitive PRs, `[all-desktop-os]`) runs
 * all 3 OSes with full clippy and tests; neutral PR scope runs full Linux
 * clippy/tests plus a fast cached Windows `cargo check` with no link or exe.
 * @param {boolean} desktopSelected
 * @param {TDesktopScope} desktopScope
 * @returns {IDesktopNativeMatrixEntry[]}
 */
export function expandDesktopNativeMatrix(desktopSelected, desktopScope) {
    if (!desktopSelected || desktopScope === 'none') {
        return [];
    }
    const source = desktopScope === 'neutral' ? DESKTOP_NATIVE_NEUTRAL_MATRIX : DESKTOP_NATIVE_FULL_MATRIX;
    return source.map((entry) => ({ ...entry }));
}

/** @param {string} file @returns {string | null} */
function defaultReadFile(file) {
    try {
        return readFileSync(file, 'utf8');
    } catch {
        return null;
    }
}

/**
 * Resolves PR opt-in markers/labels for desktop CI coverage.
 * Accepts both PR labels (`windows-exe`, `all-desktop-os`) and body tokens
 * (`[windows-exe]`, `[all-desktop-os]`).
 * @param {string} [prBody]
 * @param {readonly string[]} [prLabels]
 * @returns {{wantsWindowsExe: boolean, wantsAllDesktopOs: boolean}}
 */
export function parseDesktopPrFlags(prBody = '', prLabels = []) {
    const normalizedLabels = new Set((Array.isArray(prLabels) ? prLabels : []).map((label) => String(label).trim().toLowerCase()));
    const body = typeof prBody === 'string' ? prBody : '';
    const wantsAllDesktopOs = normalizedLabels.has('all-desktop-os') || /\[all-desktop-os\]/iu.test(body);
    const wantsWindowsExe = wantsAllDesktopOs || normalizedLabels.has('windows-exe') || /\[windows-exe\]/iu.test(body);
    return { wantsWindowsExe, wantsAllDesktopOs };
}

/**
 * Determines whether a `desktop_native` run needs the full 3-OS matrix +
 * Windows release exe (`full`) or can use the platform-neutral PR matrix
 * (`neutral`: Linux full + Windows `cargo check`). Always fails open to `full`
 * on non-PR events, missing/unreadable files, non-`.rs` desktop changes,
 * manifests/vendor/updater/scripts/external inputs, or any platform path/cfg.
 * @param {string[] | null} files
 * @param {{
 *   event: string,
 *   desktopSelected: boolean,
 *   fellBackToAll: boolean,
 *   readFile?: ((file: string) => string | null) | undefined,
 *   prBody?: string | undefined,
 *   prLabels?: readonly string[] | undefined,
 * }} options
 * @returns {{desktop_scope: TDesktopScope, desktop_windows_exe: boolean}}
 */
export function selectDesktopScope(
    files,
    { event, desktopSelected, fellBackToAll, readFile = defaultReadFile, prBody = '', prLabels = [] },
) {
    if (!desktopSelected) {
        return { desktop_scope: 'none', desktop_windows_exe: false };
    }
    if (event !== 'pull_request' || fellBackToAll || !Array.isArray(files) || files.length === 0) {
        return { desktop_scope: 'full', desktop_windows_exe: true };
    }
    const { wantsWindowsExe, wantsAllDesktopOs } = parseDesktopPrFlags(prBody, prLabels);
    if (wantsAllDesktopOs) {
        return { desktop_scope: 'full', desktop_windows_exe: true };
    }
    const relevant = files.filter(
        (file) => !isDocsPath(file) && (matchesAny(file, DESKTOP_NATIVE_PATTERNS) || matchesAny(file, DESKTOP_NATIVE_INPUT_PATTERNS)),
    );
    if (relevant.length === 0) {
        return { desktop_scope: 'full', desktop_windows_exe: true };
    }
    for (const file of relevant) {
        if (!matchesAny(file, DESKTOP_NEUTRAL_SOURCE_PATTERNS)) {
            return { desktop_scope: 'full', desktop_windows_exe: true };
        }
        if (DESKTOP_PLATFORM_SENSITIVE_PATH_RE.test(file)) {
            return { desktop_scope: 'full', desktop_windows_exe: true };
        }
        const contents = readFile(file);
        if (contents === null || DESKTOP_PLATFORM_CONTENT_RE.test(contents)) {
            return { desktop_scope: 'full', desktop_windows_exe: true };
        }
    }
    return { desktop_scope: 'neutral', desktop_windows_exe: wantsWindowsExe };
}

/**
 * Strips leading BOM, whitespace, and Rust line/block comments, then checks
 * whether a Rust integration test file declares a top-level
 * `#![cfg(target_os = "linux")]` inner attribute. Returns `false` on any
 * ambiguity so callers fail open.
 * @param {string} source
 * @returns {boolean}
 */
function isLinuxOnlyRustIntegrationTest(source) {
    let i = source.startsWith('\uFEFF') ? 1 : 0;
    const len = source.length;
    const skipTrivia = () => {
        while (i < len) {
            if (/\s/u.test(source[i] ?? '')) {
                i += 1;
                continue;
            }
            if (source.startsWith('//', i)) {
                const nl = source.indexOf('\n', i + 2);
                i = nl === -1 ? len : nl + 1;
                continue;
            }
            if (source.startsWith('/*', i)) {
                let depth = 1;
                i += 2;
                while (i < len && depth > 0) {
                    if (source.startsWith('/*', i)) {
                        depth += 1;
                        i += 2;
                    } else if (source.startsWith('*/', i)) {
                        depth -= 1;
                        i += 2;
                    } else {
                        i += 1;
                    }
                }
                if (depth > 0) {
                    return false;
                }
                continue;
            }
            break;
        }
        return true;
    };

    while (i < len) {
        if (!skipTrivia()) {
            return false;
        }
        if (!source.startsWith('#![', i)) {
            break;
        }
        const start = i;
        i += 3;
        let depth = 1;
        let inString = false;
        while (i < len && depth > 0) {
            const ch = source[i] ?? '';
            if (inString) {
                if (ch === '\\') {
                    i += 2;
                    continue;
                }
                if (ch === '"') {
                    inString = false;
                }
                i += 1;
                continue;
            }
            if (ch === '"') {
                inString = true;
                i += 1;
                continue;
            }
            if (ch === '[') {
                depth += 1;
            } else if (ch === ']') {
                depth -= 1;
            }
            i += 1;
        }
        if (depth !== 0) {
            return false;
        }
        const attr = source.slice(start, i);
        if (/^#!\[\s*cfg\s*\(\s*target_os\s*=\s*"linux"\s*\)\s*\]$/u.test(attr)) {
            return true;
        }
    }
    return false;
}

/**
 * Reports whether `evb-desktop` has any Cargo integration test target that can
 * run on `runnerOs`. On non-Linux hosts, running `--lib --bins` when every
 * integration test under `desktop/tests/` is `#![cfg(target_os = "linux")]`
 * avoids compiling and linking the non-test `evb-viewer-next` binary solely to
 * populate `CARGO_BIN_EXE_evb-viewer-next` for an empty test binary. Always
 * fails open (`true`) on Linux, explicit `[[test]]` manifest targets, read
 * errors, or any non-Linux integration test target.
 * @param {string} desktopDir
 * @param {string} runnerOs
 * @returns {boolean}
 */
export function needsDesktopIntegrationTestsForOs(desktopDir, runnerOs) {
    if (String(runnerOs).toLowerCase() === 'linux') {
        return true;
    }
    try {
        const cargoTomlPath = path.join(desktopDir, 'Cargo.toml');
        if (existsSync(cargoTomlPath)) {
            const cargoToml = readFileSync(cargoTomlPath, 'utf8');
            if (/^\s*\[\[test\]\]/mu.test(cargoToml)) {
                return true;
            }
        }
        const testsDir = path.join(desktopDir, 'tests');
        if (!existsSync(testsDir)) {
            return false;
        }
        const entries = readdirSync(testsDir, { withFileTypes: true });
        /** @type {string[]} */
        const testEntrypoints = [];
        for (const entry of entries) {
            if (entry.isFile() && entry.name.endsWith('.rs')) {
                testEntrypoints.push(path.join(testsDir, entry.name));
            } else if (entry.isDirectory()) {
                const nestedMain = path.join(testsDir, entry.name, 'main.rs');
                if (existsSync(nestedMain)) {
                    testEntrypoints.push(nestedMain);
                }
            }
        }
        for (const testFile of testEntrypoints) {
            const content = readFileSync(testFile, 'utf8');
            if (!isLinuxOnlyRustIntegrationTest(content)) {
                return true;
            }
        }
        return false;
    } catch {
        return true;
    }
}

/**
 * Selects which desktop workspace crates need clippy and test coverage on a PR
 * or main push. Returns `[]` (full desktop workspace) on dispatch/schedule,
 * null file lists, or any change touching `desktop/updater/**`,
 * `desktop/src/version.rs`, desktop Cargo manifests/toolchain, vendored crates,
 * or unclassified fallback files.
 * @param {string[] | null} files
 * @param {string} event
 * @param {boolean} desktopSelected
 * @param {boolean} fellBackToAll
 * @returns {string[]}
 */
function selectDesktopCrates(files, event, desktopSelected, fellBackToAll) {
    if (
        !desktopSelected ||
        (event !== 'pull_request' && event !== 'push') ||
        !Array.isArray(files) ||
        files.length === 0 ||
        fellBackToAll
    ) {
        return [];
    }
    if (files.some((file) => matchesAny(file, DESKTOP_FULL_WORKSPACE_PATTERNS))) {
        return [];
    }
    return ['evb-desktop'];
}

const DEDICATED_RUST_SHARD_CRATES = Object.freeze(['evb-scan-cleanup', 'evb-pdf-page-ops']);
const RUST_SHARD_TARGETS = new Set(['all', 'lib', 'lib-bins', 'suite', 'suite-bins']);
const VERIFIED_TREE_ALLOWED_JOBS = new Set([
    'publication_policy',
    'build_wasm',
    'rust',
    'scan_cleanup_catastrophe',
    'android_build',
    'android_e2e',
]);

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
        return { rustShards: [], catastrophe: false };
    }
    const candidate = /** @type {Record<string, unknown>} */ (value);
    if (!Array.isArray(candidate.rustShards) || !candidate.rustShards.every(isValidRustShard)) {
        return { rustShards: [], catastrophe: false };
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
                cache_key: 'native-test-fast-v3',
                save_cache: false,
                crates: ['evb-scan-cleanup'],
                exclude: [],
                targets: 'lib',
                clippy: false,
                workspace_checks: false,
                needs_pdf_tools: false,
            },
            {
                shard: 'scan-cleanup-suite',
                cache_key: 'native-test-fast-v3',
                save_cache: false,
                crates: ['evb-scan-cleanup'],
                exclude: [],
                targets: 'suite-bins',
                clippy: true,
                workspace_checks: false,
                needs_pdf_tools: false,
            },
        );
    }
    if (includePdfPageOps) {
        shards.push({
            shard: 'pdf-page-ops',
            cache_key: 'native-test-fast-v3',
            save_cache: false,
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
            cache_key: 'native-test-fast-v3',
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
            owner.save_cache = true;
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
    browserEsbuildShards = undefined,
    browserNuxtShards = undefined,
) {
    const laneNames = Array.isArray(lanes)
        ? [
              ...new Set(
                  lanes.flatMap((entry) =>
                      Array.isArray(entry?.lanes) ? entry.lanes : typeof entry?.lane === 'string' ? [entry.lane] : [],
                  ),
              ),
          ].sort()
        : [];
    if (
        !isUniqueSubset(
            laneNames,
            availableLanes.map(({ name }) => name),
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
    if (browserEsbuildShards !== undefined || browserNuxtShards !== undefined) {
        const expectedSplit = expandSplitBrowserIntegrationShards(browserSpecs);
        if (!isDeepStrictEqual(browserEsbuildShards, expectedSplit.esbuild) || !isDeepStrictEqual(browserNuxtShards, expectedSplit.nuxt)) {
            throw new Error('Invalid browser_integration shard matrix');
        }
    }
    if (rustShards !== undefined) {
        if (!isUniqueSubset(rustProvedShards, CANONICAL_RUST_SHARD_NAMES)) {
            throw new Error('Invalid rust selection matrix');
        }
        if (verifiedTree) {
            if (
                !Array.isArray(rustCrates) ||
                !rustCrates.every((crate) => typeof crate === 'string' && crate.length > 0) ||
                !Array.isArray(rustShards)
            ) {
                throw new Error('Invalid rust selection matrix');
            }
            const requiredShards = expandRustShardMatrix(jobs.has('rust') || rustProvedShards.length > 0, rustCrates);
            const requiredNames = requiredShards.map((entry) => entry.shard);
            if (!isUniqueSubset(rustProvedShards, requiredNames)) {
                throw new Error('Invalid rust selection matrix');
            }
            const provedSet = new Set(rustProvedShards);
            const expectedRustShards = requiredShards.filter((entry) => !provedSet.has(entry.shard));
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
export function requireWorkflowGates(needs, event) {
    if (needs.changed_areas?.result !== 'success') {
        throw new Error(`changed_areas: ${needs.changed_areas?.result ?? 'missing'}`);
    }
    const outputs = needs.changed_areas.outputs ?? {};
    const selected = JSON.parse(outputs.selected ?? 'null');
    const verifiedTree = JSON.parse(outputs.verified_tree ?? 'null');
    const docsOnly = JSON.parse(outputs.docs_only ?? 'null');
    const desktopOnly = JSON.parse(outputs.desktop_only ?? 'false');
    const desktopFocusRaw = outputs.desktop_focus;
    const desktopFocus = desktopFocusRaw === 'true';
    if (
        !isUniqueSubset(selected, CANONICAL_JOB_ORDER) ||
        typeof verifiedTree !== 'boolean' ||
        typeof docsOnly !== 'boolean' ||
        typeof desktopOnly !== 'boolean' ||
        (desktopFocusRaw !== undefined && desktopFocusRaw !== 'true' && desktopFocusRaw !== 'false')
    ) {
        throw new Error('Invalid changed-area job selection');
    }
    const fullRunEvent = event === 'workflow_dispatch' || event === 'schedule';
    if (desktopFocus && (fullRunEvent || process.env.EVB_CI_DESKTOP_FOCUS === 'false')) {
        throw new Error('Incomplete changed-area job selection');
    }
    /** @type {Set<string>} */
    const jobs = new Set(selected);
    const publicationRequired = event === 'push' || event === 'pull_request';
    const reusedRunId = outputs.reused_baseline_run_id ?? '';
    const reusedAttempt = outputs.reused_baseline_attempt ?? '';
    const reusedWasmAttempt = outputs.reused_baseline_wasm_attempt ?? '';
    const reusedCommit = outputs.reused_baseline_commit ?? '';
    const wasmCacheHitRaw = outputs.wasm_cache_hit;
    const wasmCacheHit = wasmCacheHitRaw === 'true';
    if (wasmCacheHitRaw !== undefined && wasmCacheHitRaw !== 'true' && wasmCacheHitRaw !== 'false') {
        throw new Error('Incomplete changed-area job selection');
    }
    const hasAnyReuseOutput = Boolean(reusedRunId || reusedAttempt || reusedWasmAttempt || reusedCommit);
    const hasValidWasmAttempt =
        reusedWasmAttempt === '' ||
        (REUSE_POSITIVE_INT_PATTERN.test(reusedWasmAttempt) && Number(reusedWasmAttempt) <= Number(reusedAttempt));
    const hasValidReuse =
        REUSE_POSITIVE_INT_PATTERN.test(reusedRunId) &&
        REUSE_POSITIVE_INT_PATTERN.test(reusedAttempt) &&
        hasValidWasmAttempt &&
        REUSE_SHA_PATTERN.test(reusedCommit);
    if (hasAnyReuseOutput && (!hasValidReuse || event !== 'pull_request' || verifiedTree || docsOnly || desktopOnly)) {
        throw new Error('Incomplete changed-area job selection');
    }
    if (
        wasmCacheHit &&
        (docsOnly || desktopOnly || jobs.has('build_wasm') || (event !== 'pull_request' && !(event === 'push' && verifiedTree)))
    ) {
        throw new Error('Incomplete changed-area job selection');
    }
    const reusedBaseline = hasValidReuse && event === 'pull_request' && !verifiedTree && !docsOnly && !desktopOnly;
    const wasmBypassed = wasmCacheHit || (reusedBaseline && reusedWasmAttempt !== '');
    const nativeFocusOnly =
        desktopFocus &&
        !verifiedTree &&
        !docsOnly &&
        !desktopOnly &&
        !reusedBaseline &&
        jobs.has('rust') &&
        [...jobs].every(
            (job) => job === 'publication_policy' || job === 'rust' || job === 'scan_cleanup_catastrophe' || job === 'desktop_native',
        );
    const coreJobs = verifiedTree
        ? wasmCacheHit || desktopFocus
            ? []
            : ['build_wasm']
        : docsOnly
          ? ['lint']
          : desktopOnly
            ? ['desktop_native']
            : nativeFocusOnly
              ? ['rust']
              : reusedBaseline
                ? []
                : ['lint', 'typecheck', 'unit_app', 'unit'];
    const catastropheRequired = jobs.has('rust') && outputs.rust_catastrophe !== 'false';
    const verifiedTreeCatastropheValid =
        !verifiedTree ||
        ((outputs.rust_catastrophe === 'true' || outputs.rust_catastrophe === 'false') &&
            jobs.has('scan_cleanup_catastrophe') === (outputs.rust_catastrophe === 'true'));
    const expectedClosureSize = wasmBypassed
        ? finalizeSelectedJobs(new Set([...jobs, 'build_wasm'])).filter((job) => job !== 'build_wasm').length
        : finalizeSelectedJobs(jobs).length;
    const reusedForbiddenJobs = reusedWasmAttempt !== '' ? REUSABLE_BASELINE_JOBS : ['lint', 'typecheck', 'unit_app', 'unit'];
    if (
        jobs.has('publication_policy') !== publicationRequired ||
        (!verifiedTree && jobs.has('scan_cleanup_catastrophe') !== catastropheRequired) ||
        !verifiedTreeCatastropheValid ||
        coreJobs.some((job) => !jobs.has(job)) ||
        (reusedBaseline && reusedForbiddenJobs.some((job) => jobs.has(job))) ||
        expectedClosureSize !== jobs.size ||
        (verifiedTree && (docsOnly || event !== 'push' || [...jobs].some((job) => !VERIFIED_TREE_ALLOWED_JOBS.has(job)))) ||
        (docsOnly && jobs.size !== 1 + Number(publicationRequired)) ||
        (desktopOnly && (docsOnly || verifiedTree || jobs.size !== 1 + Number(publicationRequired))) ||
        (fullRunEvent && jobs.size !== ALL_GATED_JOBS.length)
    ) {
        throw new Error('Incomplete changed-area job selection');
    }

    const browserEsbuildShards = JSON.parse(outputs.browser_esbuild_shards ?? 'null');
    const browserNuxtShards = JSON.parse(outputs.browser_nuxt_shards ?? 'null');
    const unitAppShards = outputs.unit_app_shards !== undefined ? JSON.parse(outputs.unit_app_shards) : undefined;
    const legacyBrowserShards = outputs.browser_shards !== undefined ? JSON.parse(outputs.browser_shards) : undefined;

    validateRequiredMatrices(
        jobs,
        JSON.parse(outputs.lanes ?? 'null'),
        JSON.parse(outputs.browser_specs ?? 'null'),
        listRequiredElectronE2ELanes(),
        JSON.parse(outputs.rust_crates ?? '[]'),
        JSON.parse(outputs.rust_shards ?? 'null'),
        unitAppShards,
        legacyBrowserShards,
        JSON.parse(outputs.rust_proved_shards ?? 'null'),
        verifiedTree,
        browserEsbuildShards,
        browserNuxtShards,
    );

    if (outputs.desktop_crates !== undefined) {
        const desktopCrates = JSON.parse(outputs.desktop_crates);
        if (
            !isUniqueSubset(desktopCrates, CANONICAL_DESKTOP_CRATES) ||
            (desktopCrates.length > 0 && ((event !== 'pull_request' && event !== 'push') || !jobs.has('desktop_native')))
        ) {
            throw new Error('Invalid desktop_native crate selection');
        }
    }

    /** @type {TDesktopScope} */
    let desktopScope = jobs.has('desktop_native') ? 'full' : 'none';
    if (outputs.desktop_scope !== undefined) {
        const rawScope = outputs.desktop_scope;
        if (rawScope !== 'none' && rawScope !== 'neutral' && rawScope !== 'full') {
            throw new Error('Invalid desktop_native scope selection');
        }
        if (jobs.has('desktop_native') ? rawScope === 'none' : rawScope !== 'none') {
            throw new Error('Invalid desktop_native scope selection');
        }
        if (rawScope === 'neutral' && event !== 'pull_request') {
            throw new Error('Invalid desktop_native scope selection');
        }
        desktopScope = rawScope;
    }
    let desktopWindowsExeRequired = jobs.has('desktop_native');
    if (outputs.desktop_windows_exe !== undefined) {
        if (outputs.desktop_windows_exe !== 'true' && outputs.desktop_windows_exe !== 'false') {
            throw new Error('Invalid desktop_native Windows exe selection');
        }
        desktopWindowsExeRequired = outputs.desktop_windows_exe === 'true';
        if (
            (!jobs.has('desktop_native') && desktopWindowsExeRequired) ||
            (jobs.has('desktop_native') && desktopScope === 'full' && !desktopWindowsExeRequired)
        ) {
            throw new Error('Invalid desktop_native Windows exe selection');
        }
    }
    if (outputs.desktop_matrix !== undefined) {
        const desktopMatrix = JSON.parse(outputs.desktop_matrix);
        const expectedDesktopMatrix = expandDesktopNativeMatrix(jobs.has('desktop_native'), desktopScope);
        if (!isDeepStrictEqual(desktopMatrix, expectedDesktopMatrix)) {
            throw new Error('Invalid desktop_native matrix selection');
        }
    }

    const esbuildBrowserRequired = Array.isArray(browserEsbuildShards) && browserEsbuildShards.length > 0;
    const nuxtBrowserRequired = Array.isArray(browserNuxtShards) && browserNuxtShards.length > 0;
    const nativeCacheHitRaw = outputs.native_cache_hit;
    if (nativeCacheHitRaw !== undefined && nativeCacheHitRaw !== 'true' && nativeCacheHitRaw !== 'false') {
        throw new Error('Incomplete changed-area job selection');
    }
    const nativeCacheHit = nativeCacheHitRaw === 'true';
    const rejected = CANONICAL_JOB_ORDER.flatMap((job) => {
        if (job === 'browser_integration') {
            /** @type {string[]} */
            const failures = [];
            const esbuildResult = needs.browser_integration_esbuild?.result ?? 'missing';
            if (!(esbuildResult === 'success' || (esbuildResult === 'skipped' && !esbuildBrowserRequired))) {
                failures.push(`browser_integration_esbuild: ${esbuildResult}`);
            }
            const nuxtResult = needs.browser_integration?.result ?? 'missing';
            if (!(nuxtResult === 'success' || (nuxtResult === 'skipped' && !nuxtBrowserRequired))) {
                failures.push(`browser_integration: ${nuxtResult}`);
            }
            return failures;
        }
        if (job === 'desktop_native') {
            /** @type {string[]} */
            const failures = [];
            const nativeResult = needs.desktop_native?.result ?? 'missing';
            if (!(nativeResult === 'success' || (nativeResult === 'skipped' && !jobs.has('desktop_native')))) {
                failures.push(`desktop_native: ${nativeResult}`);
            }
            const winExeResult = needs.desktop_native_windows_exe?.result ?? 'missing';
            if (!(winExeResult === 'success' || (winExeResult === 'skipped' && !desktopWindowsExeRequired))) {
                failures.push(`desktop_native_windows_exe: ${winExeResult}`);
            }
            return failures;
        }
        const result = needs[job]?.result ?? 'missing';
        return result === 'success' || (result === 'skipped' && !jobs.has(job)) ? [] : [`${job}: ${result}`];
    });
    const nativeBuildResult = needs.build_native_linux?.result ?? 'missing';
    const nativeBuildValid = jobs.has('strict_build')
        ? nativeBuildResult === 'success' || (nativeBuildResult === 'skipped' && nativeCacheHit)
        : nativeBuildResult === 'skipped' || nativeBuildResult === 'success';
    if (!nativeBuildValid) {
        rejected.push(`build_native_linux: ${nativeBuildResult}`);
    }
    if (rejected.length > 0) {
        throw new Error(`Required CI gates did not pass:\n${rejected.join('\n')}`);
    }
}

/** @type {IRustTestSelection} An empty crate list selects the entire workspace. */
const fullRustTests = { rust_crates: [], rust_catastrophe: true };

/** @typedef {{name: string, manifest_path: string, dependencies: {path?: string | null}[]}} ICargoWorkspacePackage */

/** @returns {ICargoWorkspacePackage[]} */
function readCargoWorkspace() {
    const metadata = execFileSync(
        'cargo',
        ['metadata', '--manifest-path', 'native/Cargo.toml', '--locked', '--offline', '--no-deps', '--format-version', '1'],
        { encoding: 'utf8' },
    );
    return JSON.parse(metadata).packages;
}

/** @param {string[]} files @param {() => ICargoWorkspacePackage[]} loadWorkspace @returns {IRustTestSelection} */
function selectRustTests(files, loadWorkspace) {
    const rustRelevantFiles = files.filter(
        (file) => !matchesAny(file, [...NATIVE_FUZZ_PATTERNS, ...DESKTOP_NATIVE_PATTERNS]) && file !== OCR_QUALITY_CORPUS_FIXTURE,
    );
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

    const membersByDir = new Map(packages.map((member) => [path.resolve(path.dirname(member.manifest_path)), member]));
    const membersByRelDir = new Map(
        packages.map((member) => [normalizePath(path.relative(process.cwd(), path.dirname(member.manifest_path))), member]),
    );
    /** @type {Map<string, Set<ICargoWorkspacePackage>>} */
    const dependentsByDir = new Map();
    for (const member of packages) {
        for (const dependency of member.dependencies) {
            if (!dependency.path) {
                continue;
            }
            const depDir = path.resolve(path.dirname(member.manifest_path), dependency.path);
            const dependents = dependentsByDir.get(depDir) ?? new Set();
            dependents.add(member);
            dependentsByDir.set(depDir, dependents);
        }
    }

    /** @type {Set<string>} */
    const visitedDirs = new Set();
    /** @type {string[]} */
    const queue = [];
    /** @type {Set<string>} */
    const crates = new Set();
    for (const file of nativeFiles) {
        const member = membersByRelDir.get(file.split('/').slice(0, 2).join('/'));
        if (!member) {
            return fullRustTests;
        }
        const dir = path.resolve(path.dirname(member.manifest_path));
        if (!visitedDirs.has(dir)) {
            visitedDirs.add(dir);
            queue.push(dir);
        }
    }
    while (queue.length > 0) {
        const currentDir = queue.pop();
        if (!currentDir) {
            continue;
        }
        const member = membersByDir.get(currentDir);
        if (member) {
            crates.add(member.name);
        }
        for (const dependent of dependentsByDir.get(currentDir) ?? []) {
            const depDir = path.resolve(path.dirname(dependent.manifest_path));
            if (!visitedDirs.has(depDir)) {
                visitedDirs.add(depDir);
                queue.push(depDir);
            }
        }
    }

    return { rust_crates: [...crates].sort(), rust_catastrophe: crates.has('evb-scan-cleanup') };
}

/** @param {string[] | null} files @param {IClassifyOptions} [options] @returns {IChangedAreaSelection} */
export function classifyChangedFiles(files, options = {}) {
    const event = options.event ?? '';
    const fullRunEvent = event === 'workflow_dispatch' || event === 'schedule';
    const desktopFocus = !fullRunEvent && options.desktopFocus === true;
    const includePublicationPolicy = event === 'pull_request' || event === 'push';
    const normalizedFiles = files?.map(normalizePath).filter(Boolean);
    const docsOnly =
        !fullRunEvent &&
        options.verifiedTree !== true &&
        Boolean(normalizedFiles?.length && normalizedFiles.every((file) => matchesAny(file, DOCS_PATTERNS) && isDocsPath(file)));
    if (docsOnly) {
        const selected = new Set(['lint']);
        if (includePublicationPolicy) {
            selected.add('publication_policy');
        }
        return {
            ...fullRustTests,
            rust_proved_shards: [],
            rust_shards: [],
            browser_specs: [],
            desktop_crates: [],
            desktop_scope: 'none',
            desktop_windows_exe: false,
            docsOnly,
            ...(desktopFocus ? { desktopFocus } : {}),
            fallback_reasons: [],
            lanes: [],
            packaged_smoke: false,
            reusedBaseline: null,
            selected: finalizeSelectedJobs(selected),
            verifiedTree: false,
            wasmCacheHit: false,
        };
    }

    const desktopOnly =
        !fullRunEvent &&
        options.verifiedTree !== true &&
        Boolean(
            normalizedFiles?.some((file) => matchesAny(file, DESKTOP_NATIVE_PATTERNS)) &&
            normalizedFiles.every((file) => isDocsPath(file) || matchesAny(file, DESKTOP_NATIVE_PATTERNS)),
        );
    if (desktopOnly) {
        const selected = new Set(['desktop_native']);
        if (includePublicationPolicy) {
            selected.add('publication_policy');
        }
        const desktopScope = selectDesktopScope(normalizedFiles ?? null, {
            event,
            desktopSelected: true,
            fellBackToAll: false,
            readFile: options.readFile,
            prBody: options.prBody,
            prLabels: options.prLabels,
        });
        return {
            ...fullRustTests,
            rust_proved_shards: [],
            rust_shards: [],
            browser_specs: [],
            desktop_crates: selectDesktopCrates(normalizedFiles ?? null, event, true, false),
            ...desktopScope,
            docsOnly,
            desktopOnly,
            ...(desktopFocus ? { desktopFocus } : {}),
            fallback_reasons: [],
            lanes: [],
            packaged_smoke: false,
            reusedBaseline: null,
            selected: finalizeSelectedJobs(selected),
            verifiedTree: false,
            wasmCacheHit: false,
        };
    }

    // Under DESKTOP_FOCUS (EVB Viewer Next parity programme), edits confined to
    // native/ Rust sources (optionally paired with desktop/ or docs/) run only
    // publication_policy, Rust tests (+ scan_cleanup_catastrophe when relevant),
    // and desktop_native when desktop/ changed. Android, web/WASM, and Electron
    // lanes stay off per-push and run on their own source changes, daily on
    // main (`schedule` + `ci-nightly.yml`), and in full before Stable releases.
    const isNativeFocusCodeFile = (/** @type {string} */ file) =>
        !isDocsPath(file) &&
        !matchesAny(file, DESKTOP_NATIVE_PATTERNS) &&
        !matchesAny(file, NATIVE_FUZZ_PATTERNS) &&
        matchesAny(file, ['native/**', ...RUST_WORKSPACE_PATTERNS]);
    const nativeOnlyFocus =
        desktopFocus &&
        options.verifiedTree !== true &&
        Boolean(
            normalizedFiles?.length &&
            normalizedFiles.some((file) => isNativeFocusCodeFile(file)) &&
            normalizedFiles.every(
                (file) =>
                    isDocsPath(file) ||
                    matchesAny(file, DESKTOP_NATIVE_PATTERNS) ||
                    matchesAny(file, NATIVE_FUZZ_PATTERNS) ||
                    matchesAny(file, ['native/**', ...RUST_WORKSPACE_PATTERNS]),
            ),
        );
    if (nativeOnlyFocus && normalizedFiles) {
        const selected = new Set(['rust']);
        if (includePublicationPolicy) {
            selected.add('publication_policy');
        }
        const hasDesktopFiles = normalizedFiles.some((file) => matchesAny(file, DESKTOP_NATIVE_PATTERNS));
        if (hasDesktopFiles) {
            selected.add('desktop_native');
        }
        const rustTests =
            event === 'pull_request' ? selectRustTests(normalizedFiles, options.readCargoWorkspace ?? readCargoWorkspace) : fullRustTests;
        if (rustTests.rust_catastrophe) {
            selected.add('scan_cleanup_catastrophe');
        }
        const finalSelected = finalizeSelectedJobs(selected);
        const desktopScope = selectDesktopScope(normalizedFiles, {
            event,
            desktopSelected: hasDesktopFiles,
            fellBackToAll: false,
            readFile: options.readFile,
            prBody: options.prBody,
            prLabels: options.prLabels,
        });
        return {
            ...rustTests,
            rust_proved_shards: [],
            rust_shards: expandRustShardMatrix(true, rustTests.rust_crates),
            browser_specs: [],
            desktop_crates: selectDesktopCrates(normalizedFiles, event, hasDesktopFiles, false),
            ...desktopScope,
            docsOnly: false,
            desktopFocus: true,
            fallback_reasons: [],
            lanes: [],
            packaged_smoke: false,
            reusedBaseline: null,
            selected: finalSelected,
            verifiedTree: false,
            wasmCacheHit: false,
        };
    }

    const availableLanes = options.lanes ?? listRequiredElectronE2ELanes();
    const allLaneNames = availableLanes.map((lane) => lane.name).sort();

    if (fullRunEvent) {
        return {
            ...fullRustTests,
            rust_proved_shards: [],
            rust_shards: expandRustShardMatrix(true, []),
            browser_specs: listBrowserSpecs(),
            desktop_crates: [],
            desktop_scope: 'full',
            desktop_windows_exe: true,
            docsOnly,
            fallback_reasons: [],
            lanes: allLaneNames,
            packaged_smoke: false,
            reusedBaseline: null,
            selected: [...ALL_GATED_JOBS],
            verifiedTree: false,
            wasmCacheHit: false,
        };
    }

    if (options.verifiedTree === true) {
        const mergedSelection = classifyChangedFiles(files, { lanes: availableLanes, desktopFocus });
        const needsVerifiedWasm = !desktopFocus || mergedSelection.selected.includes('build_wasm');
        const bypassVerifiedWasm = event === 'push' && options.wasmCacheHit === true;
        const selected = new Set(!needsVerifiedWasm || bypassVerifiedWasm ? [] : ['build_wasm']);
        if (includePublicationPolicy) {
            selected.add('publication_policy');
        }
        /** @type {string[]} */
        let rustCrates = [];
        /** @type {IRustShard[]} */
        let rustShards = [];
        /** @type {string[]} */
        let rustProvedShards = [];
        let rustCatastrophe = false;
        // A passing PR runs the transitive reverse-dependency Rust closure for
        // its changed crates. On a verified tree, require only that same closure
        // minus shards already identically proved by the PR run, and fall back
        // to the full matrix when workspace/dependency files changed so main's
        // Rust dependency cache stays warm.
        if (mergedSelection.selected.includes('rust')) {
            const reuseAllowed =
                Array.isArray(normalizedFiles) &&
                !normalizedFiles.some((file) => matchesAny(file, RUST_WORKSPACE_PATTERNS) && !matchesAny(file, DESKTOP_NATIVE_PATTERNS));
            const requiredSelection = reuseAllowed
                ? selectRustTests(normalizedFiles, options.readCargoWorkspace ?? readCargoWorkspace)
                : fullRustTests;
            rustCrates = requiredSelection.rust_crates;
            const required = expandRustShardMatrix(true, rustCrates);
            const proof = reuseAllowed ? normalizeProvedRust(options.provedRust) : { rustShards: [], catastrophe: false };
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
            rustCatastrophe = requiredSelection.rust_catastrophe && !(reuseAllowed && proof.catastrophe === true);
            if (rustCatastrophe) {
                selected.add('scan_cleanup_catastrophe');
            }
        }
        return {
            rust_crates: rustCrates,
            rust_proved_shards: rustProvedShards,
            rust_shards: rustShards,
            rust_catastrophe: rustCatastrophe,
            browser_specs: [],
            desktop_crates: [],
            desktop_scope: 'none',
            desktop_windows_exe: false,
            docsOnly,
            ...(desktopFocus ? { desktopFocus } : {}),
            fallback_reasons: [],
            lanes: [],
            packaged_smoke: false,
            reusedBaseline: null,
            selected: finalizeSelectedJobs(selected),
            verifiedTree: true,
            wasmCacheHit: needsVerifiedWasm && bypassVerifiedWasm,
        };
    }

    const activeReusedBaseline =
        event === 'pull_request' && !docsOnly && isValidReusedBaseline(options.reusedBaseline) ? options.reusedBaseline : null;
    const activeWasmCacheHit = event === 'pull_request' && options.wasmCacheHit === true;

    const packagedSmoke =
        event === 'pull_request' &&
        (normalizedFiles?.some(
            (file) =>
                !isDocsPath(file) &&
                (file === DESKTOP_WASM_MANIFEST ||
                    matchesAny(file, BUILD_AND_PACKAGING_PATTERNS) ||
                    matchesAny(file, RELEASE_PACKAGING_VALIDATOR_PATTERNS)),
        ) ??
            true);

    /** @type {IFallbackReason[]} */
    const fallbackReasons = [];
    /** @param {string | null} file @param {string} pattern @param {string} selectedLabel */
    const recordFallback = (file, pattern, selectedLabel) => {
        fallbackReasons.push({ file, pattern, selected: selectedLabel });
    };

    /** @param {string | null} [file] @param {string} [pattern] @returns {IChangedAreaSelection} */
    const selectAll = (file = null, pattern = 'unclassified_fallback') => {
        const selected = new Set(ALL_GATED_JOBS);
        if (includePublicationPolicy) {
            selected.add('publication_policy');
        }
        return applyBaselineAndWasmCache(
            {
                ...fullRustTests,
                rust_proved_shards: [],
                rust_shards: expandRustShardMatrix(true, []),
                browser_specs: listBrowserSpecs(),
                desktop_crates: [],
                desktop_scope: 'full',
                desktop_windows_exe: true,
                docsOnly,
                fallback_reasons: [...fallbackReasons, { file, pattern, selected: 'all_gated_jobs' }],
                lanes: allLaneNames,
                packaged_smoke: packagedSmoke,
                reusedBaseline: null,
                selected: finalizeSelectedJobs(selected),
                verifiedTree: false,
                wasmCacheHit: false,
            },
            activeReusedBaseline,
            event,
            activeWasmCacheHit,
        );
    };

    if (!normalizedFiles) {
        return selectAll(null, 'null_file_list');
    }

    const testsOnly = normalizedFiles.every((file) => isDocsPath(file) || (file.startsWith('tests/') && file.endsWith('.test.ts')));
    const fileExists = options.fileExists ?? ((file) => statSync(file, { throwIfNoEntry: false })?.isFile() ?? false);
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

        // Checked before RUST_WORKSPACE_PATTERNS (`**/Cargo.*`): desktop/ shares
        // no Cargo graph with native/.
        if (matchesAny(file, DESKTOP_NATIVE_PATTERNS)) {
            selected.add('desktop_native');
            continue;
        }
        if (matchesAny(file, DESKTOP_NATIVE_INPUT_PATTERNS)) {
            selected.add('desktop_native');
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

        // Android-native changes enter their own lanes before generic product mapping.
        // Shared runtime and WASM changes are verified daily in ci-nightly.yml
        // (nightly_android_build + nightly_android_e2e) and release.yml instead of
        // gating every non-Android PR on an 18-minute Android build/emulator tail.
        if (matchesAny(file, ANDROID_PATTERNS)) {
            addJobs(selected, ['android_build', 'android_e2e']);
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
                if (ELECTRON_IMPORTING_BROWSER_SPECS.some((spec) => !fileExists(spec))) {
                    return selectAll(file, 'browser_imported_electron_missing_spec');
                }
                addJobs(selected, PRODUCT_JOBS);
                for (const lane of allLaneNames) {
                    selectedLanes.add(lane);
                }
                for (const spec of ELECTRON_IMPORTING_BROWSER_SPECS) {
                    selectedBrowserSpecs.add(spec);
                }
                recordFallback(file, 'BROWSER_IMPORTED_ELECTRON_FILES', 'all_electron_lanes_and_electron_importing_browser_specs');
            } else if (matchesChangedAreaPattern(file, 'electron/features/ocr/**')) {
                const isPublicSurface =
                    matchesChangedAreaPattern(file, 'electron/features/ocr/public*') ||
                    matchesChangedAreaPattern(file, 'electron/features/ocr/public/**') ||
                    file === 'electron/features/ocr/mainBindings.ts';
                const ocrLanes = isPublicSurface
                    ? ['e2e-annotations', 'e2e-documents', 'e2e-save', 'e2e-smoke']
                    : ['e2e-annotations', 'e2e-smoke'];
                if (ocrLanes.some((lane) => !allLaneNames.includes(lane))) {
                    return selectAll(file, 'scoped_electron_ocr_missing_lane');
                }
                addJobs(selected, ['strict_build', 'electron_e2e', 'native_pdf_integration']);
                for (const lane of ocrLanes) {
                    selectedLanes.add(lane);
                }
            } else if (matchesChangedAreaPattern(file, 'electron/features/scan-cleanup/**')) {
                const isSharedSurface =
                    matchesChangedAreaPattern(file, 'electron/features/scan-cleanup/public/**') ||
                    matchesChangedAreaPattern(file, 'electron/features/scan-cleanup/engine/**');
                const scanLanes = isSharedSurface
                    ? ['e2e-annotations', 'e2e-documents', 'e2e-scan-cleanup', 'e2e-smoke']
                    : ['e2e-scan-cleanup', 'e2e-smoke'];
                if (scanLanes.some((lane) => !allLaneNames.includes(lane))) {
                    return selectAll(file, 'scoped_electron_scan_cleanup_missing_lane');
                }
                addJobs(
                    selected,
                    isSharedSurface
                        ? ['strict_build', 'electron_e2e', 'native_pdf_integration', 'scan_cleanup_oracles']
                        : ['strict_build', 'electron_e2e', 'scan_cleanup_oracles'],
                );
                for (const lane of scanLanes) {
                    selectedLanes.add(lane);
                }
            } else if (matchesChangedAreaPattern(file, 'electron/features/djvu/**')) {
                const isPublicSurface =
                    matchesChangedAreaPattern(file, 'electron/features/djvu/public*') || file === 'electron/features/djvu/mainBindings.ts';
                const djvuLanes = isPublicSurface
                    ? ['e2e-documents', 'e2e-save', 'e2e-smoke', 'e2e-viewer']
                    : ['e2e-documents', 'e2e-smoke'];
                if (djvuLanes.some((lane) => !allLaneNames.includes(lane))) {
                    return selectAll(file, 'scoped_electron_djvu_missing_lane');
                }
                addJobs(selected, ['strict_build', 'electron_e2e', 'native_pdf_integration']);
                for (const lane of djvuLanes) {
                    selectedLanes.add(lane);
                }
            } else {
                addJobs(selected, DESKTOP_PRODUCT_JOBS);
                for (const lane of allLaneNames) {
                    selectedLanes.add(lane);
                }
                recordFallback(file, 'DESKTOP_ELECTRON_PATTERNS', 'all_electron_lanes');
            }
            matched = true;
        }

        if (matchesChangedAreaPattern(file, 'packages/scan-cleanup/**') && !SHARED_SCAN_CLEANUP_PACKAGE_FILES.has(file)) {
            const scanLanes = ['e2e-scan-cleanup', 'e2e-smoke'];
            if (scanLanes.some((lane) => !allLaneNames.includes(lane)) || SCAN_CLEANUP_BROWSER_SPECS.some((spec) => !fileExists(spec))) {
                return selectAll(file, 'scoped_scan_cleanup_package_missing_target');
            }
            addJobs(selected, ['strict_build', 'electron_e2e', 'browser_integration', 'scan_cleanup_oracles']);
            for (const lane of scanLanes) {
                selectedLanes.add(lane);
            }
            for (const spec of SCAN_CLEANUP_BROWSER_SPECS) {
                selectedBrowserSpecs.add(spec);
            }
            matched = true;
        } else if (matchesAny(file, [...PRODUCT_PATTERNS, ...BUILD_AND_PACKAGING_PATTERNS])) {
            addJobs(selected, PRODUCT_JOBS);
            selectAllRealAppTests();
            recordFallback(
                file,
                matchesAny(file, PRODUCT_PATTERNS) ? 'PRODUCT_PATTERNS' : 'BUILD_AND_PACKAGING_PATTERNS',
                'all_real_app_tests',
            );
            matched = true;
        }

        if (matchesAny(file, RELEASE_PACKAGING_VALIDATOR_PATTERNS)) {
            addJobs(selected, ['strict_build', 'native_pdf_integration']);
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
            if (desktopFocus) {
                selected.add('rust');
            } else {
                addJobs(selected, ['rust', ...PRODUCT_JOBS, 'scan_cleanup_oracles']);
                selectAllRealAppTests();
                recordFallback(file, 'NATIVE_PATTERNS', 'all_real_app_tests');
            }
            matched = true;
        }

        if (matchesAny(file, [...SCAN_CLEANUP_PATTERNS, ...WASM_ARTIFACT_PATTERNS])) {
            if (!desktopFocus || !file.startsWith('native/')) {
                selected.add('scan_cleanup_oracles');
            }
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
            selected.add('windows_atomic_pdf_replacement');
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
    const desktopScope = selectDesktopScope(normalizedFiles, {
        event,
        desktopSelected: finalSelected.includes('desktop_native'),
        fellBackToAll: false,
        readFile: options.readFile,
        prBody: options.prBody,
        prLabels: options.prLabels,
    });
    return applyBaselineAndWasmCache(
        {
            ...rustTests,
            rust_proved_shards: [],
            rust_shards: expandRustShardMatrix(finalSelected.includes('rust'), rustTests.rust_crates),
            browser_specs:
                allBrowserSpecsRequired || (event !== 'pull_request' && selected.has('browser_integration'))
                    ? listBrowserSpecs()
                    : [...selectedBrowserSpecs].sort(),
            desktop_crates: selectDesktopCrates(normalizedFiles, event, finalSelected.includes('desktop_native'), false),
            ...desktopScope,
            docsOnly,
            ...(desktopFocus ? { desktopFocus } : {}),
            fallback_reasons: fallbackReasons,
            lanes: [...selectedLanes].sort(),
            packaged_smoke: packagedSmoke,
            reusedBaseline: null,
            selected: finalSelected,
            verifiedTree: false,
            wasmCacheHit: false,
        },
        activeReusedBaseline,
        event,
        activeWasmCacheHit,
    );
}

/** @param {string[] | null} files @param {IClassifyOptions} [options] @returns {ILocalPrelandPlan} */
export function selectLocalPrelandChecks(files, options = {}) {
    const lanes = options.lanes ?? listRequiredElectronE2ELanes();
    const ciSelection = classifyChangedFiles(files, { ...options, lanes, event: 'pull_request', verifiedTree: false });
    const jobs = new Set(ciSelection.selected);
    const sortedBrowserSpecs = ciSelection.browser_specs;
    const sortedElectronLanes = ciSelection.lanes;
    const needsRust = jobs.has('rust');
    const needsDesktopNative = jobs.has('desktop_native');
    const needsNativeIntegration = jobs.has('native_pdf_integration');
    const needsScanCleanupOracles = jobs.has('scan_cleanup_oracles');
    const needsScanCleanupCatastrophe = jobs.has('scan_cleanup_catastrophe');
    const needsLanding = jobs.has('landing');
    const needsAndroidBuild = jobs.has('android_build');
    const needsAndroidE2E = jobs.has('android_e2e');
    const needsWindowsGate = jobs.has('windows_atomic_pdf_replacement');
    const needsDesktopBuild = jobs.has('strict_build');
    const normalizedFiles = files?.map(normalizePath).filter((file) => Boolean(file) && !isDocsPath(file)) ?? [];
    const needsWindowsPackaging = Boolean(
        ciSelection.packaged_smoke ||
        normalizedFiles.some((file) =>
            matchesAny(file, [
                ...BUILD_AND_PACKAGING_PATTERNS,
                ...RELEASE_PACKAGING_VALIDATOR_PATTERNS,
                'native/windows-job-launcher/**',
                'electron/**',
            ]),
        ),
    );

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
        // unit-scripts loads the staged public/wasm files (CLI renderers, import contracts), so a
        // pinned prebuilt bump must be restaged before it runs, as CI does.
        sortedUnitProjects.some((project) => project !== 'unit-policy');
    const shouldRecommendLinuxHost = jobs.has('browser_integration') || jobs.has('electron_e2e') || needsDesktopBuild || needsRust;

    /** @type {{host: string, gates: string[]}[]} */
    const requiredHostGates = [];
    if (jobs.has('windows_atomic_pdf_replacement')) {
        requiredHostGates.push({ host: 'windows', gates: ['windows_atomic_pdf_replacement'] });
    }
    const allRequiredElectronLanes = jobs.has('electron_e2e') && sortedElectronLanes.length === lanes.length;
    if (allRequiredElectronLanes) {
        requiredHostGates.push({ host: 'macos', gates: ['e2e-smoke', 'e2e-large-pdf', 'e2e-visible-window', 'e2e-exact-pdf'] });
    } else {
        const macOsNightlyLanes = ['large-pdf', 'visible-window', 'exact-pdf'].filter((lane) =>
            normalizedFiles.some((file) => file.startsWith(`tests/e2e/electron/nightly/${lane}/`)),
        );
        if (macOsNightlyLanes.length > 0) {
            requiredHostGates.push({ host: 'macos', gates: macOsNightlyLanes.map((lane) => `e2e-${lane}`) });
        }
    }
    if (allRequiredElectronLanes || normalizedFiles.some((file) => file.startsWith('tests/e2e/electron/nightly/search/'))) {
        requiredHostGates.push({ host: 'linux', gates: ['e2e-search'] });
    }

    validateRequiredMatrices(jobs, expandElectronE2ELaneMatrix(sortedElectronLanes), sortedBrowserSpecs, lanes);

    /** @type {string[]} */
    const commands = [];
    if ((normalizedFiles.length > 0 || files === null) && ciSelection.desktopOnly !== true) {
        commands.push('pnpm run lint && pnpm run typecheck');
    }
    const needsFixtureCodec =
        sortedUnitProjects.some((project) => project !== 'unit-policy') ||
        needsNativeIntegration ||
        needsScanCleanupOracles ||
        sortedBrowserSpecs.length > 0 ||
        sortedElectronLanes.length > 0;
    if (needsFixtureCodec) {
        commands.push('pnpm run build:fixture-codec');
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
            // Process-identity tests query the native supervisor, as CI's unit jobs do.
            preparation.push('node scripts/build-native-tool.mjs --all');
            preparation.push('pnpm run build:electron');
        }
        commands.push([...preparation, `pnpm exec vitest run ${projectFlags}`].join(' && '));
    }
    if (needsElectronBundleStaticIntegrity) {
        commands.push('pnpm run test:electron-bundle-static-integrity');
    }
    if (normalizedFiles.some((file) => matchesAny(file, ANDROID_PATTERNS))) {
        commands.push('pnpm run android:test');
    }
    if (needsRust) {
        commands.push('pnpm run lint:rust && pnpm run test:rust');
    }
    if (needsDesktopNative) {
        commands.push(DESKTOP_NATIVE_LOCAL_CHECK);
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
        commands.push(`node scripts/ensure-wasm-artifacts.mjs && node scripts/run-browser-integration.mjs ${specArgs}`);
    }
    for (const laneName of sortedElectronLanes) {
        commands.push(`bash scripts/test-electron-e2e-headless.sh --no-build ${laneName}`);
    }

    return {
        unit_projects: sortedUnitProjects,
        browser_specs: sortedBrowserSpecs,
        electron_lanes: sortedElectronLanes,
        selected_ci_jobs: ciSelection.selected,
        packaged_smoke: ciSelection.packaged_smoke,
        needs_wasm: needsWasm,
        needs_rust: needsRust,
        rust_crates: ciSelection.rust_crates,
        needs_desktop_native: needsDesktopNative,
        needs_desktop_build: needsDesktopBuild,
        needs_native_integration: needsNativeIntegration,
        needs_scan_cleanup_oracles: needsScanCleanupOracles,
        needs_scan_cleanup_catastrophe: needsScanCleanupCatastrophe,
        needs_landing: needsLanding,
        needs_android_build: needsAndroidBuild,
        needs_android_e2e: needsAndroidE2E,
        needs_windows_gate: needsWindowsGate,
        needs_windows_packaging: needsWindowsPackaging,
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
    return execFileSync('git', arguments_, { encoding: 'utf8' }).split('\0').filter(Boolean);
}

/** @param {{base?: string | undefined, head?: string | undefined, includeWorktree?: boolean}} options @returns {string[] | null} */
export function getChangedFiles({ base, head, includeWorktree = false }) {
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
        return statSync(gitBash, { throwIfNoEntry: false })?.isFile() ? gitBash : 'bash';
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
        return { ok: true, exitCode: 0, completed, failedCommand: null };
    }

    for (let index = 0; index < plan.commands.length; index += 1) {
        const command = plan.commands[index] ?? '';
        stdout(`[local-preland ${index + 1}/${plan.commands.length}] ${command}\n`);
        const exitCode = runCommand(command);
        if (exitCode !== 0) {
            stderr(`[local-preland failed] (${exitCode}) ${command}\n`);
            return { ok: false, exitCode, completed, failedCommand: command };
        }
        completed.push(command);
    }

    stdout(`Local preland: ${completed.length}/${plan.commands.length} command(s) passed.\n`);
    return { ok: true, exitCode: 0, completed, failedCommand: null };
}

/** @param {{argv?: string[], outputFile?: string | undefined}} options @returns {IChangedAreaSelection | ILocalPrelandPlan} */
export function runChangedAreaClassifier({ argv = process.argv.slice(2), outputFile = process.env.GITHUB_OUTPUT } = {}) {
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
    if (event !== 'workflow_dispatch' && event !== 'schedule') {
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
        reusedRunId && reusedAttempt && reusedCommit
            ? { runId: reusedRunId, attempt: reusedAttempt, wasmAttempt: reusedWasmAttempt, commit: reusedCommit }
            : null;
    const wasmCacheHit = readSingleArg(argv, 'wasm-cache-hit') === 'true';
    const desktopFocus = (readSingleArg(argv, 'desktop-focus') ?? process.env.EVB_CI_DESKTOP_FOCUS ?? 'false') === 'true';

    const provedRust = isVerifiedTree ? parseProvedRustArg(readSingleArg(argv, 'proved-rust')) : null;
    const prBody = readSingleArg(argv, 'pr-body') ?? process.env.PR_BODY ?? '';
    /** @type {string[]} */
    let prLabels = [];
    const rawPrLabels = readSingleArg(argv, 'pr-labels') ?? process.env.PR_LABELS_JSON ?? '';
    if (rawPrLabels) {
        try {
            const parsed = JSON.parse(rawPrLabels);
            if (Array.isArray(parsed)) {
                prLabels = parsed.filter((entry) => typeof entry === 'string');
            }
        } catch {
            prLabels = [];
        }
    }

    const selection = classifyChangedFiles(files, {
        event,
        ...(process.env.GITHUB_REF ? { ref: process.env.GITHUB_REF } : {}),
        desktopFocus,
        prBody,
        prLabels,
        provedRust,
        reusedBaseline: isValidReusedBaseline(reusedBaselineCandidate) ? reusedBaselineCandidate : null,
        verifiedTree: isVerifiedTree,
        wasmCacheHit,
    });
    const { docsOnly, desktopOnly = false, desktopFocus: activeDesktopFocus = false, reusedBaseline, ...selectionSummary } = selection;
    const splitBrowserShards = expandSplitBrowserIntegrationShards(selection.browser_specs);
    const desktopMatrix = expandDesktopNativeMatrix(selection.selected.includes('desktop_native'), selection.desktop_scope);
    const outputLines = [
        `selected=${JSON.stringify(selection.selected)}`,
        `docs_only=${JSON.stringify(docsOnly)}`,
        `desktop_only=${JSON.stringify(desktopOnly)}`,
        `desktop_focus=${JSON.stringify(activeDesktopFocus)}`,
        `verified_tree=${JSON.stringify(selection.verifiedTree)}`,
        `wasm_cache_hit=${JSON.stringify(selection.wasmCacheHit)}`,
        `lanes=${JSON.stringify(expandElectronE2ELaneMatrix(selection.lanes))}`,
        `selected_lanes=${JSON.stringify(selection.lanes)}`,
        `browser_specs=${JSON.stringify(selection.browser_specs)}`,
        `browser_shards=${JSON.stringify(expandBrowserIntegrationShardMatrix(selection.browser_specs))}`,
        `browser_esbuild_shards=${JSON.stringify(splitBrowserShards.esbuild)}`,
        `browser_nuxt_shards=${JSON.stringify(splitBrowserShards.nuxt)}`,
        `packaged_smoke=${JSON.stringify(selection.packaged_smoke)}`,
        `rust_crates=${JSON.stringify(selection.rust_crates)}`,
        `rust_shards=${JSON.stringify(selection.rust_shards)}`,
        `rust_proved_shards=${JSON.stringify(selection.rust_proved_shards)}`,
        `rust_catastrophe=${JSON.stringify(selection.rust_catastrophe)}`,
        `desktop_crates=${JSON.stringify(selection.desktop_crates)}`,
        `desktop_scope=${selection.desktop_scope}`,
        `desktop_matrix=${JSON.stringify(desktopMatrix)}`,
        `desktop_windows_exe=${JSON.stringify(selection.desktop_windows_exe)}`,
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
                ...(docsOnly ? { docsOnly } : {}),
                ...(desktopOnly ? { desktopOnly } : {}),
                ...(activeDesktopFocus ? { desktopFocus: activeDesktopFocus } : {}),
                ...(reusedBaseline ? { reusedBaseline } : {}),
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
