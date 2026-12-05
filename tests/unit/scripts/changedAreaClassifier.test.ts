import {chmodSync, mkdirSync, mkdtempSync, readFileSync, rmSync, symlinkSync, unlinkSync, writeFileSync} from 'node:fs';
import {tmpdir} from 'node:os';
import {delimiter, join, resolve} from 'node:path';
import {pathToFileURL} from 'node:url';
import {removeTemporaryDirectorySync} from '@tests/helpers/removeTemporaryDirectory';
import {spawnSync} from 'node:child_process';
import {describe, expect, it} from 'vitest';

const classifierPath = resolve(process.cwd(), 'scripts/ci/classify-changed-areas.mjs');
const pushDiffBasePath = resolve(process.cwd(), 'scripts/ci/push-diff-base.sh');
const lanesModulePath = resolve(process.cwd(), 'scripts/electron-e2e-lanes.mjs');

interface IChangedAreaSelection {
    changed_electron_tests: Record<string, string[]>;
    changed_browser_tests: string[];
    lanes: string[];
    selected: string[];
    verifiedTree: boolean;
}

interface IElectronLane {
    directory: string;
    name: string;
}

interface ILocalPrelandPlan {
    browser_specs: string[];
    commands: string[];
    electron_lanes: string[];
    needs_desktop_build: boolean;
    needs_native_integration: boolean;
    needs_rust: boolean;
    needs_scan_cleanup_oracles: boolean;
    needs_wasm: boolean;
    recommend_linux_host: boolean;
    unit_projects: string[];
}

interface IChangedAreaClassifierModule {
    ALL_GATED_JOBS: readonly string[];
    classifyChangedFiles: (
        files: string[] | null,
        options?: {
            event?: string;
            fastGateOnly?: boolean;
            fileExists?: (file: string) => boolean;
            hasBurnInChanges?: (file: string) => boolean;
            lanes?: IElectronLane[];
            verifiedTree?: boolean;
        },
    ) => IChangedAreaSelection;
    selectLocalPrelandChecks: (
        files: string[] | null,
        options?: {
            fileExists?: (file: string) => boolean;
            lanes?: IElectronLane[];
        },
    ) => ILocalPrelandPlan;
}

interface IElectronLanesModule {
    listRequiredElectronE2ELanes: () => IElectronLane[];
}

function runGit(cwd: string, args: string[]) {
    const result = spawnSync('git', ['-c', 'commit.gpgSign=false', ...args], {
        cwd,
        encoding: 'utf8',
    });
    expect(result.status, result.stderr).toBe(0);
    return result.stdout.trim();
}

function createTempRepository() {
    const root = mkdtempSync(join(tmpdir(), 'evb-changed-areas-git-'));
    runGit(root, ['init', '--quiet']);
    runGit(root, ['config', 'user.email', 'classifier@example.test']);
    runGit(root, ['config', 'user.name', 'Changed Area Classifier']);
    return root;
}

function commitAll(root: string, message: string) {
    runGit(root, ['add', '--all']);
    runGit(root, ['commit', '--quiet', '-m', message]);
    return runGit(root, ['rev-parse', 'HEAD']);
}

function runClassifierForRange(
    root: string,
    base: string,
    head: string,
    options: {
        event?: string;
        includeWorktree?: boolean;
        outputFile?: string;
    } = {},
) {
    const arguments_ = [classifierPath, `--base=${base}`, `--head=${head}`];
    if (options.event) {
        arguments_.push(`--event=${options.event}`);
    }
    if (options.includeWorktree) {
        arguments_.push('--include-worktree');
    }
    const result = spawnSync(process.execPath, arguments_, {
        cwd: root,
        encoding: 'utf8',
        env: {...process.env, GITHUB_OUTPUT: options.outputFile},
    });
    expect(result.status, result.stderr).toBe(0);
    return JSON.parse(result.stdout) as IChangedAreaSelection & {files: string[] | null};
}

function runPushDiffBase(root: string, before: string, head: string, extraEnv: Record<string, string> = {}) {
    const bash = process.platform === 'win32' ? resolve(runGit(root, ['--exec-path']), '../../../bin/bash.exe') : 'bash';
    const result = spawnSync(bash, [pushDiffBasePath, before, head], {
        cwd: root,
        encoding: 'utf8',
        env: {
            ...process.env,
            ...extraEnv,
        },
    });
    expect(result.status, result.stderr).toBe(0);
    return result.stdout.trim();
}

const {ALL_GATED_JOBS, classifyChangedFiles, selectLocalPrelandChecks} = (await import(
    pathToFileURL(classifierPath).href
)) as IChangedAreaClassifierModule;
const {listRequiredElectronE2ELanes} = (await import(pathToFileURL(lanesModulePath).href)) as IElectronLanesModule;
const ALL_LANES = listRequiredElectronE2ELanes()
    .map((lane) => lane.name)
    .sort();
const BASE_JOBS = ['publication_policy', 'lint', 'unit', 'build_wasm'];
const LANDING_JOBS = [...BASE_JOBS, 'landing'];
const BROWSER_AND_ELECTRON_JOBS = [...BASE_JOBS, 'strict_build', 'browser_integration', 'electron_e2e'];
const PRODUCT_JOBS = [
    ...BASE_JOBS,
    'strict_build',
    'native_pdf_integration',
    'windows_atomic_pdf_replacement',
    'browser_integration',
    'electron_e2e',
];
const NO_BURN_IN = {changed_electron_tests: {}, changed_browser_tests: []};
const ELECTRON_TEST = 'tests/e2e/electron/smoke/newDocument.e2e.test.ts';
const BROWSER_TEST = 'tests/integration/browser/documentLifecycle.test.ts';

