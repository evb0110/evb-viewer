#!/usr/bin/env node

import {appendFileSync, readFileSync, statSync} from 'node:fs';
import {execFileSync} from 'node:child_process';
import path from 'node:path';
import process from 'node:process';
import {fileURLToPath} from 'node:url';
import {listRequiredElectronE2ELanes} from '../electron-e2e-lanes.mjs';

const diffNameOnlyArguments = ['--no-renames', '--name-only', '--diff-filter=ACDMRT', '-z'];

export const ALL_GATED_JOBS = Object.freeze([
    'lint',
    'unit',
    'build_wasm',
    'rust',
    'strict_build',
    'native_pdf_integration',
    'windows_atomic_pdf_replacement',
    'browser_integration',
    'scan_cleanup_oracles',
    'landing',
    'electron_e2e',
]);

const CANONICAL_JOB_ORDER = Object.freeze(['publication_policy', ...ALL_GATED_JOBS]);

// The renderer cannot reach the native PDF writer or the Windows atomic
// replacement path, so `app/**` skips those two jobs; every other product
// path still selects them.
const APP_JOBS = Object.freeze(['build_wasm', 'strict_build', 'electron_e2e', 'browser_integration']);

const PRODUCT_JOBS = Object.freeze([...APP_JOBS, 'native_pdf_integration', 'windows_atomic_pdf_replacement']);

const STRICT_BUILD_CONSUMERS = Object.freeze(['electron_e2e', 'native_pdf_integration', 'scan_cleanup_oracles']);

const WASM_CONSUMERS = Object.freeze(['unit', 'strict_build', 'browser_integration', 'native_pdf_integration', 'scan_cleanup_oracles']);

const DOCS_PATTERNS = Object.freeze(['docs/**', '**/*.md', '.husky/**']);

const LANDING_BROWSER_ENTRY_TEST = 'tests/integration/browser/landingBrowserEntry.test.ts';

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
// scripts/build-browser-extension.mjs, which stays unclassified (fail-open).
const CHROME_EXTENSION_PATTERNS = Object.freeze(['packages/chrome-extension/**']);

const PRODUCT_PATTERNS = Object.freeze([
    'electron/**',
    'packages/**',
    'server/**',
    'public/**',
    'vendor/**',
    'resources/**',
    'build/**',
    'types/**',
    'nuxt.config.ts',
    'electron-builder.yml',
    'tests/fixtures/**',
    'tests/helpers/**',
    'tests/setup*.ts',
    'scripts/evb-mcp-proxy.mjs',
    'scripts/evb-pi-mcp-extension.mjs',
]);

