import {mkdirSync, mkdtempSync, readFileSync, rmSync, unlinkSync, writeFileSync} from 'node:fs';
import {tmpdir} from 'node:os';
import {join, resolve} from 'node:path';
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
const BROWSER_AND_ELECTRON_JOBS = [...BASE_JOBS, 'strict_build', 'browser_integration', 'electron_e2e'];
const ELECTRON_TEST = 'tests/e2e/electron/smoke/newDocument.e2e.test.ts';
const BROWSER_TEST = 'tests/integration/browser/documentLifecycle.test.ts';

describe('changed-area classifier', () => {
    it('selects browser integration and all Electron lanes for app changes', () => {
        const selection = classifyChangedFiles(['app/app.vue'], {event: 'pull_request'});
        expect(selection.selected).toEqual(BROWSER_AND_ELECTRON_JOBS);
        expect(selection.lanes).toEqual(ALL_LANES);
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
    });

    describe('selectLocalPrelandChecks (--local-preland)', () => {
        it('selects affected browser specs and full Electron E2E lanes for UI, save/optimize, and DjVu edits', () => {
            const mobileLayout = selectLocalPrelandChecks([
                'app/modules/workspace-shell/components/AppShellRoot.css',
                'app/modules/workspace-shell/components/DocumentWorkspaceTab.vue',
                'app/components/toolbar/ToolbarOverflowMenu.vue',
            ]);
            expect(mobileLayout.unit_projects).toEqual(['unit-app']);
            expect(mobileLayout.browser_specs).toEqual(
                expect.arrayContaining(['tests/integration/browser/workspaceMenuCommandsUi.test.ts']),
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
    });
});