describe('changed-area classifier', () => {
    it.each(['electron/main.ts', 'native/pdf-page-ops/src/incremental.rs', null])(
        'selects draft_gates jobs for draft PRs or PRs without land with %s',
        (file) => {
            expect(classifyChangedFiles(file === null ? null : [file], {event: 'pull_request', fastGateOnly: true})).toEqual({
                ...NO_BURN_IN,
                lanes: [],
                selected: BASE_JOBS,
                verifiedTree: false,
            });
        },
    );

    it('selects the applicable gates_ok matrix for a non-draft PR labeled land', () => {
        const selection = classifyChangedFiles(['electron/main.ts'], {event: 'pull_request', fastGateOnly: false});
        expect(selection.selected).toEqual(PRODUCT_JOBS);
        expect(selection.lanes).toEqual(ALL_LANES);
    });

    it('selects sorted, unique tests for admission burn-in on a PR labeled land', () => {
        const nestedElectronTest = 'tests/e2e/electron/smoke/nested/save.e2e.test.ts';
        const nestedBrowserTest = 'tests/integration/browser/nested/zoom.test.ts';
        const electronTestsByLane = Object.fromEntries(
            listRequiredElectronE2ELanes().map(({name, directory}) => [name, [`${directory}/changed.e2e.test.ts`]]),
        );
        electronTestsByLane['e2e-smoke']!.push(ELECTRON_TEST);
        const selection = classifyChangedFiles(
            [
                '.github/workflows/ci.yml',
                ...Object.values(electronTestsByLane).flat(),
                ELECTRON_TEST,
                nestedElectronTest,
                nestedBrowserTest,
                BROWSER_TEST,
                'tests/e2e/electron/nightly/search/query.e2e.test.ts',
                'tests/e2e/electron/smoke/fixtures.ts',
                'tests/integration/browser/landingBrowserEntry.test.ts',
                'tests/integration/browser/browserIntegrationChromium.ts',
            ],
            {event: 'pull_request', fastGateOnly: false, fileExists: () => true},
        );
        expect(selection.changed_electron_tests).toEqual(electronTestsByLane);
        expect(selection.changed_browser_tests).toEqual([BROWSER_TEST, nestedBrowserTest]);
        expect(selection.selected).toEqual(['publication_policy', ...ALL_GATED_JOBS]);
    });

    it.each([
        {event: 'pull_request', fastGateOnly: true},
        {event: 'push'},
        {event: 'workflow_dispatch'},
        {event: 'pull_request', verifiedTree: true},
    ])('omits admission burn-in for %j even when real-app tests change', (options) => {
        expect(classifyChangedFiles([ELECTRON_TEST, BROWSER_TEST], {...options, fileExists: () => true})).toMatchObject(NO_BURN_IN);
    });

    it('keeps the regular jobs and lane for tests with no burn-in changes', () => {
        expect(
            classifyChangedFiles([ELECTRON_TEST, BROWSER_TEST], {
                event: 'pull_request',
                fileExists: () => true,
                hasBurnInChanges: () => false,
            }),
        ).toEqual({
            ...NO_BURN_IN,
            selected: BROWSER_AND_ELECTRON_JOBS,
            lanes: ['e2e-smoke'],
            verifiedTree: false,
        });
    });

    it.each([{files: ['app/app.vue', 'native/pdf-page-ops/src/incremental.rs']}, {files: null}])(
        'omits admission burn-in for a PR diff of $files',
        ({files}) => {
            expect(classifyChangedFiles(files, {event: 'pull_request', fileExists: () => true})).toMatchObject(NO_BURN_IN);
        },
    );

    it('keeps docs, markdown, hooks, and non-ci workflows to lint, unit, and build_wasm', () => {
        for (const file of [
            'README.md',
            'AGENTS.md',
            'docs/contributing/ci.md',
            'native/pdf-page-ops/README.md',
            '.husky/pre-push',
            '.github/workflows/release.yml',
            '.github/workflows/ci-nightly.yml',
            '.github/workflows/dependency-audit.yml',
        ]) {
            const selection = classifyChangedFiles([file], {event: 'pull_request'});
            expect(selection.selected, file).toEqual(['publication_policy', 'lint', 'unit', 'build_wasm']);
            expect(selection.lanes, file).toEqual([]);
        }
    });

    it('selects landing for landing source changes', () => {
        const selection = classifyChangedFiles(['landing/app/pages/index.vue'], {event: 'pull_request'});
        expect(selection.selected).toEqual(LANDING_JOBS);
        expect(selection.lanes).toEqual([]);
    });

    it.each(['packages/i18n-core/index.ts', 'packages/release-selection/index.ts'])(
        'selects landing, product jobs, and all Electron lanes for %s',
        (file) => {
            const selection = classifyChangedFiles([file], {event: 'pull_request'});
            expect(selection.selected).toEqual([
                ...BASE_JOBS,
                'strict_build',
                'native_pdf_integration',
                'windows_atomic_pdf_replacement',
                'browser_integration',
                'landing',
                'electron_e2e',
            ]);
            expect(selection.lanes).toEqual(ALL_LANES);
        },
    );

    it('selects browser integration and all Electron lanes for app changes', () => {
        const selection = classifyChangedFiles(['app/app.vue'], {event: 'pull_request'});
        expect(selection.selected).toEqual(BROWSER_AND_ELECTRON_JOBS);
        expect(selection.lanes).toEqual(ALL_LANES);
    });

    it.each([
        'electron/main.ts',
        'packages/pdf-core/index.ts',
        'server/api/releases.get.ts',
        'public/pdfjs/pdf.worker.min.mjs',
        'vendor/pdfjs/pdf.mjs',
        'resources/tesseract/tessdata/eng.traineddata',
        'build/icons/icon.png',
        'types/global.d.ts',
        'nuxt.config.ts',
        'electron-builder.yml',
        'tests/fixtures/electron/generated-text.pdf',
        'tests/helpers/pdfAnnotationCommentsListHarness.ts',
        'tests/setup.ts',
        'tests/setupApp.ts',
        'scripts/evb-mcp-proxy.mjs',
        'scripts/evb-pi-mcp-extension.mjs',
    ])('selects the product suite and all Electron lanes for %s', (file) => {
        const selection = classifyChangedFiles([file], {event: 'pull_request'});
        expect(selection.selected).toEqual(PRODUCT_JOBS);
        expect(selection.lanes).toEqual(ALL_LANES);
    });

    it.each([
        ['app/app.vue', 'electron/main.ts'],
        ['electron/main.ts', 'app/app.vue'],
    ])('unions product jobs across %s and %s', (first, second) => {
        const selection = classifyChangedFiles([first, second], {event: 'pull_request'});
        expect(selection.selected).toEqual(PRODUCT_JOBS);
        expect(selection.lanes).toEqual(ALL_LANES);
    });

    it.each(['packages/chrome-extension/src/serviceWorker.ts', 'packages/chrome-extension/manifest.json'])(
        'selects only base jobs for %s',
        (file) => {
            const selection = classifyChangedFiles([file], {event: 'pull_request'});
            expect(selection.selected).toEqual(BASE_JOBS);
            expect(selection.lanes).toEqual([]);
        },
    );

    it.each([
        'tests/unit/electron/atomicReplace.test.ts',
        'tests/unit/electron/atomicReplaceRealFilesystem.test.ts',
        'tests/unit/electron/documentStore.test.ts',
        'tests/unit/electron/utils/nativeChildProcess.test.ts',
        'tests/unit/packages/documentStore.test.ts',
    ])('selects Windows atomic PDF replacement for %s', (file) => {
        const selection = classifyChangedFiles([file], {event: 'pull_request'});
        expect(selection.selected).toEqual([...BASE_JOBS, 'windows_atomic_pdf_replacement']);
        expect(selection.lanes).toEqual([]);
    });

    it('selects the landing gate for its browser entry test alone or with landing changes', () => {
        const entry = 'tests/integration/browser/landingBrowserEntry.test.ts';
        for (const files of [[entry], [entry, 'landing/app/pages/index.vue']]) {
            const selection = classifyChangedFiles(files, {event: 'pull_request'});
            expect(selection.selected).toEqual(LANDING_JOBS);
            expect(selection.lanes).toEqual([]);
        }
    });

    it('selects rust, product jobs, and scan_cleanup_oracles for native, contract, and embedded-font paths', () => {
        for (const file of [
            'native/pdf-page-ops/src/incremental.rs',
            'native/pdf-search/src/lib.rs',
            '.cargo/config.toml',
            'rust-toolchain.toml',
            'public/fonts/annotation/DejaVuSans.ttf',
            'public/pdf/standard_fonts/LiberationSans-Regular.ttf',
            'tests/fixtures/electron/interop/hebrew-punctuation-reference.pdf',
        ]) {
            const selection = classifyChangedFiles([file], {event: 'pull_request'});
            expect(selection.selected, file).toEqual([
                'publication_policy',
                'lint',
                'unit',
                'build_wasm',
                'rust',
                'strict_build',
                'native_pdf_integration',
                'windows_atomic_pdf_replacement',
                'browser_integration',
                'scan_cleanup_oracles',
                'electron_e2e',
            ]);
            expect(selection.lanes, file).toEqual(ALL_LANES);
        }

        const contractsSelection = classifyChangedFiles(['packages/contracts/electronApiDocuments.ts'], {event: 'pull_request'});
        expect(contractsSelection.selected).toContain('rust');
        expect(contractsSelection.selected).toContain('landing');
        expect(contractsSelection.selected).toContain('scan_cleanup_oracles');
        expect(contractsSelection.lanes).toEqual(ALL_LANES);
    });

    it('adds scan_cleanup_oracles additively and includes strict_build and build_wasm dependencies', () => {
        for (const file of [
            'app/modules/scan-cleanup/geometry/placement.ts',
            'packages/scan-cleanup/core/detection.ts',
            'electron/features/scan-cleanup/handler.ts',
            'tests/fixtures/electron/test-scanned.pdf',
            'tests/fixtures/release/scan-cleanup-four-page-grayscale.pdf',
        ]) {
            const selection = classifyChangedFiles([file], {event: 'pull_request'});
            expect(selection.selected, file).toContain('scan_cleanup_oracles');
            expect(selection.selected, file).toContain('strict_build');
            expect(selection.selected, file).toContain('electron_e2e');
            expect(selection.selected, file).not.toContain('rust');
            expect(selection.lanes, file).toEqual(ALL_LANES);
        }

        for (const file of [
            'scripts/scan-cleanup-convert.ts',
            'scripts/scanCleanupCliAdapters.ts',
            'scripts/diagnostics/stroke-weight-oracle/stroke_weight_oracle.py',
            'tests/unit/electron/scanCleanupPipeline.test.ts',
            'tests/unit/scripts/scanCleanupStagedWindowEndToEnd.test.ts',
            'tests/unit/scripts/scanCleanupDiagnosticsManifestRoots.test.ts',
        ]) {
            const selection = classifyChangedFiles([file], {event: 'pull_request'});
            expect(selection.selected, file).toEqual([
                'publication_policy',
                'lint',
                'unit',
                'build_wasm',
                'strict_build',
                'scan_cleanup_oracles',
            ]);
            expect(selection.lanes, file).toEqual([]);
        }
    });

    it('scopes test-only changes to their specific lane or integration job', () => {
        const singleLane = classifyChangedFiles(['tests/e2e/electron/save/savePipeline.e2e.test.ts'], {event: 'pull_request'});
        expect(singleLane.selected).toEqual(['publication_policy', 'lint', 'unit', 'build_wasm', 'strict_build', 'electron_e2e']);
        expect(singleLane.lanes).toEqual(['e2e-save']);

        const twoLanes = classifyChangedFiles(
            ['tests/e2e/electron/save/savePipeline.e2e.test.ts', 'tests/e2e/electron/annotations/annotationLifecycle.e2e.test.ts'],
            {event: 'pull_request'},
        );
        expect(twoLanes.lanes).toEqual(['e2e-annotations', 'e2e-save']);

        for (const file of [
            'tests/unit/scripts/publicationPolicy.test.ts',
            'tests/e2e/electron/nightly/large-pdf/largePdfAnnotationSave.e2e.test.ts',
        ]) {
            const selection = classifyChangedFiles([file], {event: 'pull_request'});
            expect(selection.selected, file).toEqual(['publication_policy', 'lint', 'unit', 'build_wasm']);
            expect(selection.lanes, file).toEqual([]);
        }

        const browserTests = classifyChangedFiles(['tests/integration/browser/documentLifecycle.test.ts'], {event: 'pull_request'});
        expect(browserTests.selected).toEqual(['publication_policy', 'lint', 'unit', 'build_wasm', 'browser_integration']);
        expect(browserTests.lanes).toEqual([]);

        const nativeTests = classifyChangedFiles(['tests/integration/native/nativePdfSave.test.ts'], {event: 'pull_request'});
        expect(nativeTests.selected).toEqual([
            'publication_policy',
            'lint',
            'unit',
            'build_wasm',
            'strict_build',
            'native_pdf_integration',
            'windows_atomic_pdf_replacement',
        ]);
        expect(nativeTests.lanes).toEqual([]);
    });

    it.each([
        'scripts/release/cut-release.mjs',
        'scripts/ci/ci-health.mjs',
        'scripts/deployVercelPrivate.mjs',
        'scripts/deployYandex.ts',
        'scripts/worktrees-prune.mjs',
        'scripts/devLogs.ts',
        'scripts/checkLocales.ts',
        'scripts/checkProductionDependencyAudit.ts',
        'scripts/checkGithubActionsSyntax.ts',
        'scripts/check-web-deploy-source.mjs',
        'scripts/check-build-artifacts-hygiene.mjs',
        'scripts/check-dev-environment.mjs',
        'scripts/check-electron-builder-asar-unpack.mjs',
        'scripts/check-electron-install.mjs',
        'scripts/check-publication-policy.mjs',
        'scripts/lib/added-checks.mjs',
        'scripts/lib/fix-chain.mjs',
        'scripts/lib/local-artifact-policy.mjs',
        'scripts/lib/sha256-file.mjs',
    ])('selects only base jobs for %s', (file) => {
        const selection = classifyChangedFiles([file], {event: 'pull_request'});
        expect(selection.selected).toEqual(BASE_JOBS);
        expect(selection.lanes).toEqual([]);
    });

    it.each([
        'scripts/run-build-strict.mjs',
        'scripts/build-electron.mjs',
        'scripts/check-build-warnings.mjs',
        'scripts/build-warning-allowlist.json',
        'scripts/prune-build-artifacts.mjs',
        'scripts/generateBuildArtifacts.ts',
        'scripts/sync-pdfjs-viewer-css.mjs',
        'scripts/verify-pdfjs-provenance.mjs',
        'scripts/upload-sentry-sourcemaps.mjs',
    ])('selects strict build and the Electron smoke lane for %s', (file) => {
        const selection = classifyChangedFiles([file], {event: 'pull_request'});
        expect(selection.selected).toEqual([...BASE_JOBS, 'strict_build', 'electron_e2e']);
        expect(selection.lanes).toEqual(['e2e-smoke']);
    });

    it('fails open to every gated job and available lane when a build script needs an absent smoke lane', () => {
        const lanes = listRequiredElectronE2ELanes().filter((lane) => lane.name !== 'e2e-smoke');
        const selection = classifyChangedFiles(['scripts/run-build-strict.mjs'], {event: 'pull_request', lanes});
        expect(selection.selected).toEqual(['publication_policy', ...ALL_GATED_JOBS]);
        expect(selection.lanes).toEqual(ALL_LANES.filter((name) => name !== 'e2e-smoke'));
    });

    it('selects browser integration and landing for changes to the browser integration runner and shared Chromium helper', () => {
        for (const file of ['scripts/run-browser-integration.mjs', 'tests/integration/browser/browserIntegrationChromium.ts']) {
            const selection = classifyChangedFiles([file], {event: 'pull_request'});
            expect(selection.selected, file).toEqual([...BASE_JOBS, 'browser_integration', 'landing']);
            expect(selection.lanes, file).toEqual([]);
        }
    });

    it.each([
        'scripts/electron-run/electronRunProcessTree.ts',
        'scripts/electronRun.ts',
        'scripts/electron-run-headless.sh',
        'scripts/test-electron-e2e-headless.sh',
    ])('selects browser integration, landing, and all Electron lanes for %s', (file) => {
        const selection = classifyChangedFiles([file], {event: 'pull_request'});
        expect(selection.selected).toEqual([...BASE_JOBS, 'strict_build', 'browser_integration', 'landing', 'electron_e2e']);
        expect(selection.lanes).toEqual(ALL_LANES);
    });

    it('fails open to every gated job and all lanes for unmatched files or null diffs', () => {
        for (const file of [
            '.github/workflows/ci.yml',
            '.github/actions/setup-ci-env/action.yml',
            'scripts/lib/cli-error.mjs',
            'scripts/check-web-deploy-assets.mjs',
            'scripts/lib/build-environment.mjs',
            'scripts/copy-pdfjs-assets.mjs',
            'scripts/build-browser-extension.mjs',
            'scripts/afterPack.cjs',
            'scripts/ci/classify-changed-areas.mjs',
            'package.json',
            'pnpm-lock.yaml',
            'vitest.config.ts',
            'tsconfig.json',
            'tests/e2e/electron/helpers/session.ts',
            'tests/e2e/electron/globalSetup.ts',
        ]) {
            const selection = classifyChangedFiles([file], {event: 'pull_request'});
            expect(selection.selected, file).toEqual(['publication_policy', ...ALL_GATED_JOBS]);
            expect(selection.lanes, file).toEqual(ALL_LANES);
        }

        const nullDiff = classifyChangedFiles(null, {event: 'push'});
        expect(nullDiff.selected).toEqual(['publication_policy', ...ALL_GATED_JOBS]);
        expect(nullDiff.lanes).toEqual(ALL_LANES);
    });

    it('ignores fast-gate-only mode on workflow dispatch and push runs', () => {
        const dispatch = classifyChangedFiles(['README.md'], {event: 'workflow_dispatch', fastGateOnly: true});
        expect(dispatch.selected).toEqual([...ALL_GATED_JOBS]);
        expect(dispatch.selected).not.toContain('publication_policy');
        expect(dispatch.lanes).toEqual(ALL_LANES);
        expect(dispatch.verifiedTree).toBe(false);

        const push = classifyChangedFiles(['electron/main.ts'], {event: 'push', fastGateOnly: true});
        expect(push.selected).toEqual(PRODUCT_JOBS);
        expect(push.lanes).toEqual(ALL_LANES);
        expect(push.verifiedTree).toBe(false);

        const verified = classifyChangedFiles([], {
            event: 'push',
            fastGateOnly: true,
            verifiedTree: true,
        });
        expect(verified.selected).toEqual(['publication_policy', 'build_wasm']);
        expect(verified.lanes).toEqual([]);
        expect(verified.verifiedTree).toBe(true);
    });

    it.each([
        {flag: '--fast-gate-only=true', selected: BASE_JOBS},
        {flag: '--fast-gate-only=false', selected: LANDING_JOBS},
        {flag: '--draft=true', selected: BASE_JOBS},
        {flag: '--draft=false', selected: LANDING_JOBS},
    ])('writes job and burn-in JSON outputs to GITHUB_OUTPUT with $flag', ({flag, selected}) => {
        const tempDir = mkdtempSync(join(tmpdir(), 'evb-changed-areas-'));
        const outputPath = join(tempDir, 'github-output');
        try {
            const result = spawnSync(
                process.execPath,
                [classifierPath, '--event=pull_request', flag, '--file=landing/app/pages/index.vue'],
                {
                    encoding: 'utf8',
                    env: {
                        ...process.env,
                        GITHUB_OUTPUT: outputPath,
                    },
                },
            );

            expect(result.status, result.stderr).toBe(0);
            const lines = readFileSync(outputPath, 'utf8').trim().split('\n');
            expect(lines).toEqual([
                `selected=${JSON.stringify(selected)}`,
                'lanes=[]',
                'changed_electron_tests={}',
                'changed_browser_tests=[]',
            ]);
        } finally {
            removeTemporaryDirectorySync(tempDir);
        }
    });

    it('keeps test deletions in the Git diff and writes only runnable changed tests to GITHUB_OUTPUT', () => {
        const root = createTempRepository();
        const removedElectronTest = 'tests/e2e/electron/smoke/removed.e2e.test.ts';
        const removedBrowserTest = 'tests/integration/browser/removed.test.ts';
        const outputFile = join(root, 'github-output');
        try {
            for (const file of [removedElectronTest, removedBrowserTest, BROWSER_TEST]) {
                const filePath = join(root, file);
                mkdirSync(resolve(filePath, '..'), {recursive: true});
                writeFileSync(filePath, 'export {};\n');
            }
            const base = commitAll(root, 'add real-app tests');
            rmSync(join(root, removedElectronTest));
            rmSync(join(root, removedBrowserTest));
            writeFileSync(join(root, ELECTRON_TEST), 'export {};\n');
            writeFileSync(join(root, BROWSER_TEST), 'export const updated = true;\n');
            const head = commitAll(root, 'change real-app tests');

            const classification = runClassifierForRange(root, base, head, {event: 'pull_request', outputFile});

            expect(classification.files).toEqual(expect.arrayContaining([removedElectronTest, removedBrowserTest]));
            expect(classification.changed_electron_tests).toEqual({'e2e-smoke': [ELECTRON_TEST]});
            expect(classification.changed_browser_tests).toEqual([BROWSER_TEST]);
            expect(readFileSync(outputFile, 'utf8').trim().split('\n')).toEqual([
                `selected=${JSON.stringify(BROWSER_AND_ELECTRON_JOBS)}`,
                'lanes=["e2e-smoke"]',
                `changed_electron_tests=${JSON.stringify({'e2e-smoke': [ELECTRON_TEST]})}`,
                `changed_browser_tests=${JSON.stringify([BROWSER_TEST])}`,
            ]);
        } finally {
            removeTemporaryDirectorySync(root);
        }
    });

    it.each([false, true])('burns in only additions and edits to real-app tests (includeWorktree=%s)', (includeWorktree) => {
        const root = createTempRepository();
        const viewerTest = 'tests/e2e/electron/viewer/viewerSmoke.e2e.test.ts';
        const newViewerTest = 'tests/e2e/electron/viewer/printNativeFallback.e2e.test.ts';
        const keptTest = "it('kept', () => expect(true).toBe(true));\n";
        const removedTest = "it('removed', () => expect(false).toBe(false));\n";
        const originalImport = "import {expect, it, vi} from 'vitest';\n";
        const shrunkImport = "import {expect, it} from 'vitest';\n";
        try {
            for (const file of [viewerTest, ELECTRON_TEST, BROWSER_TEST]) {
                const filePath = join(root, file);
                mkdirSync(resolve(filePath, '..'), {recursive: true});
                writeFileSync(filePath, originalImport + keptTest + removedTest);
            }
            const base = commitAll(root, 'add real-app tests');
            writeFileSync(join(root, viewerTest), shrunkImport + keptTest);
            writeFileSync(join(root, BROWSER_TEST), originalImport + keptTest);
            writeFileSync(join(root, ELECTRON_TEST), originalImport + keptTest.replace('true', 'false') + removedTest);
            writeFileSync(join(root, newViewerTest), shrunkImport + removedTest);
            const head = includeWorktree ? base : commitAll(root, 'extract and update real-app tests');

            const classification = runClassifierForRange(root, base, head, {event: 'pull_request', includeWorktree});

            expect(classification.selected).toEqual(BROWSER_AND_ELECTRON_JOBS);
            expect(classification.lanes).toEqual(['e2e-smoke', 'e2e-viewer']);
            expect(classification.changed_electron_tests).toEqual({
                'e2e-smoke': [ELECTRON_TEST],
                'e2e-viewer': [newViewerTest],
            });
            expect(classification.changed_browser_tests).toEqual([]);
        } finally {
            removeTemporaryDirectorySync(root);
        }
    });

    it.each([false, true])(
        'burns in import-shaped edits inside multiline fixture strings while skipping real preamble shrinks (includeWorktree=%s)',
        (includeWorktree) => {
            const root = createTempRepository();
            const viewerTest = 'tests/e2e/electron/viewer/viewerSmoke.e2e.test.ts';
            const headerWithMultilineImport = [
                '/* file header comment */',
                'import {',
                '    describe,',
                "} from 'vitest';",
                "import {expect, it, vi} from 'vitest';",
                '',
            ].join('\n');
            const shrunkHeader = headerWithMultilineImport.replace(
                "import {expect, it, vi} from 'vitest';",
                "import {expect, it} from 'vitest';",
            );
            const columnZeroFixtureBefore = [
                "import {expect, it} from 'vitest';",
                'const fixture = `',
                "import {expect, it, vi} from 'vitest';",
                '`;',
                "it('checks fixture', () => expect(fixture.length).toBeGreaterThan(0));",
                '',
            ].join('\n');
            const columnZeroFixtureAfter = columnZeroFixtureBefore.replace(
                "import {expect, it, vi} from 'vitest';",
                "import {expect, it} from 'vitest';",
            );
            const indentedFixtureBefore = [
                "import {expect, it} from 'vitest';",
                'const fixture = `',
                "    import {expect, it, vi} from 'vitest';",
                '`;',
                "it('checks indented fixture', () => expect(fixture.length).toBeGreaterThan(0));",
                '',
            ].join('\n');
            const indentedFixtureAfter = indentedFixtureBefore.replace(
                "    import {expect, it, vi} from 'vitest';",
                "    import {expect, it} from 'vitest';",
            );
            try {
                for (const {file, content} of [
                    {
                        file: viewerTest,
                        content: `${headerWithMultilineImport}it('kept', () => expect(true).toBe(true));\nit('removed', () => expect(false).toBe(false));\n`,
                    },
                    {file: ELECTRON_TEST, content: columnZeroFixtureBefore},
                    {file: BROWSER_TEST, content: indentedFixtureBefore},
                ]) {
                    const filePath = join(root, file);
                    mkdirSync(resolve(filePath, '..'), {recursive: true});
                    writeFileSync(filePath, content);
                }
                const base = commitAll(root, 'add fixture and preamble tests');
                writeFileSync(join(root, viewerTest), `${shrunkHeader}it('kept', () => expect(true).toBe(true));\n`);
                writeFileSync(join(root, ELECTRON_TEST), columnZeroFixtureAfter);
                writeFileSync(join(root, BROWSER_TEST), indentedFixtureAfter);
                const head = includeWorktree ? base : commitAll(root, 'edit fixture strings and shrink preamble import');

                const classification = runClassifierForRange(root, base, head, {event: 'pull_request', includeWorktree});

                expect(classification.changed_electron_tests).toEqual({'e2e-smoke': [ELECTRON_TEST]});
                expect(classification.changed_browser_tests).toEqual([BROWSER_TEST]);
            } finally {
                removeTemporaryDirectorySync(root);
            }
        },
    );

    it('classifies deletion of a landing source from an executable git diff', () => {
        const root = createTempRepository();
        try {
            const landingPage = join(root, 'landing/app/pages/removed.vue');
            mkdirSync(resolve(landingPage, '..'), {recursive: true});
            writeFileSync(landingPage, '<template />\n', 'utf8');
            const base = commitAll(root, 'add landing page');
            rmSync(landingPage);
            const head = commitAll(root, 'delete landing page');

            const classification = runClassifierForRange(root, base, head, {event: 'pull_request'});

            expect(classification.files).toContain('landing/app/pages/removed.vue');
            expect(classification.selected).toEqual(LANDING_JOBS);
        } finally {
            removeTemporaryDirectorySync(root);
        }
    });

    it('classifies a rename out of a relevant area as delete plus add', () => {
        const root = createTempRepository();
        try {
            const source = join(root, 'landing/app/pages/moved.vue');
            const destination = join(root, 'docs/moved.md');
            mkdirSync(resolve(source, '..'), {recursive: true});
            writeFileSync(source, '<template />\n', 'utf8');
            const base = commitAll(root, 'add landing page');
            mkdirSync(resolve(destination, '..'), {recursive: true});
            runGit(root, ['mv', 'landing/app/pages/moved.vue', 'docs/moved.md']);
            const head = commitAll(root, 'move landing page out');

            const classification = runClassifierForRange(root, base, head, {event: 'pull_request'});

            expect(classification.files).toEqual(expect.arrayContaining(['landing/app/pages/moved.vue', 'docs/moved.md']));
            expect(classification.selected).toContain('landing');
        } finally {
            removeTemporaryDirectorySync(root);
        }
    });

    it('detects verified-tree push when base equals head without --include-worktree', () => {
        const root = createTempRepository();
        try {
            const source = join(root, 'app/app.vue');
            mkdirSync(resolve(source, '..'), {recursive: true});
            writeFileSync(source, '<template />\n', 'utf8');
            const head = commitAll(root, 'verified merge');

            const classification = runClassifierForRange(root, head, head, {event: 'push'});

            expect(classification.verifiedTree).toBe(true);
            expect(classification.selected).toEqual(['publication_policy', 'build_wasm']);
            expect(classification.lanes).toEqual([]);
        } finally {
            removeTemporaryDirectorySync(root);
        }
    });

    it('includes staged, unstaged, and untracked paths for agent-run gates', () => {
        const root = createTempRepository();
        try {
            const trackedPath = join(root, 'app/modules/scan-cleanup/tracked.ts');
            mkdirSync(resolve(trackedPath, '..'), {recursive: true});
            writeFileSync(trackedPath, 'export const tracked = 1;\n', 'utf8');
            const base = commitAll(root, 'add tracked scan-cleanup source');

            writeFileSync(trackedPath, 'export const tracked = 2;\n', 'utf8');
            const stagedPath = join(root, 'native/scan-cleanup/staged.rs');
            mkdirSync(resolve(stagedPath, '..'), {recursive: true});
            writeFileSync(stagedPath, 'pub const STAGED: bool = true;\n', 'utf8');
            runGit(root, ['add', 'native/scan-cleanup/staged.rs']);
            const stagedThenDeletedPath = join(root, 'app/modules/scan-cleanup/staged-then-deleted.ts');
            writeFileSync(stagedThenDeletedPath, 'export const stagedThenDeleted = true;\n', 'utf8');
            runGit(root, ['add', 'app/modules/scan-cleanup/staged-then-deleted.ts']);
            unlinkSync(stagedThenDeletedPath);
            const untrackedPath = join(root, 'packages/scan-cleanup/core/untracked.ts');
            mkdirSync(resolve(untrackedPath, '..'), {recursive: true});
            writeFileSync(untrackedPath, 'export const untracked = true;\n', 'utf8');

            const classification = runClassifierForRange(root, base, base, {includeWorktree: true});

            expect(classification.files).toEqual(
                expect.arrayContaining([
                    'app/modules/scan-cleanup/tracked.ts',
                    'app/modules/scan-cleanup/staged-then-deleted.ts',
                    'native/scan-cleanup/staged.rs',
                    'packages/scan-cleanup/core/untracked.ts',
                ]),
            );
            expect(classification.selected).toContain('scan_cleanup_oracles');
            expect(classification.selected).toContain('rust');
            expect(classification.verifiedTree).toBe(false);
        } finally {
            removeTemporaryDirectorySync(root);
        }
    });

    it.skipIf(process.platform === 'win32')('includes tracked file type changes for agent-run gates', () => {
        const root = createTempRepository();
        try {
            const trackedPath = join(root, 'app/modules/scan-cleanup/type-change.ts');
            mkdirSync(resolve(trackedPath, '..'), {recursive: true});
            writeFileSync(trackedPath, 'export const value = true;\n', 'utf8');
            const base = commitAll(root, 'add tracked scan-cleanup source');

            unlinkSync(trackedPath);
            symlinkSync('replacement.ts', trackedPath);

            const classification = runClassifierForRange(root, base, base, {includeWorktree: true});

            expect(classification.files).toContain('app/modules/scan-cleanup/type-change.ts');
            expect(classification.selected).toContain('scan_cleanup_oracles');
        } finally {
            removeTemporaryDirectorySync(root);
        }
    });

    describe('push-diff-base.sh', () => {
        it('returns unavailable-push-base for new refs even when HEAD has a parent', () => {
            const root = createTempRepository();
            try {
                const source = join(root, 'app/app.vue');
                mkdirSync(resolve(source, '..'), {recursive: true});
                writeFileSync(source, '<template>1</template>\n', 'utf8');
                const first = commitAll(root, 'first root commit');
                writeFileSync(source, '<template>2</template>\n', 'utf8');
                const second = commitAll(root, 'second commit');

                for (const [before, head] of [
                    ['0000000000000000000000000000000000000000', first],
                    ['0000000000000000000000000000000000000000', second],
                    ['', second],
                ]) {
                    const base = runPushDiffBase(root, before ?? '', head ?? '');
                    expect(base).toBe('unavailable-push-base');
                    expect(runClassifierForRange(root, base, head ?? '', {event: 'push'}).files).toBeNull();
                }
            } finally {
                removeTemporaryDirectorySync(root);
            }
        });

        it.skipIf(process.platform === 'win32')(
            'intersects push runs, ignores in-flight before, and proves merged PR trees even when workflow_runs.pull_requests is empty',
            () => {
                const root = createTempRepository();
                const fakeBin = mkdtempSync(join(tmpdir(), 'evb-fake-gh-'));
                try {
                    const filePath = join(root, 'app/app.vue');
                    mkdirSync(resolve(filePath, '..'), {recursive: true});
                    writeFileSync(filePath, '<template>v1</template>\n', 'utf8');
                    const provedOld = commitAll(root, 'proved old');

                    writeFileSync(filePath, '<template>v2</template>\n', 'utf8');
                    const inFlightBefore = commitAll(root, 'in-flight before');

                    runGit(root, ['checkout', '-q', '-b', 'feature']);
                    writeFileSync(filePath, '<template>v3</template>\n', 'utf8');
                    const prHead = commitAll(root, 'pr head');

                    runGit(root, ['checkout', '-q', '-']);
                    runGit(root, ['merge', '--quiet', '--no-ff', 'feature', '-m', 'merge feature']);
                    const mergeHead = runGit(root, ['rev-parse', 'HEAD']);

                    const fakeGh = join(fakeBin, 'gh');
                    writeFileSync(
                        fakeGh,
                        `#!/usr/bin/env bash
set -euo pipefail
exec "${process.execPath}" --input-type=module -e '
  const args = process.argv.slice(1);
  const query = args.join(" ");
  const jqIndex = args.indexOf("--jq");
  const jqFilter = jqIndex === -1 ? "" : (args[jqIndex + 1] ?? "");
  if (query.includes("event=push")) {
    const runs = JSON.parse(process.env.FAKE_PUSH_RUNS_JSON ?? "{\\"workflow_runs\\":[]}").workflow_runs;
    for (const run of runs) {
      if (run.status === "completed" && run.conclusion === "success") {
        console.log(run.head_sha);
      }
    }
  } else if (query.includes("/commits/${mergeHead}/pulls")) {
    if (!jqFilter.includes("env.GITHUB_REF_NAME") || !jqFilter.includes("env.HEAD_SHA") || !jqFilter.includes("env.PR_HEAD_SHA")) {
      process.exit(2);
    }
    const pulls = JSON.parse(process.env.FAKE_MERGE_PULLS_JSON ?? "[]");
    const count = pulls.filter(pr =>
      pr.merged_at != null
      && pr.merge_commit_sha === process.env.HEAD_SHA
      && pr.head?.sha === process.env.PR_HEAD_SHA
      && pr.base?.ref === process.env.GITHUB_REF_NAME
    ).length;
    console.log(String(count));
  } else if (query.includes("/commits/${prHead}/pulls")) {
    if (!jqFilter.includes("env.GITHUB_REF_NAME") || !jqFilter.includes("env.HEAD_SHA") || !jqFilter.includes("env.PR_HEAD_SHA")) {
      process.exit(2);
    }
    const pulls = JSON.parse(process.env.FAKE_PR_HEAD_PULLS_JSON ?? "[]");
    const count = pulls.filter(pr =>
      pr.merged_at != null
      && pr.merge_commit_sha === process.env.HEAD_SHA
      && pr.head?.sha === process.env.PR_HEAD_SHA
      && pr.base?.ref === process.env.GITHUB_REF_NAME
    ).length;
    console.log(String(count));
  } else if (query.includes("head_sha=${prHead}")) {
    const runs = JSON.parse(process.env.FAKE_PR_RUNS_JSON ?? "{\\"workflow_runs\\":[]}").workflow_runs;
    for (const run of runs) {
      if (run.status === "completed" && run.conclusion === "success" && (run.event === "push" || run.event === "pull_request")) {
        console.log(run.event + " " + String(run.id ?? ""));
      }
    }
  } else if (query.includes("/actions/runs/") && query.includes("/jobs")) {
    if (!jqFilter.includes("env.EXPECTED_JOB")) {
      process.exit(2);
    }
    const match = /\\/actions\\/runs\\/(\\d+)\\/jobs/u.exec(query);
    const runId = match?.[1] ?? "";
    const jobsByRun = JSON.parse(process.env.FAKE_RUN_JOBS_JSON ?? "{}");
    const jobs = Array.isArray(jobsByRun[runId]) ? jobsByRun[runId] : [];
    const successfulJobs = new Set(jobs.filter(job => job.conclusion === "success").map(job => job.name));
    const requiredJobs = [process.env.EXPECTED_JOB, "gates_ok"];
    console.log(String(requiredJobs.filter(name => successfulJobs.has(name)).length));
  } else {
    process.exit(1);
  }
' -- "$@"
`,
                        'utf8',
                    );
                    chmodSync(fakeGh, 0o755);

                    const baseEnv = {
                        GITHUB_REF_NAME: 'main',
                        GITHUB_REPOSITORY: 'evb0110/evb-viewer',
                        PATH: `${fakeBin}${delimiter}${process.env.PATH ?? ''}`,
                    };

                    const pushRuns = (
                        runs: Array<{
                            conclusion: string | null;
                            head_sha: string;
                            status: string;
                        }>,
                    ) => JSON.stringify({workflow_runs: runs});

                    const prRuns = (
                        runs: Array<{
                            conclusion: string | null;
                            event: string;
                            id: number;
                            pull_requests?: Array<{base: {ref: string}}>;
                            status: string;
                        }>,
                    ) => JSON.stringify({workflow_runs: runs});

                    const runJobs = (jobsByRun: Record<number, Array<{conclusion: string | null; name: string}>>) =>
                        JSON.stringify(jobsByRun);

                    const mergedPulls = (
                        pulls: Array<{
                            base: {ref: string};
                            head: {sha: string};
                            merge_commit_sha: string | null;
                            merged_at: string | null;
                        }>,
                    ) => JSON.stringify(pulls);

                    const provedBeforePushRuns = pushRuns([
                        {
                            conclusion: 'success',
                            head_sha: inFlightBefore,
                            status: 'completed',
                        },
                        {
                            conclusion: 'success',
                            head_sha: provedOld,
                            status: 'completed',
                        },
                    ]);

                    // Real GitHub post-merge workflow_runs payloads have pull_requests: [].
                    const passingPrRunsWithEmptyPullRequests = prRuns([
                        {
                            conclusion: 'success',
                            event: 'pull_request',
                            id: 101,
                            pull_requests: [],
                            status: 'completed',
                        },
                    ]);

                    const mainBaseJob = {conclusion: 'success', name: 'Changed Area Detection (base:main)'};
                    const gatesOkJob = {conclusion: 'success', name: 'gates_ok'};
                    const mainBaseRunJobs = runJobs({101: [mainBaseJob, gatesOkJob]});

                    const matchingMergedPr = mergedPulls([
                        {
                            base: {ref: 'main'},
                            head: {sha: prHead},
                            merge_commit_sha: mergeHead,
                            merged_at: '2026-11-30T10:00:00Z',
                        },
                    ]);

                    // Case 1: `inFlightBefore` is in_progress (not completed success);
                    // walks back to `provedOld` and does NOT prove the merge tree.
                    const baseWhenInFlight = runPushDiffBase(root, inFlightBefore, mergeHead, {
                        ...baseEnv,
                        FAKE_MERGE_PULLS_JSON: matchingMergedPr,
                        FAKE_PR_RUNS_JSON: passingPrRunsWithEmptyPullRequests,
                        FAKE_PUSH_RUNS_JSON: pushRuns([
                            {
                                conclusion: null,
                                head_sha: inFlightBefore,
                                status: 'in_progress',
                            },
                            {
                                conclusion: 'success',
                                head_sha: provedOld,
                                status: 'completed',
                            },
                        ]),
                        FAKE_RUN_JOBS_JSON: mainBaseRunJobs,
                    });
                    expect(baseWhenInFlight).toBe(provedOld);

                    // Case 2: `inFlightBefore` IS proved and merged PR targeting `main` passed CI
                    // against `base:main` (even though workflow_runs.pull_requests is []) -> returns `mergeHead`.
                    const baseWhenProved = runPushDiffBase(root, inFlightBefore, mergeHead, {
                        ...baseEnv,
                        FAKE_MERGE_PULLS_JSON: matchingMergedPr,
                        FAKE_PR_RUNS_JSON: passingPrRunsWithEmptyPullRequests,
                        FAKE_PUSH_RUNS_JSON: provedBeforePushRuns,
                        FAKE_RUN_JOBS_JSON: mainBaseRunJobs,
                    });
                    expect(baseWhenProved).toBe(mergeHead);

                    for (const aggregate of [
                        {conclusion: 'success', name: 'draft_gates'},
                        {conclusion: 'failure', name: 'gates_ok'},
                    ]) {
                        const baseWithoutPassingGates = runPushDiffBase(root, inFlightBefore, mergeHead, {
                            ...baseEnv,
                            FAKE_MERGE_PULLS_JSON: matchingMergedPr,
                            FAKE_PR_RUNS_JSON: passingPrRunsWithEmptyPullRequests,
                            FAKE_PUSH_RUNS_JSON: provedBeforePushRuns,
                            FAKE_RUN_JOBS_JSON: runJobs({101: [mainBaseJob, aggregate]}),
                        });
                        expect(baseWithoutPassingGates, aggregate.name).toBe(inFlightBefore);
                    }

                    // Case 2b: `commits/{mergeHead}/pulls` lags and returns [], but `commits/{prHead}/pulls`
                    // returns the merged PR -> still returns `mergeHead`.
                    const baseWhenMergePullsLags = runPushDiffBase(root, inFlightBefore, mergeHead, {
                        ...baseEnv,
                        FAKE_MERGE_PULLS_JSON: mergedPulls([]),
                        FAKE_PR_HEAD_PULLS_JSON: matchingMergedPr,
                        FAKE_PR_RUNS_JSON: passingPrRunsWithEmptyPullRequests,
                        FAKE_PUSH_RUNS_JSON: provedBeforePushRuns,
                        FAKE_RUN_JOBS_JSON: mainBaseRunJobs,
                    });
                    expect(baseWhenMergePullsLags).toBe(mergeHead);

                    // Case 2c: a passing `push` run on `prHead` also proves the tree without needing a PR job check.
                    const baseWhenPushRunPassed = runPushDiffBase(root, inFlightBefore, mergeHead, {
                        ...baseEnv,
                        FAKE_MERGE_PULLS_JSON: matchingMergedPr,
                        FAKE_PR_RUNS_JSON: prRuns([
                            {
                                conclusion: 'success',
                                event: 'push',
                                id: 102,
                                status: 'completed',
                            },
                        ]),
                        FAKE_PUSH_RUNS_JSON: provedBeforePushRuns,
                    });
                    expect(baseWhenPushRunPassed).toBe(mergeHead);

                    // Case 3: `inFlightBefore` IS proved, but PR targeted a DIFFERENT branch ->
                    // falls back to `inFlightBefore`, NOT `mergeHead`.
                    const wrongBranchPr = mergedPulls([
                        {
                            base: {ref: 'other-branch'},
                            head: {sha: prHead},
                            merge_commit_sha: mergeHead,
                            merged_at: '2026-11-30T10:00:00Z',
                        },
                    ]);
                    const baseWhenPrTargetedOtherBranch = runPushDiffBase(root, inFlightBefore, mergeHead, {
                        ...baseEnv,
                        FAKE_MERGE_PULLS_JSON: wrongBranchPr,
                        FAKE_PR_HEAD_PULLS_JSON: wrongBranchPr,
                        FAKE_PR_RUNS_JSON: passingPrRunsWithEmptyPullRequests,
                        FAKE_PUSH_RUNS_JSON: provedBeforePushRuns,
                        FAKE_RUN_JOBS_JSON: mainBaseRunJobs,
                    });
                    expect(baseWhenPrTargetedOtherBranch).toBe(inFlightBefore);

                    // Case 3b: PR was retargeted to `main` after CI only ran against an integration branch ->
                    // `Changed Area Detection` job base does not match `main`, so fall back to `inFlightBefore`.
                    const baseWhenRetargetedAfterCi = runPushDiffBase(root, inFlightBefore, mergeHead, {
                        ...baseEnv,
                        FAKE_MERGE_PULLS_JSON: matchingMergedPr,
                        FAKE_PR_RUNS_JSON: passingPrRunsWithEmptyPullRequests,
                        FAKE_PUSH_RUNS_JSON: provedBeforePushRuns,
                        FAKE_RUN_JOBS_JSON: runJobs({
                            101: [{conclusion: 'success', name: 'Changed Area Detection (base:feature/integration)'}, gatesOkJob],
                        }),
                    });
                    expect(baseWhenRetargetedAfterCi).toBe(inFlightBefore);

                    // Case 4: `inFlightBefore` IS proved and PR matches `main`, but PR head has no passing run ->
                    // falls back to `inFlightBefore`, NOT `mergeHead`.
                    const baseWhenPrUnproved = runPushDiffBase(root, inFlightBefore, mergeHead, {
                        ...baseEnv,
                        FAKE_MERGE_PULLS_JSON: matchingMergedPr,
                        FAKE_PR_RUNS_JSON: prRuns([]),
                        FAKE_PUSH_RUNS_JSON: provedBeforePushRuns,
                    });
                    expect(baseWhenPrUnproved).toBe(inFlightBefore);

                    // Case 5: `inFlightBefore` IS proved and PR head passed, but the merge commit
                    // modified the tree (evil merge) -> falls back to `inFlightBefore`.
                    writeFileSync(filePath, '<template>evil-merge</template>\n', 'utf8');
                    runGit(root, ['add', '--all']);
                    runGit(root, ['commit', '--quiet', '--amend', '--no-edit']);
                    const evilMergeHead = runGit(root, ['rev-parse', 'HEAD']);
                    const baseWhenTreeDiffers = runPushDiffBase(root, inFlightBefore, evilMergeHead, {
                        ...baseEnv,
                        FAKE_MERGE_PULLS_JSON: matchingMergedPr,
                        FAKE_PR_RUNS_JSON: passingPrRunsWithEmptyPullRequests,
                        FAKE_PUSH_RUNS_JSON: provedBeforePushRuns,
                        FAKE_RUN_JOBS_JSON: mainBaseRunJobs,
                    });
                    expect(baseWhenTreeDiffers).toBe(inFlightBefore);

                    // Case 6: force-push where `before` is not an ancestor of `head` ->
                    // returns `unavailable-push-base` instead of accepting a non-ancestor SHA.
                    runGit(root, ['checkout', '-q', '--orphan', 'rewritten']);
                    writeFileSync(filePath, '<template>rewritten</template>\n', 'utf8');
                    const rewrittenHead = commitAll(root, 'rewritten history');
                    const baseOnForcePush = runPushDiffBase(root, inFlightBefore, rewrittenHead, {
                        ...baseEnv,
                        FAKE_MERGE_PULLS_JSON: matchingMergedPr,
                        FAKE_PR_RUNS_JSON: passingPrRunsWithEmptyPullRequests,
                        FAKE_PUSH_RUNS_JSON: provedBeforePushRuns,
                        FAKE_RUN_JOBS_JSON: mainBaseRunJobs,
                    });
                    expect(baseOnForcePush).toBe('unavailable-push-base');
                } finally {
                    removeTemporaryDirectorySync(fakeBin);
                    removeTemporaryDirectorySync(root);
                }
            },
        );
    });

    describe('selectLocalPrelandChecks (--local-preland)', () => {
        it('selects the staged-only project for WASM spec edits and includes it for WASM runtime edits', () => {
            const spec = 'tests/integration/wasm/desktopPdfPageOpsWasmContract.test.ts';
            expect(classifyChangedFiles([spec], {event: 'pull_request'}).selected).toEqual(BASE_JOBS);
            expect(selectLocalPrelandChecks([spec])).toMatchObject({
                unit_projects: ['integration-wasm'],
                needs_wasm: true,
                needs_desktop_build: false,
                needs_native_integration: false,
                browser_specs: [],
                electron_lanes: [],
            });

            for (const file of [
                'tests/integration/stagedWasmFixture.ts',
                'packages/node-runtime/pdfImageCombineHostWasmRunner.ts',
                'packages/wasm-runtime/invoke.ts',
                'electron/features/image-export/main/djvuImageExport.ts',
                'app/platform/browser/nativeWasmTool.ts',
                'native/pdf-page-ops/src/wasm.rs',
                'scripts/ensure-wasm-artifacts.mjs',
            ]) {
                expect(classifyChangedFiles([file], {event: 'pull_request'}).selected, file).toEqual(
                    expect.arrayContaining(['unit', 'build_wasm']),
                );
                const plan = selectLocalPrelandChecks([file]);
                expect(plan.unit_projects, file).toContain('integration-wasm');
                expect(plan.needs_wasm, file).toBe(true);
            }
        });

        it('selects affected browser specs and full Electron E2E lanes for UI, save/optimize, and DjVu edits', () => {
            const mobileLayout = selectLocalPrelandChecks([
                'app/modules/workspace-shell/components/AppShellRoot.css',
                'app/modules/workspace-shell/components/DocumentWorkspaceTab.vue',
                'app/components/toolbar/ToolbarOverflowMenu.vue',
            ]);
            expect(mobileLayout.unit_projects).toEqual(['unit-app']);
            expect(mobileLayout.browser_specs).toEqual(
                expect.arrayContaining([
                    'tests/integration/browser/responsiveWorkspaceUi.test.ts',
                    'tests/integration/browser/workspaceMenuCommandsUi.test.ts',
                ]),
            );
            expect(mobileLayout.electron_lanes).toEqual(['e2e-viewer']);
            expect(mobileLayout.recommend_linux_host).toBe(true);

            const appMenuAndSettings = selectLocalPrelandChecks([
                'app/components/settings/SettingsContent.vue',
                'app/components/toolbar/ToolbarAppMenu.vue',
            ]);
            expect(appMenuAndSettings.unit_projects).toEqual(['unit-app']);
            expect(appMenuAndSettings.browser_specs).toEqual([
                'tests/integration/browser/documentSettingsUi.test.ts',
                'tests/integration/browser/documentStartupUi.test.ts',
                'tests/integration/browser/workspaceMenuCommandsUi.test.ts',
            ]);
            expect(appMenuAndSettings.electron_lanes).toEqual(['e2e-smoke']);
            expect(appMenuAndSettings.recommend_linux_host).toBe(true);

            const menuBindings = selectLocalPrelandChecks(['app/modules/workspace-shell/menu/registerTabsMenuBindings.ts']);
            expect(menuBindings.browser_specs).toContain('tests/integration/browser/workspaceMenuCommandsUi.test.ts');
            expect(menuBindings.electron_lanes).toEqual(expect.arrayContaining(['e2e-documents', 'e2e-smoke']));
            expect(menuBindings.electron_lanes).not.toContain('e2e-viewer');

            const optimizeSave = selectLocalPrelandChecks([
                'app/modules/pdf-viewer/components/PdfOptimizeDialog.vue',
                'electron/features/documents/main/pdfOptimization.ts',
            ]);
            expect(optimizeSave.electron_lanes).toEqual(expect.arrayContaining(['e2e-save', 'e2e-viewer', 'e2e-documents']));
            expect(optimizeSave.browser_specs).toContain('tests/integration/browser/documentOptimizeSaveUi.test.ts');
            expect(optimizeSave.needs_native_integration).toBe(true);

            const optimizeMainOnly = selectLocalPrelandChecks(['electron/features/documents/main/pdfOptimization.ts']);
            expect(optimizeMainOnly.electron_lanes).toEqual(expect.arrayContaining(['e2e-save', 'e2e-documents']));
            expect(optimizeMainOnly.browser_specs).toContain('tests/integration/browser/documentOptimizeSaveUi.test.ts');
            expect(optimizeMainOnly.needs_native_integration).toBe(true);

            const browserRunnerOnly = selectLocalPrelandChecks(['scripts/run-browser-integration.mjs']);
            expect(browserRunnerOnly.unit_projects).toEqual(['unit-scripts']);
            expect(browserRunnerOnly.browser_specs).toContain('tests/integration/browser/documentStartupUi.test.ts');
            expect(browserRunnerOnly.recommend_linux_host).toBe(true);

            const djvuLogging = selectLocalPrelandChecks(['electron/features/djvu/main/djvuConversion.ts']);
            expect(djvuLogging.electron_lanes).toEqual(['e2e-documents']);
            expect(djvuLogging.browser_specs).toContain('tests/integration/browser/browserDjvuConversionUi.test.ts');
        });

        it('keeps docs-only and direct test-only edits surgical without false fan-out', () => {
            const docsOnly = selectLocalPrelandChecks(['README.md', 'native/README.md']);
            expect(docsOnly.unit_projects).toEqual([]);
            expect(docsOnly.browser_specs).toEqual([]);
            expect(docsOnly.electron_lanes).toEqual([]);
            expect(docsOnly.needs_rust).toBe(false);
            expect(docsOnly.needs_native_integration).toBe(false);
            expect(docsOnly.needs_scan_cleanup_oracles).toBe(false);
            expect(docsOnly.recommend_linux_host).toBe(false);
            expect(docsOnly.commands).toEqual([]);

            const directBrowserTest = selectLocalPrelandChecks(['tests/integration/browser/browserDocumentCrashRecoveryUi.test.ts']);
            expect(directBrowserTest.browser_specs).toEqual(['tests/integration/browser/browserDocumentCrashRecoveryUi.test.ts']);
            expect(directBrowserTest.electron_lanes).toEqual([]);
        });

        it('emits JSON local pre-land plan from the CLI --local-preland flag', () => {
            const result = spawnSync(
                process.execPath,
                [classifierPath, '--local-preland', '--file=app/modules/pdf-viewer/components/PdfViewerPage.vue'],
                {encoding: 'utf8'},
            );
            expect(result.status, result.stderr).toBe(0);
            const parsed = JSON.parse(result.stdout) as ILocalPrelandPlan;
            expect(parsed.unit_projects).toEqual(['unit-app']);
            expect(parsed.electron_lanes).toEqual(['e2e-viewer']);
            expect(parsed.commands).toEqual(
                expect.arrayContaining([
                    'pnpm run lint && pnpm run typecheck',
                    'bash scripts/test-electron-e2e-headless.sh --no-build e2e-viewer',
                ]),
            );
        });
    });
});