const NATIVE_PATTERNS = Object.freeze([
    'native/**',
    '.cargo/**',
    'rust-toolchain.toml',
    'packages/contracts/**',
    'public/fonts/annotation/**',
    'public/pdf/standard_fonts/**',
    'tests/fixtures/electron/interop/**',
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

const SCOPED_SCRIPT_UNIT_ONLY_PATTERNS = Object.freeze([
    'scripts/release/**',
    'scripts/ci/ci-health.mjs',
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
    'scripts/check-electron-builder-asar-unpack.mjs',
    'scripts/check-electron-install.mjs',
    'scripts/check-publication-policy.mjs',
    'scripts/lib/added-checks.mjs',
    'scripts/lib/fix-chain.mjs',
    'scripts/lib/local-artifact-policy.mjs',
    'scripts/lib/sha256-file.mjs',
]);

const SCOPED_SCRIPT_BUILD_PATTERNS = Object.freeze([
    'scripts/run-build-strict.mjs',
    'scripts/build-electron.mjs',
    'scripts/check-build-warnings.mjs',
    'scripts/build-warning-allowlist.json',
    'scripts/prune-build-artifacts.mjs',
    'scripts/generateBuildArtifacts.ts',
    'scripts/sync-pdfjs-viewer-css.mjs',
    'scripts/verify-pdfjs-provenance.mjs',
    'scripts/upload-sentry-sourcemaps.mjs',
]);

const SCOPED_SCRIPT_BUILD_SMOKE_LANE = 'e2e-smoke';

const SCOPED_SCRIPT_BROWSER_PATTERNS = Object.freeze(['scripts/run-browser-integration.mjs']);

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

const SCOPED_UNIT_AND_NIGHTLY_PATTERNS = Object.freeze(['tests/e2e/electron/nightly/**', 'tests/unit/**']);

const SCOPED_BROWSER_TEST_PATTERNS = Object.freeze(['tests/integration/browser/**']);

const SHARED_WASM_TEST_FIXTURES = Object.freeze(['tests/integration/stagedWasmFixture.ts', 'tests/integration/pdfPageOpsWasmFixture.ts']);

const SCOPED_WASM_TEST_PATTERNS = Object.freeze(['tests/integration/wasm/**', ...SHARED_WASM_TEST_FIXTURES]);

const SCOPED_NATIVE_TEST_PATTERNS = Object.freeze(['tests/integration/native/**', ...SHARED_WASM_TEST_FIXTURES]);

const WASM_INTEGRATION_INPUT_PATTERNS = Object.freeze([
    ...SCOPED_WASM_TEST_PATTERNS,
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
    'electron/native-tools/**',
    'electron/image/**',
    'electron/pdf/**',
    'electron/features/page-ops/**',
    'electron/features/djvu/**',
    'electron/features/image-export/**',
    'app/platform/browser/**/*Wasm*.ts',
    'app/platform/browser-api/**/*Wasm*.ts',
    'public/wasm/**',
    'resources/wasm/**',
    'tests/fixtures/djvu/**',
    'tests/fixtures/electron/latin-ligatures/missale-1835-urbanus.jpg',
    'tests/setup.ts',
]);

const ALL_UNIT_PROJECTS = Object.freeze(['unit-core', 'unit-app', 'unit-electron', 'unit-scripts', 'unit-policy', 'integration-wasm']);

const LOCAL_PRELAND_LINUX_HOST_PATTERNS = Object.freeze([
    'app/assets/css/**',
    'app/components/toolbar/**',
    'app/modules/pdf-viewer/**',
    'app/modules/document-viewer/**',
    'app/modules/workspace-shell/components/**',
    'electron/**',
    'native/**',
    'nuxt.config.ts',
    'scripts/electron-run/**',
    'scripts/test-electron-e2e-headless.sh',
    'scripts/run-browser-integration.mjs',
]);

/** @type {readonly {patterns: readonly string[], browserSpecs?: readonly string[], electronLanes?: readonly string[]}[]} */
const LOCAL_PRELAND_AREA_RULES = Object.freeze([
    {
        patterns: [
            'app/assets/css/**',
            'app/components/toolbar/ToolbarOverflowMenu.vue',
            'app/modules/workspace-shell/components/**',
            'app/app.vue',
            'nuxt.config.ts',
        ],
        browserSpecs: [
            'tests/integration/browser/responsiveWorkspaceUi.test.ts',
            'tests/integration/browser/workspaceMenuCommandsUi.test.ts',
            'tests/integration/browser/documentStartupUi.test.ts',
            'tests/integration/browser/documentReadingViewUi.test.ts',
        ],
        electronLanes: ['e2e-viewer'],
    },
    {
        patterns: ['app/components/toolbar/ToolbarAppMenu.vue', 'app/modules/workspace-shell/menu/**'],
        browserSpecs: ['tests/integration/browser/workspaceMenuCommandsUi.test.ts', 'tests/integration/browser/documentStartupUi.test.ts'],
        electronLanes: ['e2e-smoke'],
    },
    {
        patterns: ['app/modules/pdf-viewer/**', 'app/modules/document-viewer/**'],
        browserSpecs: [
            'tests/integration/browser/documentReadingViewUi.test.ts',
            'tests/integration/browser/responsiveWorkspaceUi.test.ts',
            'tests/integration/browser/viewerInvariants.test.ts',
        ],
        electronLanes: ['e2e-viewer'],
    },
    {
        patterns: [
            '**/*optimize*',
            '**/*Optimize*',
            '**/*optimization*',
            '**/*Optimization*',
            '**/*save*',
            '**/*Save*',
            '**/*workingCopy*',
            '**/*WorkingCopy*',
            '**/*pageOps*',
            '**/*PageOps*',
            'packages/document-store/**',
        ],
        browserSpecs: [
            'tests/integration/browser/documentOptimizeSaveUi.test.ts',
            'tests/integration/browser/browserDocumentSaveUi.test.ts',
            'tests/integration/browser/documentPhysicalSourceSaveUi.test.ts',
        ],
        electronLanes: ['e2e-save'],
    },
    {
        patterns: ['**/*recovery*', '**/*Recovery*', '**/*draft*', '**/*Draft*', '**/*lease*', '**/*Lease*'],
        browserSpecs: [
            'tests/integration/browser/documentRecoveryUi.test.ts',
            'tests/integration/browser/browserDocumentCrashRecoveryUi.test.ts',
        ],
        electronLanes: ['e2e-save'],
    },
    {
        patterns: [
            'electron/features/documents/**',
            'electron/bootstrap/externalOpen.ts',
            'app/modules/workspace-shell/composables/**',
            'app/modules/workspace-shell/document-session/**',
            '**/*recent*',
            '**/*Recent*',
            '**/*bookmark*',
            '**/*Bookmark*',
            '**/*Tabs*',
        ],
        browserSpecs: ['tests/integration/browser/browserRecentFilesUi.test.ts', 'tests/integration/browser/documentStartupUi.test.ts'],
        electronLanes: ['e2e-documents'],
    },
    {
        patterns: ['electron/features/djvu/**', '**/*djvu*', '**/*Djvu*'],
        browserSpecs: ['tests/integration/browser/browserDjvuConversionUi.test.ts'],
        electronLanes: ['e2e-documents'],
    },
    {
        patterns: [
            '**/*annotation*',
            '**/*Annotation*',
            '**/*stamp*',
            '**/*Stamp*',
            '**/*highlight*',
            '**/*Highlight*',
            'electron/features/ocr/**',
            '**/*ocr*',
            '**/*Ocr*',
        ],
        browserSpecs: [
            'tests/integration/browser/documentAnnotationsUi.test.ts',
            'tests/integration/browser/documentAnnotationSaveUi.test.ts',
            'tests/integration/browser/documentOcrProgressUi.test.ts',
        ],
        electronLanes: ['e2e-annotations'],
    },
    {
        patterns: ['**/*drawing*', '**/*Drawing*', '**/*shape*', '**/*Shape*', '**/*ink*', '**/*Ink*'],
        electronLanes: ['e2e-drawing'],
    },
    {
        patterns: [
            'app/modules/scan-cleanup/**',
            'packages/scan-cleanup/**',
            'electron/features/scan-cleanup/**',
            '**/*scan-cleanup*',
            '**/*scanCleanup*',
            '**/*ScanCleanup*',
            '**/*assistant*',
            '**/*Assistant*',
        ],
        browserSpecs: ['tests/integration/browser/browserScanCleanupUi.test.ts'],
        electronLanes: ['e2e-scan-cleanup'],
    },
    {
        patterns: ['**/*search*', '**/*Search*'],
        browserSpecs: [
            'tests/integration/browser/documentSearchBoxesUi.test.ts',
            'tests/integration/browser/documentSearchHighlightsUi.test.ts',
        ],
    },
    {
        patterns: ['**/*print*', '**/*Print*'],
        browserSpecs: ['tests/integration/browser/documentPrintUi.test.ts'],
        electronLanes: ['e2e-viewer'],
    },
    {
        patterns: ['**/*settings*', '**/*Settings*'],
        browserSpecs: ['tests/integration/browser/documentSettingsUi.test.ts'],
    },
    {
        patterns: ['scripts/run-browser-integration.mjs', 'tests/integration/browser/browserIntegrationChromium.ts'],
        browserSpecs: ['tests/integration/browser/documentStartupUi.test.ts'],
    },
    {
        patterns: [
            'electron/bootstrap/**',
            'electron/main.ts',
            'electron/preload*',
            'packages/contracts/**',
            'scripts/build-electron.mjs',
            'scripts/run-build-strict.mjs',
        ],
        electronLanes: ['e2e-smoke'],
    },
]);

/** @typedef {{changed_electron_tests: Record<string, string[]>, changed_browser_tests: string[]}} IChangedRealAppTests */
/** @typedef {IChangedRealAppTests & {lanes: string[], selected: string[], verifiedTree: boolean}} IChangedAreaSelection */
/** @typedef {{event?: string, fastGateOnly?: boolean, fileExists?: (file: string) => boolean, hasBurnInChanges?: (file: string) => boolean, lanes?: Array<{directory: string, name: string}>, verifiedTree?: boolean}} IClassifyOptions */
/** @typedef {{unit_projects: string[], browser_specs: string[], electron_lanes: string[], needs_wasm: boolean, needs_rust: boolean, needs_desktop_build: boolean, needs_native_integration: boolean, needs_scan_cleanup_oracles: boolean, recommend_linux_host: boolean, commands: string[]}} ILocalPrelandPlan */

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
    if (matchesAny(file, DOCS_PATTERNS)) {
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

/** @param {Set<string>} selected @returns {string[]} */
function finalizeSelectedJobs(selected) {
    if (STRICT_BUILD_CONSUMERS.some((job) => selected.has(job))) {
        selected.add('strict_build');
    }
    if (WASM_CONSUMERS.some((job) => selected.has(job))) {
        selected.add('build_wasm');
    }
    return CANONICAL_JOB_ORDER.filter((job) => selected.has(job));
}

/** @param {string[] | null} files @param {IClassifyOptions} [options] @returns {IChangedAreaSelection} */
export function classifyChangedFiles(files, options = {}) {
    const event = options.event ?? '';
    /** @type {IChangedRealAppTests} */
    const changedTests = {changed_electron_tests: {}, changed_browser_tests: []};
    if (event === 'pull_request' && options.fastGateOnly === true) {
        return {
            ...changedTests,
            lanes: [],
            selected: finalizeSelectedJobs(new Set(['publication_policy', 'lint', 'unit', 'build_wasm'])),
            verifiedTree: false,
        };
    }

    const availableLanes = options.lanes ?? listRequiredElectronE2ELanes();
    const allLaneNames = availableLanes.map((lane) => lane.name).sort();
    const includePublicationPolicy = event === 'pull_request' || event === 'push';

    if (event === 'workflow_dispatch') {
        return {
            ...changedTests,
            lanes: allLaneNames,
            selected: [...ALL_GATED_JOBS],
            verifiedTree: false,
        };
    }

    if (options.verifiedTree === true) {
        const selected = new Set(['build_wasm']);
        if (includePublicationPolicy) {
            selected.add('publication_policy');
        }
        return {
            ...changedTests,
            lanes: [],
            selected: finalizeSelectedJobs(selected),
            verifiedTree: true,
        };
    }

    const selectAll = () => {
        const selected = new Set(ALL_GATED_JOBS);
        if (includePublicationPolicy) {
            selected.add('publication_policy');
        }
        return {
            ...changedTests,
            lanes: allLaneNames,
            selected: finalizeSelectedJobs(selected),
            verifiedTree: false,
        };
    };

    if (files === null) {
        return selectAll();
    }

    const normalizedFiles = files.map(normalizePath).filter(Boolean);
    // The job classifier keeps deletions. Burn-in runs surviving tests with added or changed code.
    if (event === 'pull_request') {
        const fileExists = options.fileExists ?? ((file) => statSync(file, {throwIfNoEntry: false})?.isFile() ?? false);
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

    const selected = new Set(['lint', 'unit']);
    if (includePublicationPolicy) {
        selected.add('publication_policy');
    }
    /** @type {Set<string>} */
    const selectedLanes = new Set();

    for (const file of normalizedFiles) {
        if (isDocsPath(file)) {
            continue;
        }

        // Checked before the generic `packages/**` product pattern so an
        // extension-only edit runs lint and unit tests alone.
        if (matchesAny(file, CHROME_EXTENSION_PATTERNS)) {
            continue;
        }

        let matched = false;

        if (matchesAny(file, LANDING_PATTERNS)) {
            selected.add('landing');
            matched = true;
        }

        if (matchesAny(file, APP_PATTERNS)) {
            addJobs(selected, APP_JOBS);
            for (const laneName of allLaneNames) {
                selectedLanes.add(laneName);
            }
            matched = true;
        }

        if (matchesAny(file, PRODUCT_PATTERNS)) {
            addJobs(selected, PRODUCT_JOBS);
            for (const laneName of allLaneNames) {
                selectedLanes.add(laneName);
            }
            matched = true;
        }

        if (matchesAny(file, NATIVE_PATTERNS)) {
            addJobs(selected, ['rust', ...PRODUCT_JOBS, 'scan_cleanup_oracles']);
            for (const laneName of allLaneNames) {
                selectedLanes.add(laneName);
            }
            matched = true;
        }

        if (matchesAny(file, SCAN_CLEANUP_PATTERNS)) {
            selected.add('scan_cleanup_oracles');
            matched = true;
        }

        if (matchesAny(file, SCOPED_SCRIPT_UNIT_ONLY_PATTERNS)) {
            matched = true;
        }

        if (matchesAny(file, SCOPED_SCRIPT_BUILD_PATTERNS)) {
            if (!allLaneNames.includes(SCOPED_SCRIPT_BUILD_SMOKE_LANE)) {
                return selectAll();
            }
            addJobs(selected, ['strict_build', 'electron_e2e']);
            selectedLanes.add(SCOPED_SCRIPT_BUILD_SMOKE_LANE);
            matched = true;
        }

        if (matchesAny(file, SCOPED_SCRIPT_BROWSER_PATTERNS)) {
            addJobs(selected, ['browser_integration', 'landing']);
            matched = true;
        }

        if (matchesAny(file, SCOPED_SCRIPT_ELECTRON_RUN_PATTERNS)) {
            addJobs(selected, ['strict_build', 'electron_e2e', 'browser_integration', 'landing']);
            for (const laneName of allLaneNames) {
                selectedLanes.add(laneName);
            }
            matched = true;
        }

        if (matchesAny(file, SCOPED_UNIT_AND_NIGHTLY_PATTERNS)) {
            matched = true;
        }

        if (matchesAny(file, SCOPED_WASM_TEST_PATTERNS)) {
            // The baseline unit job runs integration-wasm and pulls build_wasm in its dependency closure.
            matched = true;
        }

        if (matchesAny(file, WINDOWS_ATOMIC_WITNESS_TEST_PATTERNS)) {
            addJobs(selected, ['build_wasm', 'windows_atomic_pdf_replacement']);
            matched = true;
        }

        if (file !== LANDING_BROWSER_ENTRY_TEST && matchesAny(file, SCOPED_BROWSER_TEST_PATTERNS)) {
            addJobs(selected, ['build_wasm', 'browser_integration']);
            matched = true;
        }

        if (matchesAny(file, SCOPED_NATIVE_TEST_PATTERNS)) {
            addJobs(selected, ['build_wasm', 'strict_build', 'native_pdf_integration', 'windows_atomic_pdf_replacement']);
            matched = true;
        }

        const matchedLane = availableLanes.find((lane) => matchesChangedAreaPattern(file, `${lane.directory}/**`));
        if (matchedLane) {
            addJobs(selected, ['strict_build', 'electron_e2e']);
            selectedLanes.add(matchedLane.name);
            matched = true;
        }

        if (!matched) {
            return selectAll();
        }
    }

    return {
        ...changedTests,
        lanes: [...selectedLanes].sort(),
        selected: finalizeSelectedJobs(selected),
        verifiedTree: false,
    };
}

/** @param {string[] | null} files @param {IClassifyOptions} [options] @returns {ILocalPrelandPlan} */
export function selectLocalPrelandChecks(files, options = {}) {
    const availableLanes = options.lanes ?? listRequiredElectronE2ELanes();
    const availableLaneNames = new Set(availableLanes.map((lane) => lane.name));
    const fileExists = options.fileExists ?? ((file) => statSync(file, {throwIfNoEntry: false})?.isFile() ?? false);
    const ciSelection = classifyChangedFiles(files, {...options, event: 'pull_request', fastGateOnly: false});

    /** @type {Set<string>} */
    const unitProjects = new Set();
    /** @type {Set<string>} */
    const browserSpecs = new Set();
    /** @type {Set<string>} */
    const electronLanes = new Set();
    let recommendLinuxHost = false;

    if (files === null) {
        for (const project of ALL_UNIT_PROJECTS) {
            unitProjects.add(project);
        }
        for (const laneName of ciSelection.lanes) {
            electronLanes.add(laneName);
        }
        recommendLinuxHost = true;
    } else {
        const normalizedFiles = [...new Set(files.map(normalizePath).filter(Boolean))];
        if (normalizedFiles.length > 20) {
            recommendLinuxHost = true;
        }
        for (const file of normalizedFiles) {
            if (isDocsPath(file)) {
                continue;
            }
            if (matchesAny(file, ['packages/**', 'types/**', 'tests/unit/packages/**', 'tests/unit/core/**'])) {
                unitProjects.add('unit-core');
            }
            if (matchesAny(file, ['app/**', 'landing/**', 'nuxt.config.ts', 'tests/unit/app/**'])) {
                unitProjects.add('unit-app');
            }
            if (
                matchesAny(file, [
                    'electron/**',
                    'server/**',
                    'native/**',
                    'packages/node-runtime/**',
                    'packages/document-store/**',
                    'tests/unit/electron/**',
                ])
            ) {
                unitProjects.add('unit-electron');
            }
            if (matchesAny(file, ['scripts/**', '.github/**', 'vitest*.ts', 'tests/unit/scripts/**'])) {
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
                    'tests/unit/policy/**',
                ])
            ) {
                unitProjects.add('unit-policy');
            }
            if (matchesAny(file, ['package.json', 'pnpm-lock.yaml', 'tsconfig.json', 'vitest*.ts'])) {
                for (const project of ALL_UNIT_PROJECTS) {
                    unitProjects.add(project);
                }
            }
            if (matchesAny(file, WASM_INTEGRATION_INPUT_PATTERNS)) {
                unitProjects.add('integration-wasm');
            }

            if (file.startsWith('tests/integration/browser/') && file.endsWith('.test.ts') && file !== LANDING_BROWSER_ENTRY_TEST) {
                if (fileExists(file)) {
                    browserSpecs.add(file);
                }
            }
            const directLane = availableLanes.find((lane) => matchesChangedAreaPattern(file, `${lane.directory}/**`));
            if (directLane) {
                electronLanes.add(directLane.name);
            }

            // Skip subsystem fan-out for direct test file edits (already added above),
            // except shared browser integration helpers which should run a smoke browser spec.
            if (file.startsWith('tests/') && file !== 'tests/integration/browser/browserIntegrationChromium.ts') {
                continue;
            }
            if (matchesAny(file, LOCAL_PRELAND_LINUX_HOST_PATTERNS)) {
                recommendLinuxHost = true;
            }
            for (const rule of LOCAL_PRELAND_AREA_RULES) {
                if (!matchesAny(file, rule.patterns)) {
                    continue;
                }
                for (const spec of rule.browserSpecs ?? []) {
                    if (fileExists(spec)) {
                        browserSpecs.add(spec);
                    }
                }
                for (const laneName of rule.electronLanes ?? []) {
                    if (availableLaneNames.has(laneName)) {
                        electronLanes.add(laneName);
                    }
                }
            }
        }
        if (normalizedFiles.length > 30 && ciSelection.selected.includes('electron_e2e') && availableLaneNames.has('e2e-smoke')) {
            electronLanes.add('e2e-smoke');
        }
    }

    if (ciSelection.selected.includes('electron_e2e') && electronLanes.size === 0) {
        if (ciSelection.lanes.length > 0 && ciSelection.lanes.length <= 2) {
            for (const laneName of ciSelection.lanes) {
                electronLanes.add(laneName);
            }
        } else if (availableLaneNames.has('e2e-smoke')) {
            electronLanes.add('e2e-smoke');
        }
    }

    if (ciSelection.selected.includes('browser_integration') && browserSpecs.size === 0) {
        const smokeBrowserSpec = 'tests/integration/browser/documentStartupUi.test.ts';
        if (fileExists(smokeBrowserSpec)) {
            browserSpecs.add(smokeBrowserSpec);
        }
    }

    const sortedUnitProjects = ALL_UNIT_PROJECTS.filter((project) => unitProjects.has(project));
    const sortedBrowserSpecs = [...browserSpecs].sort();
    const sortedElectronLanes = [...electronLanes].sort();
    const normalizedForChecks = files === null ? null : files.map(normalizePath).filter((file) => Boolean(file) && !isDocsPath(file));
    const needsRust = normalizedForChecks === null || normalizedForChecks.some((file) => matchesAny(file, NATIVE_PATTERNS));
    const needsNativeIntegration =
        normalizedForChecks === null ||
        normalizedForChecks.some((file) => matchesAny(file, [...PRODUCT_PATTERNS, ...NATIVE_PATTERNS, ...SCOPED_NATIVE_TEST_PATTERNS]));
    const needsScanCleanupOracles =
        normalizedForChecks === null ||
        normalizedForChecks.some((file) => matchesAny(file, [...NATIVE_PATTERNS, ...SCAN_CLEANUP_PATTERNS]));
    const needsWasm =
        needsRust ||
        needsNativeIntegration ||
        needsScanCleanupOracles ||
        sortedBrowserSpecs.length > 0 ||
        sortedElectronLanes.length > 0 ||
        sortedUnitProjects.some((project) => project !== 'unit-policy' && project !== 'unit-scripts');
    const needsDesktopBuild = sortedElectronLanes.length > 0 || needsNativeIntegration || needsScanCleanupOracles;
    const shouldRecommendLinuxHost = recommendLinuxHost && (sortedBrowserSpecs.length > 0 || sortedElectronLanes.length > 0 || needsRust);

    /** @type {string[]} */
    const commands = [];
    if (sortedUnitProjects.length > 0 || sortedBrowserSpecs.length > 0 || sortedElectronLanes.length > 0 || needsRust) {
        commands.push('pnpm run lint && pnpm run typecheck');
    }
    if (sortedUnitProjects.length > 0) {
        const projectFlags = sortedUnitProjects.map((project) => `--project ${project}`).join(' ');
        commands.push(
            needsWasm
                ? `node scripts/ensure-wasm-artifacts.mjs && pnpm exec vitest run ${projectFlags}`
                : `pnpm exec vitest run ${projectFlags}`,
        );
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
    if (sortedBrowserSpecs.length > 0) {
        commands.push(
            `node scripts/ensure-wasm-artifacts.mjs --browser-only && node scripts/run-browser-integration.mjs ${sortedBrowserSpecs.join(' ')}`,
        );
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
        recommend_linux_host: shouldRecommendLinuxHost,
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
        // classify; returning null fails open and selects every job.
        return null;
    }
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
    if (event !== 'workflow_dispatch' && !isVerifiedTree) {
        files =
            explicitFiles.length > 0
                ? explicitFiles
                : getChangedFiles({
                      base,
                      head,
                      includeWorktree,
                  });
    }

    const selection = classifyChangedFiles(files, {
        event,
        fastGateOnly: (readSingleArg(argv, 'fast-gate-only') ?? readSingleArg(argv, 'draft')) === 'true',
        ...(base && head ? {hasBurnInChanges: (file) => testDiffHasBurnInChanges(file, base, head, includeWorktree)} : {}),
        verifiedTree: isVerifiedTree,
    });
    const outputLines = [
        `selected=${JSON.stringify(selection.selected)}`,
        `lanes=${JSON.stringify(selection.lanes)}`,
        `changed_electron_tests=${JSON.stringify(selection.changed_electron_tests)}`,
        `changed_browser_tests=${JSON.stringify(selection.changed_browser_tests)}`,
    ];

    if (outputFile) {
        appendFileSync(outputFile, `${outputLines.join('\n')}\n`);
    }
    process.stdout.write(
        `${JSON.stringify(
            {
                event: event || undefined,
                files,
                ...selection,
            },
            null,
            2,
        )}\n`,
    );
    return selection;
}

const isDirectRun = process.argv[1] !== undefined && path.resolve(process.argv[1]) === fileURLToPath(import.meta.url);

if (isDirectRun) {
    runChangedAreaClassifier();
}
