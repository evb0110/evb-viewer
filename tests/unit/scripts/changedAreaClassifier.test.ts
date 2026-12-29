import {
    chmodSync,
    cpSync,
    existsSync,
    mkdirSync,
    mkdtempSync,
    readdirSync,
    readFileSync,
    rmSync,
    statSync,
    unlinkSync,
    writeFileSync,
} from 'node:fs';
import { cp, mkdtemp } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { dirname, join, posix, resolve } from 'node:path';
import { pathToFileURL } from 'node:url';
import { promisify } from 'node:util';
import { removeTemporaryDirectory, removeTemporaryDirectorySync } from '@tests/helpers/removeTemporaryDirectory';
import { execFile, spawnSync } from 'node:child_process';
import { afterAll, beforeAll, describe, expect, it } from 'vitest';
import { parse as parseYaml } from 'yaml';
import { STAGED_WASM_TESTS } from '@scripts/ci/staged-wasm-tests.mjs';
import { vitestProjects } from '../../../vitest.shared.config';

const execFileAsync = promisify(execFile);

const classifierPath = resolve(process.cwd(), 'scripts/ci/classify-changed-areas.mjs');
const lanesTablePath = resolve(process.cwd(), 'scripts/ci/lanes.ts');
const desktopIntegrationTestsPath = resolve(process.cwd(), 'desktop/scripts/needs-integration-tests.mjs');
const pushDiffBasePath = resolve(process.cwd(), 'scripts/ci/push-diff-base.sh');
const lanesModulePath = resolve(process.cwd(), 'scripts/electron-e2e-lanes.mjs');

interface IChangedAreaSelection {
    browser_specs: string[];
    desktopFocus?: boolean;
    desktopOnly?: boolean;
    docsOnly: boolean;
    fallback_reasons: { file: string | null; pattern: string; selected: string }[];
    lanes: string[];
    packaged_smoke: boolean;
    reusedBaseline?: { runId: string; attempt: string; wasmAttempt: string; commit: string } | null;
    rust_crates: string[];
    rust_shards: IRustShard[];
    rust_catastrophe: boolean;
    desktop_crates: string[];
    complete_set: boolean;
    selected: string[];
    wasmCacheHit: boolean;
}

interface IElectronLane {
    directory: string;
    name: string;
}

interface ILocalPrelandPlan {
    browser_specs: string[];
    commands: string[];
    electron_lanes: string[];
    fallback_reasons: { file: string | null; pattern: string; selected: string }[];
    needs_android_build: boolean;
    needs_android_e2e: boolean;
    needs_desktop_build: boolean;
    needs_landing: boolean;
    needs_native_integration: boolean;
    needs_rust: boolean;
    needs_scan_cleanup_catastrophe: boolean;
    needs_scan_cleanup_oracles: boolean;
    needs_wasm: boolean;
    needs_windows_gate: boolean;
    needs_windows_packaging: boolean;
    packaged_smoke: boolean;
    recommend_linux_host: boolean;
    required_host_gates: { host: string; gates: string[] }[];
    selected_ci_jobs: string[];
    unit_projects: string[];
}

interface IRustShard {
    cache_key: string;
    crates: string[];
    exclude: string[];
    needs_pdf_tools: boolean;
    save_cache: boolean;
    shard: string;
    targets: 'all' | 'lib' | 'lib-bins' | 'suite' | 'suite-bins';
    workspace_checks: boolean;
}

interface IUnitAppShard {
    projects: string[];
    shard: number;
}

interface IBrowserShardEntry {
    id: string;
    mode: 'esbuild' | 'nuxt';
    shard: number;
    shardCount: number;
    maxWorkers: number;
    needsAppServer: boolean;
    needsTessdata: boolean;
    needsDjvu: boolean;
}

interface IDesktopNativeMatrixEntry {
    os: string;
    target: string;
    mode: 'full' | 'check';
    label: string;
}

interface IChangedAreaClassifierModule {
    ALL_GATED_JOBS: readonly string[];
    FULL_CI_LABEL: string;
    classifyChangedFiles: (
        files: string[] | null,
        options?: {
            event?: string;
            ref?: string;
            desktopFocus?: boolean;
            fileExists?: (file: string) => boolean;
            prLabels?: readonly string[];
            lanes?: IElectronLane[];
            readCargoWorkspace?: () => { name: string; manifest_path: string; dependencies: { path?: string | null }[] }[];
            reusedBaseline?: { runId: string; attempt: string; wasmAttempt: string; commit: string } | null;
            wasmCacheHit?: boolean;
        },
    ) => IChangedAreaSelection;
    expandBrowserIntegrationShardMatrix: (browserSpecs: readonly string[]) => number[];
    expandDesktopNativeMatrix: (desktopSelected: boolean, completeSet: boolean, event?: string) => IDesktopNativeMatrixEntry[];
    expandSplitBrowserIntegrationShards: (browserSpecs: readonly string[]) => {
        esbuild: IBrowserShardEntry[];
        nuxt: IBrowserShardEntry[];
    };
    expandRustShardMatrix: (rustSelected: boolean, rustCrates?: readonly string[]) => IRustShard[];
    expandUnitAppShardMatrix: (unitAppSelected: boolean) => IUnitAppShard[];
    matchesChangedAreaPattern: (filePath: string, pattern: string) => boolean;
    selectsPackagingScripts: (files: readonly string[] | null, event: string) => boolean;
    requireWorkflowGates: (needs: Record<string, { result: string; outputs?: Record<string, string | undefined> }>, event: string) => void;
    runLocalPrelandPlan: (
        plan: ILocalPrelandPlan,
        options?: {
            runCommand?: (command: string) => number;
            stderr?: (chunk: string) => void;
            stdout?: (chunk: string) => void;
        },
    ) => { completed: string[]; exitCode: number; failedCommand: string | null; ok: boolean };
    selectLocalPrelandChecks: (
        files: string[] | null,
        options?: {
            fileExists?: (file: string) => boolean;
            lanes?: IElectronLane[];
            readCargoWorkspace?: () => { name: string; manifest_path: string; dependencies: { path?: string | null }[] }[];
        },
    ) => ILocalPrelandPlan;
}

interface IElectronLanesModule {
    listRequiredElectronE2ELanes: () => IElectronLane[];
    expandElectronE2ELaneMatrix: (lanes: string[]) => {
        id: string;
        label: string;
        primaryLane: string;
        lanes: string[];
        aptGroup: string;
        needsTessdata: boolean;
        shardSpec: string;
    }[];
}

function runGit(cwd: string, args: string[]) {
    const result = spawnSync('git', ['-c', 'commit.gpgSign=false', ...args], {
        cwd,
        encoding: 'utf8',
    });
    expect(result.status, result.stderr).toBe(0);
    return result.stdout.trim();
}

let tempRepoTemplate: string | null = null;

beforeAll(() => {
    const root = mkdtempSync(join(tmpdir(), 'evb-changed-areas-template-'));
    runGit(root, ['init', '--quiet']);
    runGit(root, ['config', 'user.email', 'classifier@example.test']);
    runGit(root, ['config', 'user.name', 'Changed Area Classifier']);
    tempRepoTemplate = root;
});

afterAll(async () => {
    if (tempRepoTemplate) {
        await removeTemporaryDirectory(tempRepoTemplate);
        tempRepoTemplate = null;
    }
});

function createTempRepository() {
    const root = mkdtempSync(join(tmpdir(), 'evb-changed-areas-git-'));
    if (tempRepoTemplate) {
        cpSync(tempRepoTemplate, root, { recursive: true });
        return root;
    }
    runGit(root, ['init', '--quiet']);
    runGit(root, ['config', 'user.email', 'classifier@example.test']);
    runGit(root, ['config', 'user.name', 'Changed Area Classifier']);
    return root;
}

async function runGitAsync(cwd: string, args: string[]) {
    const { stdout } = await execFileAsync('git', ['-c', 'commit.gpgSign=false', ...args], {
        cwd,
        encoding: 'utf8',
    });
    return stdout.trim();
}

async function createTempRepositoryAsync() {
    const root = await mkdtemp(join(tmpdir(), 'evb-changed-areas-git-'));
    if (tempRepoTemplate) {
        await cp(tempRepoTemplate, root, { recursive: true });
        return root;
    }
    await runGitAsync(root, ['init', '--quiet']);
    await runGitAsync(root, ['config', 'user.email', 'classifier@example.test']);
    await runGitAsync(root, ['config', 'user.name', 'Changed Area Classifier']);
    return root;
}

function commitAll(root: string, message: string) {
    runGit(root, ['add', '--all']);
    runGit(root, ['commit', '--quiet', '-m', message]);
    return runGit(root, ['rev-parse', 'HEAD']);
}

async function commitAllAsync(root: string, message: string) {
    await runGitAsync(root, ['add', '--all']);
    await runGitAsync(root, ['commit', '--quiet', '-m', message]);
    return runGitAsync(root, ['rev-parse', 'HEAD']);
}

async function runClassifierForRangeAsync(
    root: string,
    base: string,
    head: string,
    options: {
        event?: string;
        includeWorktree?: boolean;
        labels?: readonly string[];
        outputFile?: string;
        ref?: string;
    } = {},
) {
    const arguments_ = [classifierPath, `--base=${base}`, `--head=${head}`];
    if (options.event) {
        arguments_.push(`--event=${options.event}`);
    }
    if (options.includeWorktree) {
        arguments_.push('--include-worktree');
    }
    const { stdout } = await execFileAsync(process.execPath, arguments_, {
        cwd: root,
        encoding: 'utf8',
        env: {
            ...process.env,
            GITHUB_OUTPUT: options.outputFile,
            GITHUB_REF: options.ref ?? '',
            PR_LABELS_JSON: JSON.stringify(options.labels ?? []),
        },
    });
    return JSON.parse(stdout) as IChangedAreaSelection & { files: string[] | null };
}

async function runLocalClassifierAsync(args: string[], cwd = process.cwd()) {
    const { stdout } = await execFileAsync(process.execPath, [classifierPath, '--local-preland', ...args], {
        cwd,
        encoding: 'utf8',
    });
    return JSON.parse(stdout) as ILocalPrelandPlan & { files: string[] | null };
}

function runLocalClassifier(args: string[], cwd = process.cwd()) {
    const result = spawnSync(process.execPath, [classifierPath, '--local-preland', ...args], { cwd, encoding: 'utf8' });
    expect(result.status, result.stderr).toBe(0);
    return JSON.parse(result.stdout) as ILocalPrelandPlan & { files: string[] | null };
}

async function runPushDiffBase(root: string, before: string, head: string, extraEnv: Record<string, string> = {}) {
    const bash = process.platform === 'win32' ? resolve(await runGitAsync(root, ['--exec-path']), '../../../bin/bash.exe') : 'bash';
    const { stdout } = await execFileAsync(bash, [pushDiffBasePath, before, head], {
        cwd: root,
        encoding: 'utf8',
        env: {
            ...process.env,
            ...extraEnv,
        },
    });
    return stdout.trim();
}

const {
    ALL_GATED_JOBS,
    FULL_CI_LABEL,
    classifyChangedFiles,
    expandBrowserIntegrationShardMatrix,
    expandDesktopNativeMatrix,
    expandSplitBrowserIntegrationShards,
    expandRustShardMatrix,
    expandUnitAppShardMatrix,
    matchesChangedAreaPattern,
    requireWorkflowGates,
    runLocalPrelandPlan,
    selectLocalPrelandChecks,
    selectsPackagingScripts,
} = (await import(pathToFileURL(classifierPath).href)) as IChangedAreaClassifierModule;
const { needsDesktopIntegrationTestsForOs } = (await import(pathToFileURL(desktopIntegrationTestsPath).href)) as {
    needsDesktopIntegrationTestsForOs: (desktopDir: string, runnerOs: string) => boolean;
};
const lanesTable = (await import(pathToFileURL(lanesTablePath).href)) as {
    CI_LANES: readonly {
        id: string;
        workflows: readonly { file: string; jobId: string }[];
        tier: Readonly<Record<'desktop-focus' | 'full', string>>;
        inputs: readonly string[];
        platform: string;
        reason: string;
        afterMerge?: true;
    }[];
    CI_POLICY_MODE: 'desktop-focus' | 'full';
    listAfterMergeLaneIds: () => string[];
    listDeclaredWorkflowJobIds: (file: 'ci.yml' | 'platform-breakpoint.yml' | 'ci-nightly.yml') => string[];
    selectBreakpointJobs: (mode?: 'desktop-focus' | 'full', platform?: 'all' | 'mac') => string[];
    selectBreakpointLanes: (mode?: 'desktop-focus' | 'full', platform?: 'all' | 'mac') => readonly { id: string }[];
    selectReleaseGateRequirements: (
        channel: 'stable' | 'nightly-electron' | 'android' | 'nightly-next',
        mode?: 'desktop-focus' | 'full',
    ) => {
        mode: string;
        requireFullCi: boolean;
        requirePlatformBreakpoint: boolean;
        deferredLanes: readonly string[];
        breakpointLanes: readonly string[];
    };
};
const { expandElectronE2ELaneMatrix, listRequiredElectronE2ELanes } = (await import(
    pathToFileURL(lanesModulePath).href
)) as IElectronLanesModule;
const REQUIRED_LANES = listRequiredElectronE2ELanes();
const ALL_LANES = REQUIRED_LANES.map((lane) => lane.name).sort();
const BASE_JOBS = ['publication_policy', 'lint', 'typecheck', 'unit_app', 'unit', 'unit_wasm', 'build_wasm'];
const BROWSER_AND_ELECTRON_JOBS = [...BASE_JOBS, 'strict_build', 'browser_integration', 'electron_e2e'];
const ELECTRON_HELPER_JOBS = [...BASE_JOBS, 'strict_build', 'native_pdf_integration', 'browser_integration', 'electron_e2e'];
const PRODUCT_JOBS = [
    ...BASE_JOBS,
    'strict_build',
    'native_pdf_integration',
    'windows_atomic_pdf_replacement',
    'browser_integration',
    'electron_e2e',
];
const DESKTOP_PRODUCT_JOBS = [...BASE_JOBS, 'strict_build', 'native_pdf_integration', 'windows_atomic_pdf_replacement', 'electron_e2e'];
const NATIVE_AND_ARTIFACT_JOBS = [...PRODUCT_JOBS.slice(0, -1), 'scan_cleanup_oracles', 'electron_e2e'];
const ARTIFACT_JOBS = [...NATIVE_AND_ARTIFACT_JOBS];
const NATIVE_RUNTIME_JOBS = NATIVE_AND_ARTIFACT_JOBS.toSpliced(BASE_JOBS.length, 0, 'rust');
/** A pull request that asks for the complete set, so path routing shows every lane. */
const COMPLETE_PR = { event: 'pull_request', prLabels: [FULL_CI_LABEL] };
const RUST_PR = {
    event: 'pull_request',
    desktopFocus: false,
    readCargoWorkspace: () => [
        {
            name: 'evb-scan-cleanup',
            manifest_path: resolve('native/scan-cleanup/Cargo.toml'),
            dependencies: [{ path: resolve('native/scan-primitives') }],
        },
        { name: 'evb-pdf-search', manifest_path: resolve('native/pdf-search/Cargo.toml'), dependencies: [] },
        { name: 'evb-pdf-page-ops', manifest_path: resolve('native/pdf-page-ops/Cargo.toml'), dependencies: [] },
        { name: 'evb-windows-job-launcher', manifest_path: resolve('native/windows-job-launcher/Cargo.toml'), dependencies: [] },
        { name: 'scan-primitives', manifest_path: resolve('native/scan-primitives/Cargo.toml'), dependencies: [] },
    ],
};
const ALL_JOBS = ['publication_policy', ...ALL_GATED_JOBS];
const AFTER_MERGE_JOBS = lanesTable.listAfterMergeLaneIds();
const LANDING_SPEC = 'tests/integration/browser/landingBrowserEntry.test.ts';
const ALL_BROWSER_SPECS = runGit(process.cwd(), ['ls-files', 'tests/integration/browser'])
    .split('\n')
    .filter((file) => file.endsWith('.test.ts') && file !== LANDING_SPEC);
const OPTIMIZE_PREVIEW = 'app/modules/pdf-viewer/components/PdfOptimizePreviewCompare.vue';
const OPTIMIZE_BROWSER_SPEC = 'tests/integration/browser/documentOptimizeSaveUi.test.ts';
const BOOKMARK_CONTINUATION_SPEC = 'tests/integration/native/nativeBookmarkContinuation.test.ts';
const ELECTRON_TEST = 'tests/e2e/electron/smoke/newDocument.e2e.test.ts';
const BROWSER_TEST = 'tests/integration/browser/documentLifecycle.test.ts';

describe('changed-area classifier', () => {
    it('selects Android build and emulator tests only for Android-specific paths while leaving shared/WASM coverage to nightly and release', () => {
        const pr = COMPLETE_PR;
        for (const nonAndroidFile of [
            'app/app.vue',
            'app/platform/browser-api/rangePdf.worker.ts',
            'packages/document-store/documentDirectory.ts',
            'packages/wasm-runtime/verified.ts',
            'native/evb-engine/src/android.rs',
            'native/scan-job/src/lib.rs',
            'native/pdf-page-ops/src/incremental.rs',
            'nuxt.config.ts',
        ]) {
            const result = classifyChangedFiles([nonAndroidFile], pr);
            expect(result.selected, nonAndroidFile).not.toContain('android_build');
            expect(result.selected, nonAndroidFile).not.toContain('android_e2e');
            expect(result.fallback_reasons, nonAndroidFile).not.toContainEqual(expect.objectContaining({ pattern: 'unmatched_path' }));
        }
        for (const androidFile of [
            'android/app/src/main/AndroidManifest.xml',
            'android/app/build.gradle',
            'capacitor.config.ts',
            'app/platform/android/androidHost.ts',
            'scripts/build-android-web.mjs',
        ]) {
            const result = classifyChangedFiles([androidFile], pr);
            expect(result.selected, androidFile).toEqual(expect.arrayContaining(['build_wasm', 'android_build', 'android_e2e']));
            expect(result.fallback_reasons, androidFile).not.toContainEqual(expect.objectContaining({ pattern: 'unmatched_path' }));
        }
        expect(classifyChangedFiles(['android/app/build.gradle'], pr).lanes).toEqual([]);
        expect(selectLocalPrelandChecks(['android/app/build.gradle']).commands).toContain('pnpm run android:test');
        expect(classifyChangedFiles(['README.md'], { event: 'push', ref: 'refs/heads/main' }).selected).toEqual([
            'publication_policy',
            'lint',
        ]);
    });

    it('uses only lint and policy for documentation PRs', () => {
        const files = ['README.md', 'docs/architecture.md'];
        const options = COMPLETE_PR;
        expect(classifyChangedFiles(files, options)).toMatchObject({
            selected: ['publication_policy', 'lint'],
            docsOnly: true,
            browser_specs: [],
            lanes: [],
        });
        for (const extraFile of ['.github/workflows/ci-nightly.yml', '.husky/pre-commit', 'app/app.vue']) {
            expect(classifyChangedFiles([...files, extraFile], options)).toMatchObject({
                docsOnly: false,
                selected: expect.arrayContaining(['typecheck', 'unit_app', 'unit', 'unit_wasm', 'build_wasm']),
            });
        }
        expect(selectLocalPrelandChecks(files)).toMatchObject({ unit_projects: [], needs_wasm: false });
    });

    it('rebuilds the native catalog when its TypeScript sources change', () => {
        for (const path of [
            'packages/i18n-app/messages/ptBr.ts',
            'packages/i18n-app/locales.ts',
            'packages/i18n-core/localeDefinitions.ts',
            'packages/contracts/readerCommands.ts',
        ]) {
            expect(classifyChangedFiles([path], COMPLETE_PR).selected).toContain('desktop_native');
        }
    });

    it('rebuilds the native desktop when the assistant model manifest it embeds changes', () => {
        const selected = classifyChangedFiles(['packages/contracts/t3ModelManifest.json'], COMPLETE_PR).selected;
        expect(selected).toContain('desktop_native');
        expect(classifyChangedFiles(['electron/features/agent/assistantService.ts'], COMPLETE_PR).selected).not.toContain('desktop_native');
    });

    it('runs only desktop_native for a desktop/-only change and adds it to a mixed change', () => {
        const pr = COMPLETE_PR;
        const desktopFiles = [
            'desktop/src/main.rs',
            'desktop/Cargo.toml',
            'desktop/Cargo.lock',
            'desktop/rust-toolchain.toml',
            'desktop/README.md',
        ];
        expect(classifyChangedFiles(desktopFiles, pr)).toMatchObject({
            selected: ['publication_policy', 'desktop_native'],
            desktopOnly: true,
            docsOnly: false,
            browser_specs: [],
            lanes: [],
            rust_shards: [],
            packaged_smoke: false,
        });
        expect(selectLocalPrelandChecks(desktopFiles).commands).toEqual([
            'cd desktop && cargo fmt --check && cargo clippy --locked --all-targets -- -D warnings && cargo test --locked',
        ]);

        const mixed = classifyChangedFiles(['desktop/src/main.rs', 'app/app.vue'], pr);
        expect(mixed.desktopOnly).toBeUndefined();
        expect(mixed.selected).toEqual([...BROWSER_AND_ELECTRON_JOBS.toSpliced(BASE_JOBS.length, 0, 'desktop_native')]);
        expect(mixed.lanes).toEqual(ALL_LANES);
        expect(classifyChangedFiles(['app/app.vue'], pr).selected).not.toContain('desktop_native');

        // desktop/ Cargo files share no graph with native/, so they keep scoped Rust tests.
        expect(classifyChangedFiles(['desktop/Cargo.lock', 'native/pdf-search/src/lib.rs'], RUST_PR)).toMatchObject({
            rust_crates: ['evb-pdf-search'],
            selected: expect.arrayContaining(['rust', 'desktop_native']),
        });
    });

    it('runs lint and unit for the lint plugin and desktop gates for the desktop WASM manifest', () => {
        const lintPlugin = 'oxlint-plugin-invariants.mjs';
        const desktopManifest = 'scripts/desktopWasmManifest.mjs';
        const options = COMPLETE_PR;
        expect(classifyChangedFiles([lintPlugin], options)).toMatchObject({ selected: BASE_JOBS, lanes: [], browser_specs: [] });
        expect(selectLocalPrelandChecks([lintPlugin]).unit_projects).toEqual(['unit-scripts', 'unit-policy']);
        expect(classifyChangedFiles([desktopManifest], options)).toMatchObject({
            selected: DESKTOP_PRODUCT_JOBS,
            lanes: ['e2e-smoke'],
            browser_specs: [],
            packaged_smoke: true,
        });
        expect(selectLocalPrelandChecks([desktopManifest]).unit_projects).toEqual(['unit-electron', 'unit-scripts', 'integration-wasm']);
        expect(selectLocalPrelandChecks([desktopManifest]).commands).toContain(
            'node scripts/ensure-wasm-artifacts.mjs && node scripts/build-scan-primitives-simd-oracle.mjs && node scripts/build-native-tool.mjs --all && pnpm run build:electron && pnpm exec vitest run --project unit-electron --project unit-scripts --project integration-wasm',
        );
        expect(classifyChangedFiles([lintPlugin, desktopManifest, 'unknown/new-file.txt'], options).selected).toEqual(ALL_JOBS);
    });

    it('selects browser integration and all Electron lanes for app changes', () => {
        const selection = classifyChangedFiles(['app/app.vue'], COMPLETE_PR);
        expect(selection.selected).toEqual(BROWSER_AND_ELECTRON_JOBS);
        expect(selection.lanes).toEqual(ALL_LANES);
    });

    it('selects rust, product jobs, and scan_cleanup_oracles for native, contract, and embedded-font paths', () => {
        const fullNativeJobs = NATIVE_RUNTIME_JOBS.toSpliced(BASE_JOBS.length + 1, 0, 'scan_cleanup_catastrophe');
        // desktop/ embeds the FreeText faces, so they also select desktop_native after rust.
        const fontJobs = fullNativeJobs.toSpliced(fullNativeJobs.indexOf('rust') + 1, 0, 'desktop_native');
        for (const [file, jobs] of [
            ['native/pdf-page-ops/src/incremental.rs', NATIVE_RUNTIME_JOBS],
            ['native/pdf-search/src/lib.rs', NATIVE_RUNTIME_JOBS],
            ['.cargo/config.toml', fullNativeJobs],
            ['rust-toolchain.toml', fullNativeJobs],
            ['public/fonts/annotation/DejaVuSans.ttf', fontJobs],
            ['tests/fixtures/fonts/liberation-sans/LiberationSans-Regular.ttf', fullNativeJobs],
            ['tests/fixtures/electron/interop/hebrew-punctuation-reference.pdf', fullNativeJobs],
        ] as const) {
            const selection = classifyChangedFiles([file], RUST_PR);
            expect(selection.selected, file).toEqual(jobs);
            expect(selection.lanes, file).toEqual(ALL_LANES);
        }

        const contractsSelection = classifyChangedFiles(['packages/contracts/electronApiDocuments.ts'], COMPLETE_PR);
        expect(contractsSelection.selected).toContain('rust');
        expect(contractsSelection.selected).toContain('scan_cleanup_catastrophe');
        expect(contractsSelection.selected).toContain('landing');
        expect(contractsSelection.selected).toContain('scan_cleanup_oracles');
        expect(contractsSelection.lanes).toEqual(ALL_LANES);
    });

    it.each([BOOKMARK_CONTINUATION_SPEC, 'tests/integration/native/ocrTextLayerReaders.test.ts'])(
        'selects the native PDF suite and WASM for the reviewed test %s',
        (file) => {
            expect(classifyChangedFiles([file, 'docs/testing.md'], COMPLETE_PR)).toMatchObject({
                selected: [...BASE_JOBS, 'native_pdf_integration'],
                lanes: [],
                browser_specs: [],
            });
            expect(selectLocalPrelandChecks([file])).toMatchObject({
                unit_projects: ['integration-wasm'],
                needs_wasm: true,
                needs_desktop_build: false,
                needs_native_integration: true,
                required_host_gates: [],
            });
        },
    );

    describe('Rust nextest and catastrophe selection', () => {
        const scanCleanup = 'native/scan-cleanup/src/lib.rs';
        const pdfSearch = 'native/pdf-search/src/lib.rs';
        const fullRust = { rust_crates: [], rust_catastrophe: true };

        it('scopes crates by transitive reverse dependency closure and runs catastrophe only when Scan Cleanup is affected', () => {
            const searchOnly = classifyChangedFiles([pdfSearch], RUST_PR);
            expect(searchOnly).toMatchObject({ rust_crates: ['evb-pdf-search'], rust_catastrophe: false });
            expect(searchOnly.selected).toContain('rust');
            expect(searchOnly.selected).not.toContain('scan_cleanup_catastrophe');
            expect(classifyChangedFiles([scanCleanup, pdfSearch, pdfSearch], RUST_PR)).toMatchObject({
                rust_crates: ['evb-pdf-search', 'evb-scan-cleanup'],
                rust_catastrophe: true,
                selected: expect.arrayContaining(['rust', 'scan_cleanup_catastrophe']),
            });
            // Editing scan-primitives pulls in its dependent evb-scan-cleanup (and catastrophe), not unrelated crates.
            expect(classifyChangedFiles(['native/scan-primitives/src/lib.rs'], RUST_PR)).toMatchObject({
                rust_crates: ['evb-scan-cleanup', 'scan-primitives'],
                rust_catastrophe: true,
                selected: expect.arrayContaining(['rust', 'scan_cleanup_catastrophe']),
            });
            // On the real workspace graph, editing pdf-page-ops pulls only {evb-engine, evb-pdf-page-ops, evb-scan-job}.
            const realPdfPageOps = classifyChangedFiles(['native/pdf-page-ops/src/lib.rs'], COMPLETE_PR);
            expect(realPdfPageOps).toMatchObject({
                rust_crates: ['evb-engine', 'evb-pdf-page-ops', 'evb-scan-job'],
                rust_catastrophe: false,
            });
            expect(realPdfPageOps.selected).not.toContain('scan_cleanup_catastrophe');
        });

        it.each([
            'native/protocol-fixtures/request.rs',
            'native/hayro-jpeg2000/src/lib.rs',
            'native/pdf-image-combine/tests/fixtures/profile.icc',
            'native/pdf-search/Cargo.toml',
            'Cargo.lock',
            'rust-toolchain.override',
            'native/.cargo/config.toml',
            'native/.config/nextest.toml',
            'tests/fixtures/electron/pdf-preservation/signed.pdf',
            'scripts/release/assert-packaged-scan-cleanup-fold-clip.mjs',
        ])('keeps the whole Rust suite and catastrophe for %s', (file) => {
            const result = classifyChangedFiles([pdfSearch, file], RUST_PR);
            expect(result).toMatchObject({ ...fullRust, selected: expect.arrayContaining(['rust', 'scan_cleanup_catastrophe']) });
        });

        it('keeps the full default on push, dispatch, and an unavailable diff', () => {
            const expected = { ...fullRust, selected: expect.arrayContaining(['rust', 'scan_cleanup_catastrophe']) };
            expect(classifyChangedFiles([pdfSearch], { ...RUST_PR, event: 'push' })).toMatchObject(expected);
            expect(classifyChangedFiles([pdfSearch], { ...RUST_PR, event: 'workflow_dispatch' })).toMatchObject(expected);
            expect(classifyChangedFiles(null, RUST_PR)).toMatchObject(expected);
        });

        it('skips catastrophe when Rust is omitted', () => {
            const selection = classifyChangedFiles(['README.md'], RUST_PR);
            expect(selection.selected).not.toContain('rust');
            expect(selection.selected).not.toContain('scan_cleanup_catastrophe');
        });
    });

    it('keeps the real Windows witnesses when edited by themselves', () => {
        const processWitness = 'tests/unit/electron/utils/nativeChildProcess.test.ts';
        const sharingWitness = 'tests/integration/native/electron/windowsAtomicPdfReplacement.test.ts';
        expect(classifyChangedFiles([BOOKMARK_CONTINUATION_SPEC, processWitness], COMPLETE_PR).selected).toContain(
            'windows_atomic_pdf_replacement',
        );
        expect(selectLocalPrelandChecks([processWitness])).toMatchObject({
            needs_native_integration: false,
            electron_lanes: [],
            browser_specs: [],
            required_host_gates: [{ host: 'windows', gates: ['windows_atomic_pdf_replacement'] }],
        });
        expect(classifyChangedFiles([sharingWitness], COMPLETE_PR)).toMatchObject({
            selected: [...BASE_JOBS, 'native_pdf_integration', 'windows_atomic_pdf_replacement'],
            lanes: [],
            browser_specs: [],
        });
    });

    it('unions the presentation pilot with other test lanes and browser specs', () => {
        const extraBrowserSpec = 'tests/integration/browser/browserStorePortAcceptance.test.ts';
        const files = [OPTIMIZE_PREVIEW, ELECTRON_TEST, extraBrowserSpec];
        const expected = {
            selected: BROWSER_AND_ELECTRON_JOBS,
            lanes: ['e2e-save', 'e2e-smoke'],
            browser_specs: [extraBrowserSpec, OPTIMIZE_BROWSER_SPEC],
        };
        expect(classifyChangedFiles(files, COMPLETE_PR)).toMatchObject(expected);
        expect(selectLocalPrelandChecks(files)).toMatchObject({
            electron_lanes: expected.lanes,
            browser_specs: expected.browser_specs,
        });
    });

    it('keeps full browser coverage on schedule and dispatch, reduces push under desktop-focus, and scopes a test-only PR', () => {
        expect(classifyChangedFiles([OPTIMIZE_BROWSER_SPEC], { event: 'push' }).browser_specs).toEqual([]);
        expect(classifyChangedFiles([OPTIMIZE_BROWSER_SPEC], { event: 'push', desktopFocus: false }).browser_specs).toEqual(
            ALL_BROWSER_SPECS,
        );
        expect(classifyChangedFiles([], { event: 'schedule' }).browser_specs).toEqual(ALL_BROWSER_SPECS);
        expect(classifyChangedFiles([], { event: 'workflow_dispatch' }).browser_specs).toEqual(ALL_BROWSER_SPECS);
        expect(classifyChangedFiles([OPTIMIZE_BROWSER_SPEC], COMPLETE_PR).browser_specs).toEqual([OPTIMIZE_BROWSER_SPEC]);
    });

    it.each([LANDING_SPEC, 'landing/nuxt.config.ts'])('runs Landing separately for a PR changing %s', (file) => {
        const pr = classifyChangedFiles([file], COMPLETE_PR);
        expect(pr.selected).toContain('landing');
        expect(pr.selected).not.toContain('browser_integration');
        expect(pr).toMatchObject({ browser_specs: [] });

        const mixed = classifyChangedFiles(['.github/workflows/ci.yml', file], COMPLETE_PR);
        expect(mixed).toMatchObject({ browser_specs: ALL_BROWSER_SPECS });
    });

    it.each([
        { name: 'browser spec', options: { fileExists: (file: string) => file !== OPTIMIZE_BROWSER_SPEC } },
        { name: 'Electron lane', options: { lanes: listRequiredElectronE2ELanes().filter((lane) => lane.name !== 'e2e-save') } },
    ])('widens both plans when a named $name is unavailable', ({ options }) => {
        const lanes = options.lanes?.map(({ name }) => name).sort() ?? ALL_LANES;
        expect(classifyChangedFiles([OPTIMIZE_PREVIEW], { ...options, ...COMPLETE_PR })).toMatchObject({
            selected: ALL_JOBS,
            lanes,
            browser_specs: ALL_BROWSER_SPECS,
        });
        expect(selectLocalPrelandChecks([OPTIMIZE_PREVIEW], options)).toMatchObject({
            electron_lanes: lanes,
            browser_specs: ALL_BROWSER_SPECS,
            needs_rust: true,
        });
    });

    it.each([
        { file: 'tests/integration/stagedWasmFixture.ts', jobs: ALL_JOBS },
        { file: 'tests/e2e/electron/nightly/large-pdf/largePdfAnnotationSaveShared.ts', jobs: ALL_JOBS },
        { file: 'scripts/build-macos-pdf-print-dialog.sh', jobs: ALL_JOBS },
        { file: 'scripts/native-build-id.mjs', jobs: ALL_JOBS },
        { file: '.tmp/wasm-build-ids.json', jobs: ALL_JOBS },
        { file: 'native/windows-job-launcher/src/windows.rs', jobs: NATIVE_RUNTIME_JOBS },
        { file: 'scripts/build-electron.mjs', jobs: PRODUCT_JOBS },
        { file: 'scripts/check-electron-builder-asar-unpack.mjs', jobs: PRODUCT_JOBS },
        { file: 'patches/@electron__asar@3.4.1.patch', jobs: ALL_JOBS },
        { file: 'unknown-folder/new-file.txt', jobs: ALL_JOBS },
    ])('keeps $file broad even when mixed with narrow changes', ({ file, jobs }) => {
        for (const files of [[file], [BOOKMARK_CONTINUATION_SPEC, OPTIMIZE_PREVIEW, file]]) {
            const selection = classifyChangedFiles(files, RUST_PR);
            expect(selection.selected).toEqual(jobs);
            expect(selection.lanes).toEqual(ALL_LANES);
            expect(selection.browser_specs).toEqual(ALL_BROWSER_SPECS);
            expect(
                selectLocalPrelandChecks(files, {
                    lanes: REQUIRED_LANES,
                    readCargoWorkspace: RUST_PR.readCargoWorkspace,
                }),
            ).toMatchObject({
                electron_lanes: ALL_LANES,
                browser_specs: ALL_BROWSER_SPECS,
                required_host_gates: expect.arrayContaining([
                    { host: 'windows', gates: ['windows_atomic_pdf_replacement'] },
                    { host: 'macos', gates: expect.arrayContaining(['e2e-smoke', 'e2e-visible-window', 'e2e-exact-pdf']) },
                ]),
            });
        }
    });

    it('keeps electron/engine.ts broad on desktop lanes while scoping browser specs to @electron/ importers', () => {
        const selection = classifyChangedFiles(['electron/engine.ts'], RUST_PR);
        expect(selection.selected).toEqual(PRODUCT_JOBS);
        expect(selection.lanes).toEqual(ALL_LANES);
        expect(selection.browser_specs).toEqual(['tests/integration/browser/browserAnnotationSaveAcceptance.test.ts']);
    });

    it.concurrent.each(['public/wasm', 'resources/wasm'])(
        'preserves artifact-only additions and tracked deletions under %s',
        async (directory) => {
            const root = await createTempRepositoryAsync();
            const artifact = `${directory}/engine.wasm`;
            try {
                writeFileSync(join(root, 'README.md'), '# Fixture\n');
                const base = await commitAllAsync(root, 'base');
                mkdirSync(join(root, directory), { recursive: true });
                writeFileSync(join(root, artifact), 'artifact');
                const added = await commitAllAsync(root, 'add artifact');
                rmSync(join(root, artifact));
                const removed = await commitAllAsync(root, 'remove artifact');
                await Promise.all(
                    (
                        [
                            [base, added],
                            [added, removed],
                        ] as const
                    ).map(async ([before, head]) => {
                        const [hosted, local] = await Promise.all([
                            runClassifierForRangeAsync(root, before, head, { event: 'pull_request', labels: COMPLETE_PR.prLabels }),
                            runLocalClassifierAsync([`--base=${before}`, `--head=${head}`], root),
                        ]);
                        expect(hosted).toMatchObject({
                            files: [artifact],
                            selected: ARTIFACT_JOBS,
                            lanes: ALL_LANES,
                            browser_specs: ALL_BROWSER_SPECS,
                        });
                        expect(local).toMatchObject({
                            files: [artifact],
                            electron_lanes: ALL_LANES,
                            browser_specs: ALL_BROWSER_SPECS,
                            needs_scan_cleanup_oracles: true,
                            unit_projects: ['integration-wasm'],
                        });
                    }),
                );
            } finally {
                await removeTemporaryDirectory(root);
            }
        },
    );

    it.concurrent('expands an unavailable Git diff to every job and the full local suites', async () => {
        const root = await createTempRepositoryAsync();
        try {
            writeFileSync(join(root, 'README.md'), '# Fixture\n');
            const head = await commitAllAsync(root, 'base');
            const base = 'unavailable-push-base';
            const [hostedPush, hostedDispatch, local] = await Promise.all([
                runClassifierForRangeAsync(root, base, head, { event: 'push' }),
                runClassifierForRangeAsync(root, base, head, { event: 'workflow_dispatch' }),
                runLocalClassifierAsync([`--base=${base}`, `--head=${head}`], root),
            ]);
            expect(hostedPush).toMatchObject({
                files: null,
                selected: ALL_JOBS.filter((job) => !AFTER_MERGE_JOBS.includes(job)),
                lanes: [],
                browser_specs: [],
                complete_set: false,
            });
            expect(hostedDispatch).toMatchObject({
                files: null,
                selected: [...ALL_GATED_JOBS],
                lanes: ALL_LANES,
                browser_specs: ALL_BROWSER_SPECS,
                complete_set: true,
            });
            expect(local).toMatchObject({
                files: null,
                browser_specs: ALL_BROWSER_SPECS,
                electron_lanes: ALL_LANES,
                unit_projects: ['unit-core', 'unit-app', 'unit-electron', 'unit-scripts', 'unit-policy', 'integration-wasm'],
                needs_rust: true,
                needs_native_integration: true,
                needs_scan_cleanup_oracles: true,
                recommend_linux_host: true,
            });
        } finally {
            await removeTemporaryDirectory(root);
        }
    });

    it.each([
        'electron-builder.yml',
        'electron/pdf/pdfPageSizes.ts',
        'electron/features/search/pdfTextExtraction.ts',
        'app/platform/browser-api/rangePdf.worker.ts',
        'app/platform/browser-api/engine.worker.ts',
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
    ])('selects the product gates and full real-app selection for %s', (file) => {
        expect(classifyChangedFiles([file], COMPLETE_PR)).toMatchObject({
            selected: PRODUCT_JOBS,
            lanes: ALL_LANES,
            browser_specs: ALL_BROWSER_SPECS,
            packaged_smoke: true,
        });
    });

    it.each([
        'scripts/release/assert-packaged-app-contents.mjs',
        'scripts/release/verifyPackagedCorePdfSmoke.ts',
        'scripts/release/assert-linux-glibc-baseline.mjs',
    ])('routes release packaging validator %s to strict_build + native_pdf_integration + packaged_smoke without browser/E2E', (file) => {
        expect(classifyChangedFiles([file], COMPLETE_PR)).toMatchObject({
            selected: [...BASE_JOBS, 'strict_build', 'native_pdf_integration'],
            lanes: [],
            browser_specs: [],
            packaged_smoke: true,
        });
    });

    it('routes scripts/release/windows-pe-dependencies.mjs to desktop_native as well as strict_build + native_pdf_integration', () => {
        expect(classifyChangedFiles(['scripts/release/windows-pe-dependencies.mjs'], COMPLETE_PR)).toMatchObject({
            selected: [...BASE_JOBS, 'desktop_native', 'strict_build', 'native_pdf_integration'],
            lanes: [],
            browser_specs: [],
            packaged_smoke: true,
        });
    });

    it.each([
        'scripts/release/cut-release.mjs',
        'scripts/release/wait-for-shared-build.mjs',
        'scripts/release/verify-release-mirror.mjs',
        'scripts/run-all-gates.mjs',
    ])('keeps release orchestration and gate runner script %s on baseline checks only', (file) => {
        expect(classifyChangedFiles([file], COMPLETE_PR)).toMatchObject({
            selected: BASE_JOBS,
            lanes: [],
            browser_specs: [],
            packaged_smoke: false,
        });
    });

    it('requests packaged smoke for packaging changes or an unavailable diff on complete runs, and skips it on reduced PR/push', () => {
        const packaging = 'app/platform/browser-api/engine.worker.ts';
        const pullRequest = COMPLETE_PR;
        expect(classifyChangedFiles(['electron/utils/printHandoff.ts'], pullRequest)).toMatchObject({
            selected: DESKTOP_PRODUCT_JOBS,
            lanes: ALL_LANES,
            browser_specs: [],
            packaged_smoke: false,
        });
        expect(classifyChangedFiles(['unknown-folder/new-file.txt', packaging], pullRequest).packaged_smoke).toBe(true);
        expect(classifyChangedFiles(null, pullRequest).packaged_smoke).toBe(true);
        expect(classifyChangedFiles([packaging], { event: 'schedule' }).packaged_smoke).toBe(true);
        expect(classifyChangedFiles([packaging], { event: 'push', desktopFocus: false }).packaged_smoke).toBe(true);
        expect(classifyChangedFiles([packaging], { event: 'push' }).packaged_smoke).toBe(false);
        expect(classifyChangedFiles([packaging], { event: 'pull_request', desktopFocus: true }).packaged_smoke).toBe(false);
    });

    it('scopes Electron E2E, native, WASM, and unit test helpers without dragging in Rust or Landing', () => {
        const e2eHelper = 'tests/e2e/electron/helpers/viewerCommittedSurfaceContract.ts';
        expect(classifyChangedFiles(['app/app.vue', e2eHelper], COMPLETE_PR)).toMatchObject({
            selected: ELECTRON_HELPER_JOBS,
            lanes: ALL_LANES,
            browser_specs: ALL_BROWSER_SPECS,
        });
        expect(selectLocalPrelandChecks([e2eHelper])).toMatchObject({
            unit_projects: ['unit-app', 'unit-electron', 'integration-wasm'],
            electron_lanes: ALL_LANES,
            browser_specs: ALL_BROWSER_SPECS,
            needs_desktop_build: true,
            needs_native_integration: true,
            needs_rust: false,
            needs_scan_cleanup_oracles: false,
        });

        expect(classifyChangedFiles(['tests/e2e/electron/globalSetup.ts'], COMPLETE_PR)).toMatchObject({
            selected: [...BASE_JOBS, 'strict_build', 'electron_e2e'],
            lanes: ALL_LANES,
            browser_specs: [],
        });

        expect(classifyChangedFiles(['tests/integration/native/desktopPdfRasterEngine.test.ts'], COMPLETE_PR)).toMatchObject({
            selected: [...BASE_JOBS, 'native_pdf_integration', 'windows_atomic_pdf_replacement'],
            lanes: [],
            browser_specs: [],
        });

        expect(classifyChangedFiles(['tests/integration/wasm/browserWasmHostShim.ts'], COMPLETE_PR)).toMatchObject({
            selected: BASE_JOBS,
            lanes: [],
            browser_specs: [],
        });

        expect(classifyChangedFiles(['tests/unit/app/modules/workspace-shell/workspaceTestFixtures.ts'], COMPLETE_PR)).toMatchObject({
            selected: BASE_JOBS,
            lanes: [],
            browser_specs: [],
        });

        expect(classifyChangedFiles(['tests/unit/app/platform/browserPlatformTestDoubles.ts'], COMPLETE_PR)).toMatchObject({
            selected: [...BASE_JOBS, 'strict_build', 'native_pdf_integration', 'browser_integration'],
            lanes: [],
            browser_specs: ALL_BROWSER_SPECS,
        });
    });

    it('keeps every cross-suite tests/unit helper import covered by the classifier', () => {
        const externalFiles = runGit(process.cwd(), ['ls-files', 'tests/integration', 'tests/e2e'])
            .split('\n')
            .filter((file) => /\.(?:c|m)?[jt]sx?$/u.test(file));
        const unitHelperRefPattern = /(?:@tests|tests)\/unit\/([A-Za-z0-9_./-]+)/gu;
        for (const importer of externalFiles) {
            const source = readFileSync(resolve(process.cwd(), importer), 'utf8');
            for (const match of source.matchAll(unitHelperRefPattern)) {
                const rawTarget = `tests/unit/${match[1]}`;
                const target = rawTarget.endsWith('.ts') ? rawTarget : `${rawTarget}.ts`;
                const selection = classifyChangedFiles([target], COMPLETE_PR);
                if (importer.startsWith('tests/integration/browser/')) {
                    expect(selection.selected, `${importer} imports ${target}`).toContain('browser_integration');
                } else if (importer.startsWith('tests/integration/native/')) {
                    expect(selection.selected, `${importer} imports ${target}`).toContain('native_pdf_integration');
                } else if (importer.startsWith('tests/e2e/electron/') && !importer.startsWith('tests/e2e/electron/nightly/')) {
                    expect(selection.selected, `${importer} imports ${target}`).toContain('electron_e2e');
                }
            }
        }
    });

    it('keeps every electron module transitively imported by browser, app, or landing covered by its exact browser_integration specs', () => {
        const importPattern = /(?:from|import|require)\s*\(?\s*['"]([^'"]+)['"]/gu;
        const aliases: readonly (readonly [string, string])[] = [
            ['@electron/', 'electron/'],
            ['@tests/', 'tests/'],
            ['@scripts/', 'scripts/'],
            ['@contracts/', 'packages/contracts/'],
            ['@pdf-core/', 'packages/pdf-core/'],
            ['@djvu-core/', 'packages/djvu-core/'],
            ['@ocr-core/', 'packages/ocr-core/'],
            ['@node-runtime/', 'packages/node-runtime/'],
            ['@wasm-runtime/', 'packages/wasm-runtime/'],
            ['@i18n-core/', 'packages/i18n-core/'],
            ['@i18n-app/', 'packages/i18n-app/'],
            ['@scan-cleanup/', 'packages/scan-cleanup/'],
            ['@evb/scan-cleanup/', 'packages/scan-cleanup/'],
            ['@document-store/', 'packages/document-store/'],
            ['@release-selection/', 'packages/release-selection/'],
            ['@usageAnalytics/', 'packages/usage-analytics/'],
            ['~/', 'app/'],
            ['@/', 'app/'],
        ];
        const resolveLocal = (importer: string, specifier: string): string | null => {
            let candidate: string | null = null;
            for (const [prefix, target] of aliases) {
                if (specifier.startsWith(prefix)) {
                    candidate = target + specifier.slice(prefix.length);
                    break;
                }
            }
            if (!candidate && specifier.startsWith('.')) {
                candidate = posix.normalize(posix.join(dirname(importer).split('\\').join('/'), specifier));
            }
            if (!candidate || candidate.startsWith('..')) {
                return null;
            }
            for (const ext of ['', '.ts', '.mts', '.cts', '.js', '.mjs', '.cjs', '.vue', '/index.ts', '/index.js']) {
                const full = candidate + ext;
                const fullPath = resolve(process.cwd(), full);
                if (existsSync(fullPath) && statSync(fullPath).isFile()) {
                    return full;
                }
            }
            return null;
        };
        const collectImports = (file: string): string[] => {
            if (!/\.(?:[cm]?[jt]sx?|vue)$/u.test(file)) {
                return [];
            }
            const source = readFileSync(resolve(process.cwd(), file), 'utf8');
            const out: string[] = [];
            for (const match of source.matchAll(importPattern)) {
                const resolved = resolveLocal(file, match[1]!);
                if (resolved) {
                    out.push(resolved);
                }
            }
            return out;
        };
        const walkTransitive = (starts: readonly string[]): Set<string> => {
            const visited = new Set<string>(starts);
            const queue = [...starts];
            while (queue.length > 0) {
                const current = queue.shift()!;
                for (const next of collectImports(current)) {
                    if (!visited.has(next)) {
                        visited.add(next);
                        queue.push(next);
                    }
                }
            }
            return visited;
        };

        // 1. Neither app/ nor landing/ may transitively import electron/ (keeps electron browser scoping sound).
        const appAndLandingRoots = runGit(process.cwd(), ['ls-files', 'app', 'landing'])
            .split('\n')
            .filter((file) => /\.(?:[cm]?[jt]sx?|vue)$/u.test(file));
        const appAndLandingReachedElectron = [...walkTransitive(appAndLandingRoots)].filter((file) => file.startsWith('electron/'));
        expect(appAndLandingReachedElectron).toEqual([]);

        // 2. For every browser spec, record every electron/ file it transitively reaches.
        const electronToSpecs = new Map<string, Set<string>>();
        for (const spec of ALL_BROWSER_SPECS) {
            for (const file of walkTransitive([spec])) {
                if (!file.startsWith('electron/')) {
                    continue;
                }
                const set = electronToSpecs.get(file) ?? new Set<string>();
                set.add(spec);
                electronToSpecs.set(file, set);
            }
        }
        expect(electronToSpecs.size).toBeGreaterThan(0);
        for (const [electronFile, specs] of electronToSpecs) {
            const selection = classifyChangedFiles([electronFile], COMPLETE_PR);
            expect(selection.selected, `${electronFile} is transitively imported by browser specs`).toContain('browser_integration');
            for (const spec of specs) {
                expect(selection.browser_specs, `${electronFile} must run ${spec}`).toContain(spec);
            }
        }

        // 3. Every packages/scan-cleanup/ file transitively imported outside scan-cleanup must stay broad.
        const nonScanCleanupRoots = runGit(process.cwd(), [
            'ls-files',
            'app',
            'electron',
            'landing',
            'packages',
            'tests/integration/browser',
        ])
            .split('\n')
            .filter(
                (file) =>
                    /\.(?:[cm]?[jt]sx?|vue)$/u.test(file) &&
                    !file.startsWith('packages/scan-cleanup/') &&
                    !file.startsWith('electron/features/scan-cleanup/') &&
                    !/scan-?cleanup/iu.test(file),
            );
        const directSharedScanCleanup = new Set<string>();
        for (const root of nonScanCleanupRoots) {
            for (const target of collectImports(root)) {
                if (target.startsWith('packages/scan-cleanup/')) {
                    directSharedScanCleanup.add(target);
                }
            }
        }
        const sharedScanCleanupClosure = [...walkTransitive([...directSharedScanCleanup])].filter((file) =>
            file.startsWith('packages/scan-cleanup/'),
        );
        expect(sharedScanCleanupClosure.length).toBeGreaterThan(0);
        for (const sharedFile of sharedScanCleanupClosure) {
            const selection = classifyChangedFiles([sharedFile], COMPLETE_PR);
            expect(selection.lanes, `${sharedFile} is imported outside scan-cleanup`).toEqual(ALL_LANES);
            expect(selection.browser_specs, `${sharedFile} is imported outside scan-cleanup`).toEqual(ALL_BROWSER_SPECS);
        }

        // 4. Scan-cleanup-only files under packages/scan-cleanup/ stay scoped to scan-cleanup lanes, specs, and oracles.
        const scanCleanupOnly = classifyChangedFiles(['packages/scan-cleanup/core/formatScanCleanupOutputName.ts'], COMPLETE_PR);
        expect(scanCleanupOnly.selected).toEqual([
            ...BASE_JOBS,
            'strict_build',
            'browser_integration',
            'scan_cleanup_oracles',
            'electron_e2e',
        ]);
        expect(scanCleanupOnly.lanes).toEqual(['e2e-scan-cleanup', 'e2e-smoke']);
        expect(scanCleanupOnly.browser_specs).toEqual([
            'tests/integration/browser/browserScanCleanupLosslessAcceptance.test.ts',
            'tests/integration/browser/browserScanCleanupMrcAcceptance.test.ts',
            'tests/integration/browser/browserScanCleanupUi.test.ts',
        ]);

        // 5. Desktop-only feature folders under electron/features/{ocr,scan-cleanup,djvu}/ stay scoped.
        expect(classifyChangedFiles(['electron/features/ocr/main/ocrWorker.ts'], COMPLETE_PR)).toMatchObject({
            selected: [...BASE_JOBS, 'strict_build', 'native_pdf_integration', 'electron_e2e'],
            lanes: ['e2e-annotations', 'e2e-smoke'],
            browser_specs: [],
        });
        expect(classifyChangedFiles(['electron/features/scan-cleanup/main/controller.ts'], COMPLETE_PR)).toMatchObject({
            selected: [...BASE_JOBS, 'strict_build', 'scan_cleanup_oracles', 'electron_e2e'],
            lanes: ['e2e-scan-cleanup', 'e2e-smoke'],
            browser_specs: [],
        });
        expect(classifyChangedFiles(['electron/features/djvu/main/djvuConversion.ts'], COMPLETE_PR)).toMatchObject({
            selected: [...BASE_JOBS, 'strict_build', 'native_pdf_integration', 'electron_e2e'],
            lanes: ['e2e-documents', 'e2e-smoke'],
            browser_specs: [],
        });
    });

    it('requires every gated job and all lanes for unmatched files or null diffs', () => {
        for (const file of [
            '.github/workflows/ci.yml',
            '.github/actions/setup-ci-env/action.yml',
            'scripts/lib/cli-error.mjs',
            'scripts/check-web-deploy-assets.mjs',
            'scripts/lib/build-environment.mjs',
            'scripts/build-browser-extension.mjs',
            'scripts/afterPack.cjs',
            'scripts/ci/classify-changed-areas.mjs',
            'package.json',
            'pnpm-lock.yaml',
            'vitest.config.ts',
            'tsconfig.json',
            'tests/e2e/electron/nightly/large-pdf/largePdfAnnotationSaveShared.ts',
        ]) {
            const selection = classifyChangedFiles([file], COMPLETE_PR);
            expect(selection.selected, file).toEqual(['publication_policy', ...ALL_GATED_JOBS]);
            expect(selection.lanes, file).toEqual(ALL_LANES);
        }

        const nullDiffSchedule = classifyChangedFiles(null, { event: 'schedule' });
        expect(nullDiffSchedule.selected).toEqual([...ALL_GATED_JOBS]);
        expect(nullDiffSchedule.lanes).toEqual(ALL_LANES);

        const nullDiffPush = classifyChangedFiles(null, { event: 'push' });
        expect(nullDiffPush.selected).toEqual(ALL_JOBS.filter((job) => !AFTER_MERGE_JOBS.includes(job)));
        expect(nullDiffPush.lanes).toEqual([]);
        expect(nullDiffPush.complete_set).toBe(false);
    });

    it('keeps review config, dead-code config, and non-CI workflows on baseline unit and lint checks', () => {
        for (const file of [
            '.coderabbit.yaml',
            '.fallowrc.json',
            '.github/workflows/ci-nightly.yml',
            '.github/workflows/dependency-audit.yml',
            '.github/workflows/cache-cleanup.yml',
            '.github/workflows/offload.yml',
            '.github/workflows/process-safety-platform.yml',
            'scripts/ci/ghaOffload.ts',
            'scripts/ci/prune-main-caches.mjs',
            'scripts/ci/resolve-offload-e2e-plan.mjs',
        ]) {
            const selection = classifyChangedFiles([file], COMPLETE_PR);
            expect(selection.selected, file).toEqual([
                'publication_policy',
                'lint',
                'typecheck',
                'unit_app',
                'unit',
                'unit_wasm',
                'build_wasm',
            ]);
            expect(selection.lanes, file).toEqual([]);
            expect(selection.browser_specs, file).toEqual([]);
            expect(selection.fallback_reasons, file).toEqual([]);
        }
        expect(selectLocalPrelandChecks(['.coderabbit.yaml'])).toMatchObject({
            unit_projects: [],
            electron_lanes: [],
            browser_specs: [],
            fallback_reasons: [],
        });
    });

    it('routes standalone fuzz crates, OCR corpus scripts, eval-history, and mutation configs to the baseline only', () => {
        for (const file of [
            'native/pdf-page-ops/fuzz/Cargo.toml',
            'native/pdf-page-ops/fuzz/fuzz_targets/xref_table.rs',
            'native/jbig2-codec/fuzz/corpus/decode/seed1',
            'native/pdf-search/fuzz/Cargo.toml',
        ]) {
            const selection = classifyChangedFiles([file], RUST_PR);
            expect(selection.selected, file).toEqual(BASE_JOBS);
            expect(selection.selected, file).not.toContain('rust');
            expect(selection.lanes, file).toEqual([]);
            expect(selection.browser_specs, file).toEqual([]);
            expect(selection.fallback_reasons, file).toEqual([]);
            expect(selectLocalPrelandChecks([file]), file).toMatchObject({
                unit_projects: [],
                needs_wasm: false,
                needs_rust: false,
                electron_lanes: [],
                browser_specs: [],
                fallback_reasons: [],
            });
        }

        const mixedLeafAndFuzz = classifyChangedFiles(['native/pdf-search/src/lib.rs', 'native/pdf-search/fuzz/Cargo.toml'], RUST_PR);
        expect(mixedLeafAndFuzz).toMatchObject({
            rust_crates: ['evb-pdf-search'],
            rust_catastrophe: false,
        });

        for (const file of [
            'scripts/test-ocr-quality-corpus.mjs',
            'scripts/ocrLanguageQualityFixtures.mjs',
            'scripts/ocrQualityMetrics.mjs',
            'scripts/fixtures/ocr-quality-corpus.json',
            'scripts/ci/eval-history.mjs',
            'scripts/mutation/run.mjs',
            'scripts/mutation/mutants.toml',
            'scripts/mutation/stryker.config.mjs',
        ]) {
            const selection = classifyChangedFiles([file], COMPLETE_PR);
            expect(selection.selected, file).toEqual(BASE_JOBS);
            expect(selection.lanes, file).toEqual([]);
            expect(selection.browser_specs, file).toEqual([]);
            expect(selection.fallback_reasons, file).toEqual([]);
            expect(selectLocalPrelandChecks([file]), file).toMatchObject({
                unit_projects: ['unit-scripts'],
                needs_wasm: true,
                needs_rust: false,
                electron_lanes: [],
                browser_specs: [],
                fallback_reasons: [],
            });
        }

        // Only the exact OCR corpus JSON file is narrowed; other scripts/fixtures/** files stay broad.
        expect(classifyChangedFiles(['scripts/fixtures/scan-cleanup/fixture.pdf'], COMPLETE_PR).selected).toEqual(ALL_JOBS);
    });

    it.each([
        'app/modules/pdf-viewer/runtime/composables/pdf/usePdfCanvasRenderer.ts',
        'app/modules/pdf-viewer/runtime/rendering/usePdfPageRenderer.ts',
        'app/modules/pdf-viewer/runtime/rendering/usePdfAnnotationLayerRenderer.ts',
    ])('pins both e2e-documents and e2e-annotations for shared renderer %s', (file) => {
        const selection = classifyChangedFiles([file], COMPLETE_PR);
        expect(selection.lanes).toEqual(expect.arrayContaining(['e2e-documents', 'e2e-annotations']));
        expect(selectLocalPrelandChecks([file]).electron_lanes).toEqual(expect.arrayContaining(['e2e-documents', 'e2e-annotations']));
    });

    describe('workflow aggregate gate', () => {
        interface IWorkflowNeeds {
            [job: string]: { result: string; outputs?: Record<string, string | undefined> };
            changed_areas: { result: string; outputs: Record<string, string | undefined> };
        }
        const workflowPath = resolve(process.cwd(), '.github/workflows/ci.yml');
        const { jobs } = parseYaml(readFileSync(workflowPath, 'utf8')) as {
            jobs: Record<
                string,
                {
                    name?: string;
                    if?: string;
                    needs?: string | string[];
                    'timeout-minutes'?: number;
                    env?: Record<string, unknown>;
                    outputs?: Record<string, string>;
                    permissions?: Record<string, string>;
                    strategy?: { 'fail-fast'?: boolean; matrix: { include?: string; lane?: string[]; shard?: number[] | string } };
                    steps: {
                        name: string;
                        id?: string;
                        run?: string;
                        if?: string;
                        uses?: string;
                        env?: Record<string, unknown>;
                        with?: Record<string, unknown>;
                    }[];
                }
            >;
        };
        const gate = jobs.gates_ok!;
        const gateStep = gate.steps.find(({ name }) => name === 'Require every applicable gate')!;

        function makeNeeds(
            files: string[],
            event = 'pull_request',
            {
                nativeCacheHit = false,
                ...options
            }: { wasmCacheHit?: boolean; nativeCacheHit?: boolean; prLabels?: readonly string[]; desktopFocus?: boolean } = {},
        ): IWorkflowNeeds {
            const selection = classifyChangedFiles(files, {
                ...RUST_PR,
                event,
                ...options,
            });
            const splitBrowser = expandSplitBrowserIntegrationShards(selection.browser_specs);
            const packagingScripts = selectsPackagingScripts(files, event);
            const nativeBuildSelected =
                selection.selected.includes('desktop_native') ||
                ['strict_build', 'native_pdf_integration', 'unit_wasm'].some((job) => selection.selected.includes(job));
            return {
                ...Object.fromEntries(ALL_JOBS.map((job) => [job, { result: selection.selected.includes(job) ? 'success' : 'skipped' }])),
                build_native_linux: { result: nativeBuildSelected && !nativeCacheHit ? 'success' : 'skipped' },
                packaging_scripts: { result: packagingScripts ? 'success' : 'skipped' },
                desktop_native_parts: {
                    result: selection.complete_set && selection.selected.includes('desktop_native') ? 'success' : 'skipped',
                },
                desktop_native_linux_build: { result: selection.selected.includes('desktop_native') ? 'success' : 'skipped' },
                desktop_native_linux_tests: { result: selection.selected.includes('desktop_native') ? 'success' : 'skipped' },
                desktop_native_linux_roundtrip: { result: selection.selected.includes('desktop_native') ? 'success' : 'skipped' },
                desktop_native_windows_exe: {
                    result: selection.complete_set && selection.selected.includes('desktop_native') ? 'success' : 'skipped',
                },
                desktop_engine_tests: {
                    result: selection.selected.includes('desktop_native') ? 'success' : 'skipped',
                },
                desktop_engine_tests_windows: {
                    result: selection.complete_set && selection.selected.includes('desktop_native') ? 'success' : 'skipped',
                },
                browser_integration: { result: splitBrowser.nuxt.length > 0 ? 'success' : 'skipped' },
                browser_integration_esbuild: { result: splitBrowser.esbuild.length > 0 ? 'success' : 'skipped' },
                changed_areas: {
                    result: 'success',
                    outputs: {
                        selected: JSON.stringify(selection.selected),
                        docs_only: JSON.stringify(selection.docsOnly),
                        desktop_only: JSON.stringify(selection.desktopOnly ?? false),
                        desktop_focus: JSON.stringify(selection.desktopFocus ?? false),
                        complete_set: JSON.stringify(selection.complete_set),
                        wasm_cache_hit: JSON.stringify(selection.wasmCacheHit),
                        native_cache_hit: JSON.stringify(nativeCacheHit),
                        packaging_scripts: JSON.stringify(packagingScripts),
                        lanes: JSON.stringify(expandElectronE2ELaneMatrix(selection.lanes)),
                        selected_lanes: JSON.stringify(selection.lanes),
                        browser_specs: JSON.stringify(selection.browser_specs),
                        browser_shards: JSON.stringify(expandBrowserIntegrationShardMatrix(selection.browser_specs)),
                        browser_esbuild_shards: JSON.stringify(splitBrowser.esbuild),
                        browser_nuxt_shards: JSON.stringify(splitBrowser.nuxt),
                        rust_crates: JSON.stringify(selection.rust_crates),
                        rust_shards: JSON.stringify(selection.rust_shards),
                        rust_catastrophe: JSON.stringify(selection.rust_catastrophe),
                        desktop_crates: JSON.stringify(selection.desktop_crates),
                        desktop_matrix: JSON.stringify(
                            expandDesktopNativeMatrix(selection.selected.includes('desktop_native'), selection.complete_set, event),
                        ),
                        unit_app_shards: JSON.stringify(expandUnitAppShardMatrix(selection.selected.includes('unit_app'))),
                    },
                },
            };
        }

        it('wires 8 duration-balanced cross-lane Electron E2E shards into the Electron gate', () => {
            const electron = jobs.electron_e2e!;
            expect(jobs.changed_areas?.outputs?.lanes).toBe('${{ steps.classify.outputs.lanes }}');
            expect(electron.strategy).toEqual({
                'fail-fast': false,
                matrix: { include: '${{ fromJSON(needs.changed_areas.outputs.lanes) }}' },
            });
            expect(electron.env).toMatchObject({
                PRIMARY_LANE: '${{ matrix.primaryLane }}',
                SHARD_SPEC: '${{ matrix.shardSpec }}',
                EVB_E2E_MAX_WORKERS: '3',
            });
            expect(electron.steps.find(({ name }) => name === 'Electron E2E ${{ matrix.label }}')?.run).toContain(
                '--lane-shard "$SHARD_SPEC"',
            );
            const uploadStep = electron.steps.find(({ name }) => name === 'Upload Electron E2E artifacts');
            expect(uploadStep?.if).toBe('${{ failure() }}');
            expect(uploadStep?.with?.['artifact-name']).toContain('matrix.id');
            const laneMatrix = JSON.parse(makeNeeds(['app/app.vue']).changed_areas.outputs.lanes!) as {
                id: string;
                lanes: string[];
                aptGroup: string;
                needsTessdata: boolean;
            }[];
            expect(laneMatrix).toHaveLength(8);
            expect([...new Set(laneMatrix.flatMap((entry) => entry.lanes))].sort()).toEqual(ALL_LANES);
            expect(new Set(laneMatrix.map(({ id }) => id)).size).toBe(laneMatrix.length);
            expect(laneMatrix.filter(({ aptGroup }) => aptGroup === 'pdf-imagemagick')).toHaveLength(1);
            expect(laneMatrix.filter(({ aptGroup }) => aptGroup === 'pdf-xdotool')).toHaveLength(1);
            expect(laneMatrix.filter(({ aptGroup }) => aptGroup === 'pdf-ffmpeg')).toHaveLength(1);
            expect(laneMatrix.filter(({ needsTessdata }) => needsTessdata).length).toBeLessThanOrEqual(2);
        });

        function runGateCli(needs: IWorkflowNeeds, event = 'pull_request') {
            const [, script, flag] = gateStep.run!.split(' ');
            return spawnSync(process.execPath, [script!, flag!], {
                encoding: 'utf8',
                env: { ...process.env, NEEDS_JSON: JSON.stringify(needs), EVENT_NAME: event },
            });
        }

        it('depends on the complete required graph and preserves build dependencies', () => {
            expect(gate.needs).toEqual(
                expect.arrayContaining([
                    'changed_areas',
                    'build_native_linux',
                    'desktop_native_parts',
                    'desktop_native_linux_build',
                    'desktop_native_linux_tests',
                    'desktop_native_linux_roundtrip',
                    'desktop_native_windows_exe',
                    'desktop_engine_tests',
                    'desktop_engine_tests_windows',
                    'browser_integration_esbuild',
                    'packaging_scripts',
                    ...ALL_JOBS,
                ]),
            );
            expect(gate.needs).toHaveLength(ALL_JOBS.length + 11);
            expect(jobs.typecheck?.needs).toBe('changed_areas');
            expect(jobs.build_native_linux?.needs).toBe('changed_areas');
            expect(jobs.strict_build?.needs).toEqual(['changed_areas', 'build_wasm', 'build_native_linux']);
            expect(jobs.unit_app?.needs).toBe('changed_areas');
            expect(jobs.unit?.needs).toBe('changed_areas');
            expect(jobs.unit_wasm?.needs).toEqual(['changed_areas', 'build_wasm', 'build_native_linux']);
            expect(jobs.unit?.steps.some(({ name }) => name === 'Typecheck')).toBe(false);
            expect(jobs.unit_app?.steps.some(({ name }) => name === 'Install unit-test image dependency')).toBe(false);
            expect(jobs.unit_app?.steps.some(({ name }) => name === 'Build Electron bundle')).toBe(false);
            expect(jobs.electron_e2e?.needs).toEqual(['changed_areas', 'strict_build']);
            expect(jobs.native_pdf_integration?.needs).toEqual(['changed_areas', 'build_native_linux']);
            expect(jobs.windows_atomic_pdf_replacement?.needs).toBe('changed_areas');
            expect(jobs.browser_integration_esbuild?.needs).toEqual(['changed_areas', 'build_wasm']);
            expect(jobs.browser_integration?.needs).toEqual(['changed_areas', 'build_wasm', 'strict_build']);
        });

        it('validates Wave-1 build_native_linux and native_cache_hit fail-closed in requireWorkflowGates', () => {
            const cacheHitNeeds = makeNeeds([OPTIMIZE_PREVIEW], 'pull_request', { nativeCacheHit: true });
            expect(cacheHitNeeds.build_native_linux).toEqual({ result: 'skipped' });
            expect(() => requireWorkflowGates(cacheHitNeeds, 'pull_request')).not.toThrow();

            const cacheMissSkipNeeds = makeNeeds([OPTIMIZE_PREVIEW]);
            cacheMissSkipNeeds.build_native_linux = { result: 'skipped' };
            expect(() => requireWorkflowGates(cacheMissSkipNeeds, 'pull_request')).toThrow('build_native_linux: skipped');

            const failedNativeNeeds = makeNeeds([OPTIMIZE_PREVIEW]);
            failedNativeNeeds.build_native_linux = { result: 'failure' };
            expect(() => requireWorkflowGates(failedNativeNeeds, 'pull_request')).toThrow('build_native_linux: failure');
        });

        it('starts the unit jobs without waiting for a build and keeps the staged WASM tests in their own job', () => {
            const unitApp = jobs.unit_app!;
            const unit = jobs.unit!;
            const unitWasm = jobs.unit_wasm!;
            expect(unitApp.name).toBe('Unit App & Core');
            expect(unitApp.needs).toBe('changed_areas');
            expect(unit.needs).toBe('changed_areas');
            expect(unitWasm.needs).toEqual(['changed_areas', 'build_wasm', 'build_native_linux']);
            const runOf = (job: typeof unitApp, name: string) => job.steps.find((step) => step.name === name)?.run;
            expect(runOf(unitApp, 'Unit app, core, and policy tests')).toBe(
                'node scripts/ci/staged-wasm-tests.mjs without --project unit-core --project unit-app --project unit-policy',
            );
            expect(runOf(unit, 'Unit electron and script tests')).toBe(
                'node scripts/ci/staged-wasm-tests.mjs without --project unit-electron --project unit-scripts',
            );
            expect(runOf(unitWasm, 'Tests that load the staged browser WASM')).toBe('node scripts/ci/staged-wasm-tests.mjs only');
        });

        it('runs the packaging script tests on every push and on pull requests that touch what they read', () => {
            for (const file of [
                'desktop/scripts/package-plan.mjs',
                'desktop/scripts/windows/stable.nsh',
                'build/installer.nsh',
                'electron-builder.yml',
                'pnpm-lock.yaml',
                'patches/app-builder-lib@26.15.3.patch',
                'scripts/release/nativeArtifacts.ts',
                'desktop/updater/src/windows.rs',
                'desktop/src/main.rs',
                '.github/workflows/ci.yml',
            ]) {
                expect(selectsPackagingScripts(['docs/gpui-migration.md', file], 'pull_request'), file).toBe(true);
            }
            expect(selectsPackagingScripts(['native/evb-engine/src/main.rs', 'app/app.vue'], 'pull_request')).toBe(false);
            expect(selectsPackagingScripts(null, 'pull_request')).toBe(true);
            for (const event of ['push', 'schedule', 'workflow_dispatch']) {
                expect(selectsPackagingScripts(['docs/gpui-migration.md'], event), event).toBe(true);
            }

            const job = jobs.packaging_scripts!;
            expect(job.needs).toBe('changed_areas');
            expect(job.if).toBe("${{ needs.changed_areas.outputs.packaging_scripts == 'true' }}");
            expect(jobs.changed_areas?.outputs?.packaging_scripts).toBe('${{ steps.classify.outputs.packaging_scripts }}');
            expect(job.steps.at(-1)?.run).toBe('node --test desktop/scripts/package.test.mjs');
        });

        it('accepts no gate without the packaging script tests where they are due', () => {
            const needs = makeNeeds(['desktop/scripts/package-plan.mjs']);
            expect(() => requireWorkflowGates(needs, 'pull_request')).not.toThrow();
            for (const result of ['skipped', 'failure', 'cancelled']) {
                expect(() => requireWorkflowGates({ ...needs, packaging_scripts: { result } }, 'pull_request')).toThrow(
                    `packaging_scripts: ${result}`,
                );
            }
            const push = makeNeeds(['docs/gpui-migration.md'], 'push');
            push.packaging_scripts = { result: 'skipped' };
            push.changed_areas.outputs.packaging_scripts = 'false';
            expect(() => requireWorkflowGates(push, 'push')).toThrow('packaging_scripts: skipped');

            const unrelated = makeNeeds(['app/app.vue']);
            expect(unrelated.packaging_scripts).toEqual({ result: 'skipped' });
            expect(() => requireWorkflowGates(unrelated, 'pull_request')).not.toThrow();
        });

        it('watches every file that the packaging script tests load', () => {
            const seen = new Set<string>();
            const queue = ['desktop/scripts/package.test.mjs'];
            for (let file = queue.pop(); file; file = queue.pop()) {
                if (seen.has(file)) {
                    continue;
                }
                seen.add(file);
                const text = readFileSync(resolve(process.cwd(), file), 'utf8');
                for (const [, target] of text.matchAll(/(?:from |import\(|import |require\(|new URL\()\s*'(\.[^']*)'/gu)) {
                    const loaded = join(dirname(file), target!).replaceAll('\\', '/');
                    if (statSync(resolve(process.cwd(), loaded), { throwIfNoEntry: false })?.isFile()) {
                        queue.push(loaded);
                    }
                }
            }
            expect(seen.size).toBeGreaterThan(15);
            expect([...seen].filter((file) => !selectsPackagingScripts([file], 'pull_request'))).toEqual([]);
        });

        it('checks the desktop locale keys in the desktop lane, because a desktop-only change skips Lint', () => {
            const step = jobs.desktop_native!.steps.find(({ run }) => run === 'node scripts/check-locales.mjs');
            expect(step?.if).toBe("${{ matrix.mode == 'clippy' }}");
            for (const completeSet of [false, true]) {
                expect(expandDesktopNativeMatrix(true, completeSet).map(({ mode }) => mode)).toContain('clippy');
            }
        });

        it('shards Rust clippy and nextest compilation with test-fast profile while preserving single-crate scoping', () => {
            const rustJob = jobs.rust!;
            expect(jobs.changed_areas?.outputs?.rust_shards).toBe('${{ steps.classify.outputs.rust_shards }}');
            expect(rustJob.strategy).toEqual({
                'fail-fast': false,
                matrix: { include: '${{ fromJSON(needs.changed_areas.outputs.rust_shards) }}' },
            });
            const clippyStep = rustJob.steps.find(({ name }) => name === 'Rust formatting and clippy')!;
            const testStep = rustJob.steps.find(({ name }) => name === 'Rust tests')!;
            // The shard with workspace_checks lints every selected crate, not only its own.
            expect(clippyStep.if).toContain('matrix.workspace_checks ||');
            expect(clippyStep.env).toEqual({ RUST_CRATES: '${{ needs.changed_areas.outputs.rust_crates }}' });
            expect(testStep.env).toEqual({
                SHARD_NAME: '${{ matrix.shard }}',
                SHARD_CRATES: '${{ toJSON(matrix.crates) }}',
                SHARD_EXCLUDE: '${{ toJSON(matrix.exclude) }}',
                SHARD_TARGETS: '${{ matrix.targets }}',
                SHARD_CACHE_KEY: '${{ matrix.cache_key }}',
            });
            expect(clippyStep.run).toContain('pkg_args+=(-p "$crate")');
            expect(testStep.run).toContain('pkg_args+=(-p "$crate")');
            expect(testStep.run).toContain('--cargo-profile test-fast');
            expect(testStep.run).toContain('RAYON_NUM_THREADS=1');
            expect(testStep.run).toContain('lib) target_args=(--lib) ;;');
            expect(testStep.run).toContain('suite-bins) target_args=(--bins --examples --test suite) ;;');
            expect(testStep.run).not.toContain('rdeps(');
            expect(
                readdirSync(resolve(process.cwd(), 'native/scan-cleanup/tests'))
                    .filter((entry) => entry.endsWith('.rs'))
                    .sort(),
            ).toEqual(['suite.rs']);

            expect(expandRustShardMatrix(false, [])).toEqual([]);
            const fullShards = expandRustShardMatrix(true, []);
            expect(fullShards.map(({ shard }) => shard)).toEqual([
                'scan-cleanup-lib',
                'scan-cleanup-suite',
                'pdf-page-ops',
                'engine',
                'other',
            ]);
            // Every crate runs in exactly one place: the last shard excludes what the others name.
            const { exclude, crates } = fullShards.at(-1)!;
            expect(crates).toEqual([]);
            expect([...exclude].sort()).toEqual([...new Set(fullShards.flatMap((entry) => entry.crates))].sort());
            expect(fullShards.filter(({ workspace_checks }) => workspace_checks).map(({ shard }) => shard)).toEqual(['scan-cleanup-suite']);
            expect(fullShards.every(({ cache_key }) => cache_key === 'native-test-fast-v3')).toBe(true);
            expect(fullShards.filter(({ save_cache }) => save_cache).map(({ shard }) => shard)).toEqual(['other']);
            expect(fullShards.find(({ shard }) => shard === 'scan-cleanup-lib')).toMatchObject({
                targets: 'lib',
                save_cache: false,
            });
            expect(fullShards.find(({ shard }) => shard === 'scan-cleanup-suite')).toMatchObject({
                targets: 'suite-bins',
                save_cache: false,
            });
            expect(expandRustShardMatrix(true, ['evb-pdf-search'])).toMatchObject([
                { shard: 'other', crates: ['evb-pdf-search'], exclude: [], workspace_checks: true },
            ]);
            expect(expandRustShardMatrix(true, ['evb-scan-job', 'evb-pdf-search'])).toMatchObject([
                { shard: 'engine', crates: ['evb-scan-job'], workspace_checks: true },
                { shard: 'other', crates: ['evb-pdf-search'], workspace_checks: false },
            ]);
            expect(expandRustShardMatrix(true, ['evb-engine'])).toMatchObject([
                { shard: 'engine', crates: ['evb-engine'], workspace_checks: true },
            ]);
            expect(
                expandRustShardMatrix(true, ['evb-scan-cleanup']).map(({ shard, workspace_checks }) => ({ shard, workspace_checks })),
            ).toEqual([
                { shard: 'scan-cleanup-lib', workspace_checks: false },
                { shard: 'scan-cleanup-suite', workspace_checks: true },
            ]);
            expect(expandRustShardMatrix(true, ['evb-pdf-page-ops'])).toMatchObject([
                { shard: 'pdf-page-ops', crates: ['evb-pdf-page-ops'], workspace_checks: true },
            ]);
        });

        it('runs the packaged smoke after restoring build and OCR inputs, keyed to the classifier output', () => {
            const steps = jobs.strict_build!.steps;
            const setupStep = steps.find(({ name }) => name === 'Setup CI environment');
            expect(setupStep?.with).toMatchObject({ 'stage-tessdata': '${{ needs.changed_areas.outputs.packaged_smoke }}' });
            const smokeIndex = steps.findIndex(({ name }) => name === 'Smoke test unpacked Linux app');
            expect(steps[smokeIndex]?.if).toBe("${{ needs.changed_areas.outputs.packaged_smoke == 'true' }}");
            expect(jobs.changed_areas?.outputs?.packaged_smoke).toBe('${{ steps.classify.outputs.packaged_smoke }}');
            expect(steps.slice(0, smokeIndex).map(({ name }) => name)).toEqual(
                expect.arrayContaining(['Setup CI environment', 'Strict build']),
            );
        });

        it('runs the catastrophe baseline once in parallel with Rust', () => {
            const command = 'scripts/ci/scan-cleanup-oracles.sh native "$RUNNER_TEMP/scan-cleanup-oracles"';
            const catastrophe = jobs.scan_cleanup_catastrophe!;
            expect(gate.needs).toContain('scan_cleanup_catastrophe');
            expect(catastrophe).toMatchObject({
                if: "${{ contains(fromJSON(needs.changed_areas.outputs.selected), 'scan_cleanup_catastrophe') }}",
                needs: 'changed_areas',
                'timeout-minutes': 20,
            });
            expect(catastrophe.steps.at(-1)).toEqual({ name: 'Scan-cleanup catastrophe baseline', run: command });
            expect(catastrophe.steps.find(({ name }) => name === 'Restore Rust dependency cache')?.with).toEqual({
                workspaces: 'native -> target',
                'shared-key': 'scan-cleanup-catastrophe-v2',
                'cache-all-crates': 'true',
                'save-if': "${{ github.ref == 'refs/heads/main' && needs.changed_areas.outputs.desktop_focus != 'true' }}",
            });
            expect(jobs.rust!.steps.some(({ run }) => /scan-cleanup-(?:oracles|harness)/u.test(run ?? ''))).toBe(false);
        });

        it('wires split esbuild + prebuilt-Nitro browser shards, direct exec signal delivery, stroke-weight eval upload, and the dedicated Landing entry test', () => {
            const browserEsbuild = jobs.browser_integration_esbuild!;
            const browser = jobs.browser_integration!;
            expect(jobs.changed_areas?.outputs?.browser_esbuild_shards).toBe('${{ steps.classify.outputs.browser_esbuild_shards }}');
            expect(jobs.changed_areas?.outputs?.browser_nuxt_shards).toBe('${{ steps.classify.outputs.browser_nuxt_shards }}');
            expect(browserEsbuild.strategy?.matrix.include).toBe('${{ fromJSON(needs.changed_areas.outputs.browser_esbuild_shards) }}');
            expect(browser.strategy?.matrix.include).toBe('${{ fromJSON(needs.changed_areas.outputs.browser_nuxt_shards) }}');

            const esbuildStep = browserEsbuild.steps.find(({ name }) => name === 'Browser integration esbuild tests')!;
            expect(esbuildStep.env).toMatchObject({
                EVB_REQUIRE_PASS_PER_FILE: '1',
                EVB_BROWSER_INTEGRATION_SKIP_APP_SERVER: '1',
                EVB_BROWSER_INTEGRATION_SPECS: '${{ needs.changed_areas.outputs.browser_specs }}',
                EVB_BROWSER_INTEGRATION_SHARD: '${{ matrix.shard }}',
            });
            expect(esbuildStep.run).toContain('exec node scripts/run-browser-integration.mjs --mode=esbuild');

            const browserStep = browser.steps.find(({ name }) => name === 'Browser integration tests')!;
            expect(browserStep.env).toMatchObject({
                EVB_REQUIRE_PASS_PER_FILE: '1',
                EVB_BROWSER_INTEGRATION_USE_PREBUILT: "${{ needs.strict_build.result == 'success' && '1' || '0' }}",
                EVB_BROWSER_INTEGRATION_SPECS: '${{ needs.changed_areas.outputs.browser_specs }}',
                EVB_BROWSER_INTEGRATION_SHARD: '${{ matrix.shard }}',
            });
            expect(browserStep.run).toContain('exec node scripts/run-browser-integration.mjs --mode=nuxt');

            const electronStep = jobs.electron_e2e!.steps.find(({ name }) => name === 'Electron E2E ${{ matrix.label }}')!;
            expect(electronStep.env).toMatchObject({ EVB_REQUIRE_PASS_PER_FILE: '1' });
            expect(electronStep.run).toContain('exec bash scripts/test-electron-e2e-headless.sh');
            const strokeUpload = jobs.scan_cleanup_oracles!.steps.find(({ name }) => name === 'Upload stroke-weight eval report')!;
            expect(strokeUpload.if).toBeUndefined();
            expect(strokeUpload.with).toMatchObject({
                name: 'stroke-weight-eval',
                path: '${{ runner.temp }}/scan-cleanup-oracles/stroke-weight/report.json',
                'retention-days': 30,
                'if-no-files-found': 'ignore',
            });
            expect(jobs.landing?.steps.find(({ name }) => name === 'Landing browser entry test')).toMatchObject({
                env: {
                    EVB_BROWSER_INTEGRATION_SKIP_APP_SERVER: '1',
                    EVB_LANDING_REUSE_BUILD: '1',
                    EVB_REQUIRE_PASS_PER_FILE: '1',
                },
                run: expect.stringContaining(`--reporter=./vitest.shared.config.ts ${LANDING_SPEC}`),
            });
        });

        it('guards CI speed invariants: sparse checkouts, main-only cache saves, Vitest fsModuleCache, and Android Gradle cache', () => {
            // 1. Every non-landing job must use blob:none sparse checkout excluding 71+ MB landing/public/films/.
            for (const [jobId, job] of Object.entries(jobs)) {
                const checkoutSteps = job.steps.filter(({ uses }) => uses?.startsWith('actions/checkout@'));
                expect(checkoutSteps.length, `${jobId} must check out the repository`).toBeGreaterThan(0);
                if (jobId === 'landing') {
                    continue;
                }
                for (const step of checkoutSteps) {
                    const sparse = String(step.with?.['sparse-checkout'] ?? '');
                    expect(step.with?.filter, `${jobId} checkout must set filter: blob:none`).toBe('blob:none');
                    expect(sparse.trim().length, `${jobId} checkout must define sparse-checkout`).toBeGreaterThan(0);
                    const coneModeDisabled = step.with?.['sparse-checkout-cone-mode'] === false;
                    if (coneModeDisabled) {
                        const patterns = sparse.split('\n').map((line) => line.trim());
                        // Either the films are excluded by name, or every top-level directory is
                        // excluded and landing/ is never added back.
                        const excludesAllDirectories = patterns.includes('!/*/') && !patterns.some((line) => line.startsWith('/landing'));
                        expect(
                            patterns.includes('!/landing/public/films/') || excludesAllDirectories,
                            `${jobId} non-cone sparse checkout must exclude landing/public/films`,
                        ).toBe(true);
                    } else {
                        expect(sparse, `${jobId} cone sparse checkout must not include landing`).not.toMatch(/(?:^|\n)\s*landing\b/u);
                    }
                }
            }
            expect(String(jobs.publication_policy?.steps[0]?.with?.['sparse-checkout'] ?? '').trim()).toBe('scripts');
            const freezeGuardStep = jobs.publication_policy?.steps.find(
                (step) => step.name === 'Enforce .github/ freeze during live release publication',
            );
            expect(freezeGuardStep?.if).toBe("${{ github.event_name == 'pull_request' }}");
            expect(freezeGuardStep?.run).toContain('git diff --name-only "${PR_BASE_SHA}...${PR_HEAD_SHA}" -- .github/');
            expect(freezeGuardStep?.run).toContain('node scripts/release/live-release-freeze.mjs');
            expect(String(jobs.changed_areas?.steps[0]?.with?.['sparse-checkout'] ?? '')).toContain('!/app/');
            expect(String(jobs.gates_ok?.steps[0]?.with?.['sparse-checkout'] ?? '')).not.toMatch(/(?:^|\n)\s*(?:app|electron|landing)\b/u);

            // 2. No PR cache thrash: forbid unscoped actions/cache@ and require main-only guards on every cache save.
            const actionFiles = [
                '.github/actions/setup-ci-env/action.yml',
                '.github/actions/setup-android/action.yml',
                '.github/actions/setup-fixture-codec/action.yml',
            ];
            const allStepSources: Array<{
                owner: string;
                steps: { name?: string; if?: string; uses?: string; with?: Record<string, unknown> }[];
            }> = [
                ...Object.entries(jobs).map(([jobId, job]) => ({ owner: `ci.yml:${jobId}`, steps: job.steps })),
                ...actionFiles.map((file) => {
                    const parsed = parseYaml(readFileSync(resolve(process.cwd(), file), 'utf8')) as {
                        runs: { steps: { name?: string; if?: string; uses?: string; with?: Record<string, unknown> }[] };
                    };
                    return { owner: file, steps: parsed.runs.steps };
                }),
            ];
            for (const { owner, steps } of allStepSources) {
                for (const step of steps) {
                    const uses = step.uses ?? '';
                    expect(
                        uses,
                        `${owner} (${step.name ?? 'unnamed'}) must use actions/cache/restore + main-only save instead of actions/cache@`,
                    ).not.toMatch(/^actions\/cache@/u);
                    if (uses.startsWith('actions/cache/save@')) {
                        expect(String(step.if ?? ''), `${owner} (${step.name ?? 'unnamed'}) must save caches only on main`).toContain(
                            'refs/heads/main',
                        );
                    }
                    if (uses.startsWith('Swatinem/rust-cache@')) {
                        expect(String(step.with?.['save-if'] ?? ''), `${owner} rust-cache must save only on main`).toContain(
                            'refs/heads/main',
                        );
                    }
                }
            }

            // 3. Vitest persistent module transform cache enabled in config and wired to main-only CI cache.
            const vitestRootConfig = readFileSync(resolve(process.cwd(), 'vitest.config.ts'), 'utf8');
            expect(vitestRootConfig).toContain('fsModuleCache: true');
            const cachedProjectNames = ['unit-core', 'unit-app', 'unit-electron', 'unit-scripts', 'unit-policy', 'integration-wasm'];
            for (const projectName of cachedProjectNames) {
                const project = vitestProjects.find((entry) => entry.test?.name === projectName);
                const fsModuleCache = project?.test && 'fsModuleCache' in project.test ? project.test.fsModuleCache : undefined;
                expect(fsModuleCache, `Vitest project ${projectName} must keep fsModuleCache: true`).toBe(true);
            }
            for (const jobId of ['unit_app', 'unit'] as const) {
                const jobSteps = jobs[jobId]!.steps;
                const restoreIdx = jobSteps.findIndex(({ name }) => name === 'Restore Vitest module cache');
                const saveIdx = jobSteps.findIndex(({ name }) => name === 'Save Vitest module cache on main');
                expect(restoreIdx, `${jobId} must restore node_modules/.vitest-cache`).toBeGreaterThan(-1);
                expect(saveIdx, `${jobId} must save node_modules/.vitest-cache on main`).toBeGreaterThan(restoreIdx);
                expect(jobSteps[restoreIdx]?.with?.path).toBe('node_modules/.vitest-cache');
                expect(jobSteps[saveIdx]?.with?.path).toBe('node_modules/.vitest-cache');
            }

            // 4. Android Build restores and saves Gradle wrapper/module caches on main only.
            const androidSteps = jobs.android_build!.steps;
            const gradleRestoreIdx = androidSteps.findIndex(({ name }) => name === 'Restore Gradle cache');
            const gradleRunIdx = androidSteps.findIndex(({ name }) => name === 'Run Android unit tests and assemble APKs');
            const gradleSaveIdx = androidSteps.findIndex(({ name }) => name === 'Save Gradle cache on main');
            expect(gradleRestoreIdx).toBeGreaterThan(-1);
            expect(gradleRestoreIdx).toBeLessThan(gradleRunIdx);
            expect(gradleSaveIdx).toBeGreaterThan(gradleRunIdx);
            expect(String(androidSteps[gradleRestoreIdx]?.with?.path ?? '')).toContain('~/.gradle/caches/modules-2');
            expect(String(androidSteps[gradleRestoreIdx]?.with?.path ?? '')).toContain('~/.gradle/wrapper');
        });

        it.each([
            { event: 'pull_request', files: [OPTIMIZE_PREVIEW] },
            { event: 'pull_request', files: ['README.md'] },
            { event: 'pull_request', files: ['native/pdf-search/src/lib.rs'] },
            { event: 'pull_request', files: ['native/scan-cleanup/src/lib.rs'] },
            { event: 'push', files: ['docs/testing.md'] },
            { event: 'pull_request', files: ['desktop/src/main.rs', 'desktop/Cargo.lock'] },
            { event: 'pull_request', files: ['desktop/src/main.rs', 'app/app.vue'] },
            { event: 'push', files: ['native/pdf-search/src/lib.rs'] },
            { event: 'workflow_dispatch', files: [] },
        ])('allows selected successes and applicable skips for $event', ({ event, files }) => {
            expect(() => requireWorkflowGates(makeNeeds(files, event), event)).not.toThrow();
        });

        it('requires the documentation-only decision before accepting a lint-only selection', () => {
            const needs = makeNeeds(['README.md']);
            needs.changed_areas.outputs.docs_only = 'false';
            expect(() => requireWorkflowGates(needs, 'pull_request')).toThrow('Incomplete changed-area job selection');

            const mixedNeeds = makeNeeds(['app/app.vue']);
            mixedNeeds.changed_areas.outputs.docs_only = 'true';
            expect(() => requireWorkflowGates(mixedNeeds, 'pull_request')).toThrow('Incomplete changed-area job selection');
        });

        it('keeps the docs-only fast lint path independent of .nuxt/tsconfig.json', () => {
            const docsSelection = classifyChangedFiles(['docs/gpui-next-parity.md'], { event: 'pull_request' });
            expect(docsSelection.docsOnly).toBe(true);
            expect(docsSelection.selected).toEqual(['publication_policy', 'lint']);

            const ciSource = readFileSync(resolve(process.cwd(), '.github/workflows/ci.yml'), 'utf8');
            const fastStepMatch = /Verify Markdown links and anchors \(docs-only fast path\)[\s\S]{0,300}run:\s*(.+)/u.exec(ciSource);
            expect(fastStepMatch?.[1]?.trim()).toBe('node scripts/ci/check-markdown-links.mjs');

            const tmpRepo = mkdtempSync(join(tmpdir(), 'evb-docs-only-lint-'));
            try {
                mkdirSync(join(tmpRepo, 'docs'), { recursive: true });
                writeFileSync(join(tmpRepo, 'docs/gpui-next-parity.md'), '# GPUI Parity\n\nSee [anchor](#gpui-parity).\n', 'utf8');
                const ok = spawnSync(process.execPath, [resolve(process.cwd(), 'scripts/ci/check-markdown-links.mjs'), '--root', tmpRepo], {
                    encoding: 'utf8',
                });
                expect(ok.status, ok.stderr).toBe(0);
                expect(ok.stdout).toContain('valid across 1 file(s)');

                writeFileSync(join(tmpRepo, 'docs/gpui-next-parity.md'), '# GPUI Parity\n\nSee [broken](missing.md).\n', 'utf8');
                const bad = spawnSync(
                    process.execPath,
                    [resolve(process.cwd(), 'scripts/ci/check-markdown-links.mjs'), '--root', tmpRepo],
                    {
                        encoding: 'utf8',
                    },
                );
                expect(bad.status).toBe(1);
                expect(bad.stderr).toContain('missing.md (target does not exist)');
            } finally {
                rmSync(tmpRepo, { recursive: true, force: true });
            }
        });

        it('requires desktop_native, desktop_native_windows_exe, and the desktop-only decision before accepting a desktop-only selection', () => {
            const needs = makeNeeds(['desktop/src/main.rs']);
            expect(needs.changed_areas.outputs.desktop_only).toBe('true');
            expect(JSON.parse(needs.changed_areas.outputs.desktop_crates!)).toEqual(['evb-desktop']);
            needs.desktop_native = { result: 'failure' };
            expect(() => requireWorkflowGates(needs, 'pull_request')).toThrow('desktop_native: failure');

            for (const linuxJob of [
                'desktop_native_linux_build',
                'desktop_native_linux_tests',
                'desktop_native_linux_roundtrip',
                'desktop_engine_tests',
            ] as const) {
                for (const result of ['failure', 'cancelled', 'skipped'] as const) {
                    const broken = makeNeeds(['desktop/src/main.rs']);
                    broken[linuxJob] = { result };
                    expect(() => requireWorkflowGates(broken, 'pull_request')).toThrow(`${linuxJob}: ${result}`);
                }
            }

            const missingWinExe = makeNeeds(['desktop/src/main.rs']);
            missingWinExe.desktop_native_windows_exe = { result: 'skipped' };
            expect(() => requireWorkflowGates(missingWinExe, 'pull_request')).toThrow('desktop_native_windows_exe: skipped');

            const missingParts = makeNeeds(['desktop/src/main.rs'], 'workflow_dispatch');
            missingParts.desktop_native_parts = { result: 'skipped' };
            expect(() => requireWorkflowGates(missingParts, 'workflow_dispatch')).toThrow('desktop_native_parts: skipped');

            for (const result of ['failure', 'cancelled', 'skipped']) {
                const missingEngineTests = makeNeeds(['desktop/src/main.rs'], 'push');
                missingEngineTests.desktop_engine_tests = { result };
                expect(() => requireWorkflowGates(missingEngineTests, 'push')).toThrow(`desktop_engine_tests: ${result}`);
            }

            const updaterChange = makeNeeds(['desktop/updater/src/lib.rs']);
            expect(JSON.parse(updaterChange.changed_areas.outputs.desktop_crates!)).toEqual([]);

            const versionChange = makeNeeds(['desktop/src/version.rs'], 'push');
            expect(JSON.parse(versionChange.changed_areas.outputs.desktop_crates!)).toEqual([]);

            const pushDesktop = makeNeeds(['desktop/src/main.rs'], 'push');
            expect(JSON.parse(pushDesktop.changed_areas.outputs.desktop_crates!)).toEqual(['evb-desktop']);
            expect(() => requireWorkflowGates(pushDesktop, 'push')).not.toThrow();

            const pushUpdater = makeNeeds(['desktop/updater/src/lib.rs'], 'push');
            expect(JSON.parse(pushUpdater.changed_areas.outputs.desktop_crates!)).toEqual([]);

            const dispatchDesktop = makeNeeds(['desktop/src/main.rs'], 'workflow_dispatch');
            expect(JSON.parse(dispatchDesktop.changed_areas.outputs.desktop_crates!)).toEqual([]);

            const undeclared = makeNeeds(['desktop/src/main.rs']);
            undeclared.changed_areas.outputs.desktop_only = 'false';
            expect(() => requireWorkflowGates(undeclared, 'pull_request')).toThrow('Incomplete changed-area job selection');

            const mixedNeeds = makeNeeds(['desktop/src/main.rs', 'app/app.vue']);
            mixedNeeds.changed_areas.outputs.desktop_only = 'true';
            expect(() => requireWorkflowGates(mixedNeeds, 'pull_request')).toThrow('Incomplete changed-area job selection');

            const tamperedMatrix = makeNeeds(['desktop/src/main.rs'], 'push', { desktopFocus: true });
            tamperedMatrix.changed_areas.outputs.desktop_matrix = JSON.stringify(expandDesktopNativeMatrix(true, true, 'push'));
            expect(() => requireWorkflowGates(tamperedMatrix, 'push')).toThrow('Invalid desktop_native matrix selection');
        });

        it.each([
            ['native/ocr-policy/src/selection.rs'],
            ['native/evb-engine/src/main.rs'],
            ['native/evb-engine/Cargo.toml'],
            ['native/pdf-page-ops/Cargo.toml'],
            ['native/Cargo.toml'],
            ['native/Cargo.lock'],
            ['native/ocr-policy/src/selection.rs', 'scripts/verify.mjs'],
        ])('requires native PDF integration before merging %s', (...files) => {
            const needs = makeNeeds(files, 'pull_request', { desktopFocus: true });
            expect(needs.build_native_linux?.result).toBe('success');
            expect(needs.native_pdf_integration?.result).toBe('success');
            expect(() => requireWorkflowGates(needs, 'pull_request')).not.toThrow();
            needs.native_pdf_integration = { result: 'skipped' };
            expect(() => requireWorkflowGates(needs, 'pull_request')).toThrow('native_pdf_integration');
        });

        describe('merge gate and complete set', () => {
            const mergeGate = { desktopFocus: true };

            it('leaves only the declared after-merge jobs out of a pull request', () => {
                const options = { ...RUST_PR, ...mergeGate };
                for (const file of ['unknown-folder/new-file.txt', 'app/app.vue', 'electron-builder.yml', 'android/app/build.gradle']) {
                    const complete = classifyChangedFiles([file], { ...options, prLabels: [FULL_CI_LABEL] });
                    const reduced = classifyChangedFiles([file], options);
                    expect(complete.complete_set, file).toBe(true);
                    expect(reduced, file).toMatchObject({ complete_set: false, lanes: [], browser_specs: [], packaged_smoke: false });
                    expect(reduced.selected, file).toEqual(complete.selected.filter((job) => !AFTER_MERGE_JOBS.includes(job)));
                    expect(reduced.selected, file).toEqual(expect.arrayContaining(BASE_JOBS));
                }
            });

            it.each(['workflow_dispatch', 'schedule', ''])('never reduces the selection for event "%s"', (event) => {
                for (const files of [
                    null,
                    ['unknown-folder/new-file.txt'],
                    ['app/app.vue'],
                    ['desktop/src/main.rs'],
                    ['native/pdf-page-ops/src/lib.rs'],
                    ['README.md'],
                ]) {
                    const focused = classifyChangedFiles(files, { event, desktopFocus: true });
                    const full = classifyChangedFiles(files, { event, desktopFocus: false });
                    expect(focused.complete_set, String(files)).toBe(true);
                    expect(focused.selected, String(files)).toEqual(full.selected);
                    if (event === 'workflow_dispatch') {
                        expect(focused.selected, String(files)).toEqual([...ALL_GATED_JOBS]);
                        expect(focused.packaged_smoke).toBe(true);
                    }
                    expect(focused.lanes, String(files)).toEqual(full.lanes);
                    expect(focused.browser_specs, String(files)).toEqual(full.browser_specs);
                }
            });

            it('accepts a reduced Linux set on pull_request and push, and requires the complete set on schedule and workflow_dispatch', () => {
                for (const files of [['app/app.vue'], ['desktop/src/main.rs'], ['unknown-folder/new-file.txt']]) {
                    const reducedPr = makeNeeds(files, 'pull_request', mergeGate);
                    expect(reducedPr.changed_areas.outputs.complete_set).toBe('false');
                    expect(() => requireWorkflowGates(reducedPr, 'pull_request')).not.toThrow();

                    const reducedPush = makeNeeds(files, 'push', mergeGate);
                    expect(reducedPush.changed_areas.outputs.complete_set).toBe('false');
                    expect(() => requireWorkflowGates(reducedPush, 'push')).not.toThrow();

                    for (const event of ['workflow_dispatch', 'schedule', 'merge_group', '']) {
                        expect(() => requireWorkflowGates(reducedPr, event), event).toThrow();
                    }
                    expect(() => requireWorkflowGates(reducedPr, 'merge_group')).toThrow('Only pull_request or push under desktop-focus');
                }
            });

            it('rejects a selection whose declared size does not match its jobs', () => {
                const undeclared = makeNeeds(['app/app.vue'], 'pull_request', mergeGate);
                undeclared.changed_areas.outputs.complete_set = undefined;
                expect(() => requireWorkflowGates(undeclared, 'pull_request')).toThrow('Invalid changed-area job selection');

                const mislabelled = makeNeeds(['app/app.vue'], 'pull_request', { ...mergeGate, prLabels: [FULL_CI_LABEL] });
                expect(() => requireWorkflowGates(mislabelled, 'pull_request')).not.toThrow();
                mislabelled.changed_areas.outputs.complete_set = 'false';
                expect(() => requireWorkflowGates(mislabelled, 'pull_request')).toThrow('Incomplete changed-area job selection');
            });

            it('runs Linux engine tests in parallel on PRs and main pushes, Linux-only clippy on main pushes, and all 3 desktop OSes on complete runs', () => {
                expect(expandDesktopNativeMatrix(true, false, 'pull_request').map(({ label }) => label)).toEqual([
                    'Desktop Native Clippy & Fmt (x86_64-unknown-linux-gnu)',
                    'Desktop Native Check (x86_64-pc-windows-msvc)',
                ]);
                expect(expandDesktopNativeMatrix(true, false, 'push').map(({ label }) => label)).toEqual([
                    'Desktop Native Clippy & Fmt (x86_64-unknown-linux-gnu)',
                ]);
                const complete = expandDesktopNativeMatrix(true, true, 'schedule');
                expect(complete).toHaveLength(3);
                expect(complete).toEqual(
                    expect.arrayContaining([
                        expect.objectContaining({ target: 'aarch64-apple-darwin', mode: 'full' }),
                        expect.objectContaining({ target: 'x86_64-pc-windows-msvc', mode: 'full' }),
                        expect.objectContaining({ target: 'x86_64-unknown-linux-gnu', mode: 'clippy' }),
                    ]),
                );
                expect(expandDesktopNativeMatrix(false, true)).toEqual([]);
                expect(jobs.desktop_native_linux_build?.needs).toBe('changed_areas');
                expect(jobs.desktop_native_linux_tests?.needs).toEqual(['changed_areas', 'desktop_native_linux_build']);
                expect(jobs.desktop_native_linux_tests?.strategy?.matrix.lane).toEqual([
                    'shard-1',
                    'shard-2',
                    'shard-3',
                    'shard-4',
                    'layout',
                ]);
                expect(jobs.desktop_native_linux_roundtrip?.needs).toEqual(['changed_areas', 'desktop_native_linux_build']);
                expect(jobs.desktop_native_parts?.needs).toEqual(['changed_areas', 'desktop_native']);
                expect(jobs.desktop_native_parts?.if).toContain("needs.changed_areas.outputs.complete_set == 'true'");
                expect(gate.steps.some(({ name }) => name === 'Verify Linux desktop test accounting')).toBe(true);
                expect(gate.steps.some(({ name }) => name === 'Verify macOS and Windows desktop test accounting')).toBe(true);
                expect(jobs.desktop_native_windows_exe?.if).toContain("needs.changed_areas.outputs.complete_set == 'true'");
                expect(jobs.desktop_engine_tests?.needs).toEqual(['changed_areas', 'desktop_native_linux_build', 'build_native_linux']);
                expect(jobs.desktop_engine_tests?.if).toContain(
                    "contains(fromJSON(needs.changed_areas.outputs.selected), 'desktop_native')",
                );
                expect(jobs.desktop_engine_tests?.if).not.toContain("&& needs.changed_areas.outputs.complete_set == 'true'");
                expect(jobs.desktop_engine_tests_windows?.needs).toEqual([
                    'changed_areas',
                    'desktop_native',
                    'windows_atomic_pdf_replacement',
                ]);
                expect(jobs.desktop_engine_tests_windows?.if).toContain("needs.changed_areas.outputs.complete_set == 'true'");
                expect(
                    jobs.desktop_engine_tests_windows?.steps.some(({ uses }) => uses === './.github/actions/setup-windows-lld-link'),
                ).toBe(true);
                expect(jobs.desktop_engine_windows_build).toBeUndefined();
            });

            it('runs the desktop lanes for an engine change on main, where the engine tests need them', () => {
                const files = ['native/pdf-page-ops/src/lib.rs'];
                expect(classifyChangedFiles(files, { event: 'push' }).selected).toContain('desktop_native');
                expect(classifyChangedFiles(files, { ...RUST_PR, ...COMPLETE_PR }).selected).toContain('desktop_native');
                expect(classifyChangedFiles(files, { ...RUST_PR, ...mergeGate }).selected).not.toContain('desktop_native');
                expect(classifyChangedFiles(files, RUST_PR).selected).not.toContain('desktop_native');
            });

            it('gives no job the right to cancel a run, so a slow failure on main ends as a failure', () => {
                expect(Object.values(jobs).some((job) => job.permissions?.actions === 'write')).toBe(false);
            });
        });

        it('runs single-pass gates_ok on non-draft PRs and skips changed_areas and gates_ok on drafts', () => {
            const ciWorkflow = parseYaml(readFileSync(resolve(process.cwd(), '.github/workflows/ci.yml'), 'utf8')) as {
                concurrency: { group: string; 'cancel-in-progress': string };
            };
            expect(ciWorkflow.concurrency.group).toContain('github.ref');
            expect(ciWorkflow.concurrency.group).toContain('github.sha');
            expect(ciWorkflow.concurrency.group).not.toContain("github.event_name == 'pull_request' && github.ref || github.run_id");
            expect(ciWorkflow.concurrency['cancel-in-progress']).toBe("${{ github.event_name == 'pull_request' }}");
            const bpWorkflow = parseYaml(readFileSync(resolve(process.cwd(), '.github/workflows/platform-breakpoint.yml'), 'utf8')) as {
                concurrency: { group: string; 'cancel-in-progress': boolean };
            };
            expect(bpWorkflow.concurrency.group).toContain('github.sha');
            expect(bpWorkflow.concurrency['cancel-in-progress']).toBe(false);
            expect(jobs.publication_policy?.name).toBe('Publication Policy');
            // GitHub counts a skipped required check as passed, so a draft must not publish the required name.
            expect(gate.name).toBe(
                "${{ github.event_name == 'pull_request' && github.event.pull_request.draft && 'gates_ok (draft, not run)' || 'gates_ok' }}",
            );
            expect(jobs.changed_areas?.if?.replace(/\s+/gu, ' ').trim()).toBe(
                "${{ !(github.event_name == 'pull_request' && github.event.pull_request.draft) }}",
            );
            expect(gate.if?.replace(/\s+/gu, ' ').trim()).toBe(
                "${{ always() && !(github.event_name == 'pull_request' && github.event.pull_request.draft) }}",
            );
            const nightly = parseYaml(readFileSync(resolve(process.cwd(), '.github/workflows/ci-nightly.yml'), 'utf8')) as {
                jobs: Record<string, { needs?: string | string[]; steps?: { run?: string; with?: Record<string, string> }[] }>;
            };
            expect(nightly.jobs.nightly_browser_wasm).toBeUndefined();
            expect(nightly.jobs.electron_e2e_macos_build).toBeUndefined();
            expect(nightly.jobs.nightly_electron_e2e_macos).toBeUndefined();
            expect(nightly.jobs.nightly_electron_e2e_macos_extended).toBeUndefined();
            expect(nightly.jobs.nightly_desktop_native_release).toBeDefined();
            expect(nightly.jobs.report?.needs).toContain('nightly_desktop_native_release');
            // Android runs once a day, in the daily full ci.yml run.
            expect(Object.keys(nightly.jobs).filter((jobId) => jobId.includes('android'))).toEqual([]);
            expect(jobs.android_build).toBeDefined();
            expect(jobs.android_e2e).toBeDefined();
            const needs = makeNeeds([OPTIMIZE_PREVIEW]);
            needs.changed_areas.result = 'cancelled';
            expect(() => requireWorkflowGates(needs, 'pull_request')).toThrow('changed_areas: cancelled');
            expect(() => requireWorkflowGates(needs, 'push')).toThrow('changed_areas: cancelled');
        });

        it('leaves nightly desktop Clippy and tests to the daily full CI run where that covers the target', () => {
            const nightly = parseYaml(readFileSync(resolve(process.cwd(), '.github/workflows/ci-nightly.yml'), 'utf8')) as {
                jobs: {
                    nightly_desktop_native_release: {
                        steps: { name?: string; if?: string }[];
                        strategy: { matrix: { include: { target: string; check?: boolean }[] } };
                    };
                };
            };
            const { steps, strategy } = nightly.jobs.nightly_desktop_native_release;
            expect(strategy.matrix.include).toHaveLength(5);
            expect(strategy.matrix.include.filter(({ check }) => check).map(({ target }) => target)).toEqual([
                'aarch64-unknown-linux-gnu',
                'aarch64-pc-windows-msvc',
            ]);
            for (const name of ['Clippy', 'Tests']) {
                expect(steps.find((step) => step.name === name)?.if, name).toBe('${{ matrix.check == true }}');
            }
            expect(steps.find((step) => step.name === 'Release build')).toBeDefined();
            expect(steps.find((step) => step.name === 'Release build')?.if).toBeUndefined();
        });

        it.each(['skipped', 'cancelled', 'failure', 'missing'])(
            'rejects a selected unit_app, Electron, or catastrophe job with result %s',
            (result) => {
                for (const [job, needs] of [
                    ['unit_app', makeNeeds([OPTIMIZE_PREVIEW])],
                    ['electron_e2e', makeNeeds([OPTIMIZE_PREVIEW])],
                    ['scan_cleanup_catastrophe', makeNeeds(['native/Cargo.toml'])],
                ] as const) {
                    if (result === 'missing') {
                        Reflect.deleteProperty(needs, job);
                    } else {
                        needs[job] = { result };
                    }
                    expect(() => requireWorkflowGates(needs, 'pull_request')).toThrow(`${job}: ${result}`);
                }
            },
        );

        it('pins same-run WASM handoffs by digest and attests the transfer only in the verdict job', () => {
            const buildWasm = jobs.build_wasm!;
            expect(buildWasm.permissions).toBeUndefined();
            expect(buildWasm.outputs).toMatchObject({ sha256: '${{ steps.pack.outputs.sha256 }}' });
            expect(buildWasm.steps.find(({ id }) => id === 'pack')?.run).toContain('sha256sum browser-wasm.tar');
            expect(buildWasm.steps.some(({ uses }) => uses?.startsWith('actions/attest-build-provenance@'))).toBe(false);
            for (const jobName of ['unit_wasm'] as const) {
                const restoreStep = jobs[jobName]!.steps.find(({ name }) => name === 'Verify and restore browser WASM')!;
                expect(restoreStep.env, jobName).toMatchObject({
                    EVB_WASM_PRODUCER_ATTEMPT: '${{ needs.build_wasm.outputs.attempt }}',
                    EVB_WASM_ARCHIVE_SHA256: '${{ needs.build_wasm.outputs.sha256 }}',
                });
            }

            expect(gate.permissions).toEqual({
                actions: 'read',
                attestations: 'write',
                contents: 'read',
                'id-token': 'write',
                'pull-requests': 'read',
            });
            const attestSteps = Object.values(jobs).flatMap(({ steps }) =>
                steps.filter(({ uses }) => uses?.startsWith('actions/attest-build-provenance@')),
            );
            expect(attestSteps).toHaveLength(1);
            const attestStep = gate.steps.find(({ name }) => name === 'Attest browser WASM transfer')!;
            expect(attestSteps[0]).toBe(attestStep);
            expect(attestStep.if).toBe("${{ needs.build_wasm.result == 'success' }}");
            expect(attestStep.with).toEqual({
                'subject-name': 'browser-wasm.tar',
                'subject-digest': 'sha256:${{ needs.build_wasm.outputs.sha256 }}',
            });
        });

        it('wires baseline reuse, WASM cache-hit bypass, cross-run WASM transfer, and exact-head receipt upload into ci.yml and requireWorkflowGates', () => {
            expect(jobs.changed_areas?.outputs?.reused_baseline_run_id).toBe('${{ steps.classify.outputs.reused_baseline_run_id }}');
            expect(jobs.changed_areas?.outputs?.reused_baseline_attempt).toBe('${{ steps.classify.outputs.reused_baseline_attempt }}');
            expect(jobs.changed_areas?.outputs?.reused_baseline_wasm_attempt).toBe(
                '${{ steps.classify.outputs.reused_baseline_wasm_attempt }}',
            );
            expect(jobs.changed_areas?.outputs?.reused_baseline_commit).toBe('${{ steps.classify.outputs.reused_baseline_commit }}');
            expect(jobs.changed_areas?.outputs?.wasm_cache_hit).toBe('${{ steps.classify.outputs.wasm_cache_hit }}');

            for (const jobName of ['unit_wasm', 'strict_build', 'browser_integration_esbuild', 'browser_integration'] as const) {
                const condition = jobs[jobName]?.if ?? '';
                expect(condition, jobName).toContain("needs.build_wasm.result == 'skipped'");
                expect(condition, jobName).toContain("needs.changed_areas.outputs.wasm_cache_hit == 'true'");
            }
            expect(jobs.windows_atomic_pdf_replacement?.if ?? '').not.toContain('needs.build_wasm');
            for (const jobName of ['scan_cleanup_oracles', 'electron_e2e'] as const) {
                const condition = jobs[jobName]?.if ?? '';
                expect(condition, jobName).toContain('!cancelled()');
                expect(condition, jobName).toContain("needs.changed_areas.result == 'success'");
                expect(condition, jobName).toContain("needs.strict_build.result == 'success'");
            }
            for (const jobName of ['strict_build', 'browser_integration_esbuild', 'browser_integration'] as const) {
                const downloadStep = jobs[jobName]!.steps.find(({ name }) => name === 'Download browser WASM builds')!;
                expect(downloadStep.with).toMatchObject({
                    name: 'browser-wasm',
                    'run-id':
                        "${{ needs.changed_areas.outputs.reused_baseline_wasm_attempt != '' && needs.changed_areas.outputs.reused_baseline_run_id || github.run_id }}",
                    'github-token': '${{ github.token }}',
                });
                const restoreStep = jobs[jobName]!.steps.find(({ name }) => name === 'Verify and restore browser WASM')!;
                expect(restoreStep.env).toMatchObject({
                    EVB_WASM_PRODUCER_RUN_ID:
                        "${{ needs.changed_areas.outputs.reused_baseline_wasm_attempt != '' && needs.changed_areas.outputs.reused_baseline_run_id || github.run_id }}",
                    EVB_WASM_PRODUCER_ATTEMPT:
                        '${{ needs.changed_areas.outputs.reused_baseline_wasm_attempt || needs.build_wasm.outputs.attempt }}',
                    EVB_WASM_PRODUCER_COMMIT:
                        "${{ needs.changed_areas.outputs.reused_baseline_wasm_attempt != '' && needs.changed_areas.outputs.reused_baseline_commit || '' }}",
                    EVB_WASM_ARCHIVE_SHA256:
                        "${{ needs.changed_areas.outputs.reused_baseline_wasm_attempt == '' && needs.build_wasm.outputs.sha256 || '' }}",
                });
            }

            const reverifyStep = gate.steps.find(({ name }) => name === 'Re-verify reused baseline')!;
            const stepNames = gate.steps.map(({ name }) => name);
            expect(stepNames.indexOf('Attest browser WASM transfer')).toBe(stepNames.indexOf('Require every applicable gate') + 1);
            expect(stepNames.indexOf('Attest browser WASM transfer')).toBeLessThan(stepNames.indexOf('Write exact-head CI receipt'));
            expect(reverifyStep.if).toBe("${{ needs.changed_areas.outputs.reused_baseline_run_id != '' }}");
            expect(reverifyStep.run).toContain('--verify-reused-baseline');
            expect(reverifyStep.run).toContain('--wasm-attempt "$REUSED_WASM_ATTEMPT"');
            const writeReceiptStep = gate.steps.find(({ name }) => name === 'Write exact-head CI receipt')!;
            expect(writeReceiptStep.run).toContain('scripts/ci/exact-head-receipt.mjs --write');
            expect(writeReceiptStep.run).toContain('--lanes-json "$lanes_json"');
            expect(writeReceiptStep.run).toContain('--browser-specs-json "$BROWSER_SPECS_JSON"');
            const classifyStep = jobs.changed_areas!.steps.find(({ id }) => id === 'classify')!;
            expect(classifyStep.run).toContain('scripts/ci/push-diff-base.sh');
            expect(jobs.changed_areas?.outputs?.complete_set).toBe('${{ steps.classify.outputs.complete_set }}');
            const uploadReceiptStep = gate.steps.find(({ name }) => name === 'Upload exact-head CI receipt')!;
            expect(uploadReceiptStep.with).toMatchObject({
                name: 'ci-exact-head-receipt-attempt-${{ github.run_attempt }}',
                'retention-days': 7,
            });

            const reusedBaseline = { runId: '55123', attempt: '2', wasmAttempt: '1', commit: 'a'.repeat(40) };
            const selection = classifyChangedFiles([OPTIMIZE_PREVIEW], { ...RUST_PR, event: 'pull_request', reusedBaseline });
            expect(selection.selected).toEqual(['publication_policy', 'strict_build', 'browser_integration', 'electron_e2e']);
            expect(expandUnitAppShardMatrix(selection.selected.includes('unit_app'))).toEqual([]);

            const splitBrowser = expandSplitBrowserIntegrationShards(selection.browser_specs);
            const reusedNeeds: IWorkflowNeeds = {
                ...Object.fromEntries(ALL_JOBS.map((job) => [job, { result: selection.selected.includes(job) ? 'success' : 'skipped' }])),
                build_native_linux: { result: selection.selected.includes('strict_build') ? 'success' : 'skipped' },
                packaging_scripts: { result: 'skipped' },
                desktop_native_parts: { result: selection.selected.includes('desktop_native') ? 'success' : 'skipped' },
                desktop_native_linux_build: { result: selection.selected.includes('desktop_native') ? 'success' : 'skipped' },
                desktop_native_linux_tests: { result: selection.selected.includes('desktop_native') ? 'success' : 'skipped' },
                desktop_native_linux_roundtrip: { result: selection.selected.includes('desktop_native') ? 'success' : 'skipped' },
                desktop_native_windows_exe: { result: selection.selected.includes('desktop_native') ? 'success' : 'skipped' },
                desktop_engine_tests: { result: selection.selected.includes('desktop_native') ? 'success' : 'skipped' },
                desktop_engine_tests_windows: { result: selection.selected.includes('desktop_native') ? 'success' : 'skipped' },
                browser_integration: { result: splitBrowser.nuxt.length > 0 ? 'success' : 'skipped' },
                browser_integration_esbuild: { result: splitBrowser.esbuild.length > 0 ? 'success' : 'skipped' },
                changed_areas: {
                    result: 'success',
                    outputs: {
                        selected: JSON.stringify(selection.selected),
                        docs_only: JSON.stringify(selection.docsOnly),
                        complete_set: 'true',
                        wasm_cache_hit: 'false',
                        native_cache_hit: 'false',
                        packaging_scripts: 'false',
                        lanes: JSON.stringify(expandElectronE2ELaneMatrix(selection.lanes)),
                        selected_lanes: JSON.stringify(selection.lanes),
                        browser_specs: JSON.stringify(selection.browser_specs),
                        browser_shards: JSON.stringify(expandBrowserIntegrationShardMatrix(selection.browser_specs)),
                        browser_esbuild_shards: JSON.stringify(splitBrowser.esbuild),
                        browser_nuxt_shards: JSON.stringify(splitBrowser.nuxt),
                        rust_crates: JSON.stringify(selection.rust_crates),
                        rust_shards: JSON.stringify(selection.rust_shards),
                        rust_catastrophe: JSON.stringify(selection.rust_catastrophe),
                        unit_app_shards: JSON.stringify(expandUnitAppShardMatrix(selection.selected.includes('unit_app'))),
                        reused_baseline_run_id: reusedBaseline.runId,
                        reused_baseline_attempt: reusedBaseline.attempt,
                        reused_baseline_wasm_attempt: reusedBaseline.wasmAttempt,
                        reused_baseline_commit: reusedBaseline.commit,
                    },
                },
            };
            expect(() => requireWorkflowGates(reusedNeeds, 'pull_request')).not.toThrow();

            // PR WASM cache hit bypasses build_wasm cleanly even when windows_atomic_pdf_replacement is selected.
            const wasmCacheHitNeeds = makeNeeds([OPTIMIZE_PREVIEW], 'pull_request', { wasmCacheHit: true });
            expect(JSON.parse(wasmCacheHitNeeds.changed_areas.outputs.selected!)).not.toContain('build_wasm');
            expect(() => requireWorkflowGates(wasmCacheHitNeeds, 'pull_request')).not.toThrow();
            expect(() => requireWorkflowGates(wasmCacheHitNeeds, 'push')).toThrow('Incomplete changed-area job selection');
            const electronWasmCacheHitNeeds = makeNeeds(['electron/main.ts'], 'pull_request', { wasmCacheHit: true });
            expect(JSON.parse(electronWasmCacheHitNeeds.changed_areas.outputs.selected!)).toContain('windows_atomic_pdf_replacement');
            expect(JSON.parse(electronWasmCacheHitNeeds.changed_areas.outputs.selected!)).not.toContain('build_wasm');
            expect(() => requireWorkflowGates(electronWasmCacheHitNeeds, 'pull_request')).not.toThrow();

            // Fail closed on push event, missing commit, wasmAttempt > attempt, or missing strict_build dependency.
            expect(() => requireWorkflowGates(reusedNeeds, 'push')).toThrow('Incomplete changed-area job selection');
            const partialReuse = structuredClone(reusedNeeds);
            partialReuse.changed_areas.outputs.reused_baseline_commit = '';
            expect(() => requireWorkflowGates(partialReuse, 'pull_request')).toThrow('Incomplete changed-area job selection');
            const invalidWasmAttempt = structuredClone(reusedNeeds);
            invalidWasmAttempt.changed_areas.outputs.reused_baseline_wasm_attempt = '3';
            expect(() => requireWorkflowGates(invalidWasmAttempt, 'pull_request')).toThrow('Incomplete changed-area job selection');
            const missingStrictBuild = structuredClone(reusedNeeds);
            missingStrictBuild.changed_areas.outputs.selected = JSON.stringify(['publication_policy', 'electron_e2e']);
            missingStrictBuild.strict_build = { result: 'skipped' };
            expect(() => requireWorkflowGates(missingStrictBuild, 'pull_request')).toThrow('Incomplete changed-area job selection');
        });

        it('rejects a skipped catastrophe job removed from the required selection', () => {
            const needs = makeNeeds(['native/Cargo.toml']);
            const selected = JSON.parse(needs.changed_areas.outputs.selected!) as string[];
            needs.changed_areas.outputs.selected = JSON.stringify(selected.filter((job) => job !== 'scan_cleanup_catastrophe'));
            needs.scan_cleanup_catastrophe = { result: 'skipped' };
            expect(() => requireWorkflowGates(needs, 'pull_request')).toThrow('Incomplete changed-area job selection');
        });

        it('rejects non-skip failures even for an unselected job', () => {
            const needs = makeNeeds([OPTIMIZE_PREVIEW]);
            needs.windows_atomic_pdf_replacement = { result: 'failure' };
            expect(() => requireWorkflowGates(needs, 'pull_request')).toThrow('windows_atomic_pdf_replacement: failure');
        });

        it.each([
            { key: 'selected', value: undefined },
            { key: 'selected', value: '[' },
            { key: 'selected', value: '{}' },
            { key: 'selected', value: '[]' },
            { key: 'selected', value: JSON.stringify([...BROWSER_AND_ELECTRON_JOBS, 'unknown_job']) },
            { key: 'selected', value: JSON.stringify(BROWSER_AND_ELECTRON_JOBS.filter((job) => job !== 'strict_build')) },
            { key: 'lanes', value: '[]' },
            { key: 'lanes', value: '["e2e-missing"]' },
            { key: 'lanes', value: '["e2e-save","e2e-save"]' },
            { key: 'lanes', value: '[{"lane":"e2e-drawing","shard":1}]' },
            { key: 'lanes', value: '[{"lane":"e2e-drawing","shard":1},{"lane":"e2e-drawing","shard":1}]' },
            { key: 'lanes', value: '[{"lane":"e2e-save","shard":0}]' },
            { key: 'lanes', value: '[{"lane":"e2e-save","shard":1}]' },
            { key: 'lanes', value: '[{"lane":"e2e-save","shard":2}]' },
            { key: 'lanes', value: '[{"lane":"e2e-scan-cleanup","shard":1}]' },
            { key: 'lanes', value: '[{"lane":"e2e-smoke","shard":2}]' },
            { key: 'browser_specs', value: undefined },
            { key: 'browser_specs', value: '[]' },
            { key: 'browser_specs', value: '["tests/integration/browser/missing.test.ts"]' },
            { key: 'browser_shards', value: '[]' },
            { key: 'browser_shards', value: '[1,2,3,4]' },
            { key: 'browser_esbuild_shards', value: undefined },
            { key: 'browser_nuxt_shards', value: undefined },
            { key: 'browser_nuxt_shards', value: '[]' },
            { key: 'wasm_cache_hit', value: 'maybe' },
            { key: 'unit_app_shards', value: '[]' },
            { key: 'unit_app_shards', value: '[{"shard":1,"projects":["unit-core","unit-app","unit-policy"]}]' },
            { key: 'unit_app_shards', value: '[{"shard":2,"projects":["unit-app"]}]' },
            { key: 'unit_app_shards', value: '[{"shard":1,"projects":["unit-app"]},{"shard":2,"projects":["unit-app"]}]' },
            {
                key: 'unit_app_shards',
                value: '[{"shard":1,"projects":["unit-core","unit-app","unit-policy"]},{"shard":1,"projects":["unit-core","unit-app","unit-policy"]}]',
            },
        ])('rejects invalid workflow output $key=$value', ({ key, value }) => {
            const needs = makeNeeds([OPTIMIZE_PREVIEW]);
            needs.changed_areas.outputs[key] = value;
            expect(() => requireWorkflowGates(needs, 'pull_request')).toThrow();
        });

        it('rejects a non-empty unit_app_shards matrix when unit_app is unselected', () => {
            const docsNeeds = makeNeeds(['README.md']);
            docsNeeds.changed_areas.outputs.unit_app_shards = JSON.stringify(expandUnitAppShardMatrix(true));
            expect(() => requireWorkflowGates(docsNeeds, 'pull_request')).toThrow('Invalid unit_app selection matrix');
        });

        it('passes the presentation selection from GITHUB_OUTPUT to the aggregate', () => {
            const root = mkdtempSync(join(tmpdir(), 'evb-changed-areas-output-'));
            try {
                const outputFile = join(root, 'github-output');
                const classified = spawnSync(process.execPath, [classifierPath, '--event=pull_request', `--file=${OPTIMIZE_PREVIEW}`], {
                    encoding: 'utf8',
                    env: { ...process.env, GITHUB_OUTPUT: outputFile, PR_LABELS_JSON: JSON.stringify([FULL_CI_LABEL]) },
                });
                expect(classified.status, classified.stderr).toBe(0);
                expect(JSON.parse(classified.stdout)).toMatchObject({
                    selected: BROWSER_AND_ELECTRON_JOBS,
                    lanes: ['e2e-save'],
                    browser_specs: [OPTIMIZE_BROWSER_SPEC],
                });
                const needs = makeNeeds([OPTIMIZE_PREVIEW]);
                Object.assign(
                    needs.changed_areas.outputs,
                    Object.fromEntries(
                        readFileSync(outputFile, 'utf8')
                            .trim()
                            .split('\n')
                            .map((output) => output.split('=')),
                    ),
                );
                const result = runGateCli(needs);
                expect(result.status, result.stderr).toBe(0);
                needs.browser_integration = { result: 'failure' };
                const failed = runGateCli(needs);
                expect(failed.status).toBe(1);
                expect(failed.stderr).toContain('browser_integration: failure');
            } finally {
                removeTemporaryDirectorySync(root);
            }
        });
    });

    it.concurrent('keeps test deletions in the Git diff and writes only runnable changed tests to GITHUB_OUTPUT', async () => {
        const root = await createTempRepositoryAsync();
        const removedElectronTest = 'tests/e2e/electron/smoke/removed.e2e.test.ts';
        const removedBrowserTest = 'tests/integration/browser/removed.test.ts';
        const outputFile = join(root, 'github-output');
        try {
            for (const file of [removedElectronTest, removedBrowserTest, BROWSER_TEST]) {
                const filePath = join(root, file);
                mkdirSync(resolve(filePath, '..'), { recursive: true });
                writeFileSync(filePath, 'export {};\n');
            }
            const base = await commitAllAsync(root, 'add real-app tests');
            rmSync(join(root, removedElectronTest));
            rmSync(join(root, removedBrowserTest));
            writeFileSync(join(root, ELECTRON_TEST), 'export {};\n');
            writeFileSync(join(root, BROWSER_TEST), 'export const updated = true;\n');
            const head = await commitAllAsync(root, 'change real-app tests');

            const classification = await runClassifierForRangeAsync(root, base, head, {
                event: 'pull_request',
                outputFile,
                labels: [FULL_CI_LABEL],
            });

            expect(classification.files).toEqual(expect.arrayContaining([removedElectronTest, removedBrowserTest]));
            const expectedSplitBrowser = expandSplitBrowserIntegrationShards(ALL_BROWSER_SPECS);
            expect(readFileSync(outputFile, 'utf8').trim().split('\n')).toEqual([
                `selected=${JSON.stringify(BROWSER_AND_ELECTRON_JOBS.filter((job) => job !== 'android_build'))}`,
                'docs_only=false',
                'desktop_only=false',
                `desktop_focus=${JSON.stringify(lanesTable.CI_POLICY_MODE === 'desktop-focus')}`,
                'complete_set=true',
                'wasm_cache_hit=false',
                `lanes=${JSON.stringify(expandElectronE2ELaneMatrix(['e2e-smoke']))}`,
                'selected_lanes=["e2e-smoke"]',
                `browser_specs=${JSON.stringify(ALL_BROWSER_SPECS)}`,
                'browser_shards=[1,2,3,4]',
                `browser_esbuild_shards=${JSON.stringify(expectedSplitBrowser.esbuild)}`,
                `browser_nuxt_shards=${JSON.stringify(expectedSplitBrowser.nuxt)}`,
                'packaging_scripts=false',
                'packaged_smoke=false',
                'rust_crates=[]',
                'rust_shards=[]',
                'rust_catastrophe=true',
                'desktop_crates=[]',
                'desktop_matrix=[]',
                `unit_app_shards=${JSON.stringify(expandUnitAppShardMatrix(true))}`,
                'reused_baseline_run_id=',
                'reused_baseline_attempt=',
                'reused_baseline_wasm_attempt=',
                'reused_baseline_commit=',
            ]);
        } finally {
            await removeTemporaryDirectory(root);
        }
    });

    it.concurrent('includes staged, unstaged, and untracked paths for agent-run gates', async () => {
        const root = await createTempRepositoryAsync();
        try {
            const trackedPath = join(root, 'app/modules/scan-cleanup/tracked.ts');
            mkdirSync(resolve(trackedPath, '..'), { recursive: true });
            writeFileSync(trackedPath, 'export const tracked = 1;\n', 'utf8');
            const base = await commitAllAsync(root, 'add tracked scan-cleanup source');

            writeFileSync(trackedPath, 'export const tracked = 2;\n', 'utf8');
            const stagedPath = join(root, 'native/scan-cleanup/staged.rs');
            mkdirSync(resolve(stagedPath, '..'), { recursive: true });
            writeFileSync(stagedPath, 'pub const STAGED: bool = true;\n', 'utf8');
            await runGitAsync(root, ['add', 'native/scan-cleanup/staged.rs']);
            const stagedThenDeletedPath = join(root, 'app/modules/scan-cleanup/staged-then-deleted.ts');
            writeFileSync(stagedThenDeletedPath, 'export const stagedThenDeleted = true;\n', 'utf8');
            await runGitAsync(root, ['add', 'app/modules/scan-cleanup/staged-then-deleted.ts']);
            unlinkSync(stagedThenDeletedPath);
            const untrackedPath = join(root, 'packages/scan-cleanup/core/untracked.ts');
            mkdirSync(resolve(untrackedPath, '..'), { recursive: true });
            writeFileSync(untrackedPath, 'export const untracked = true;\n', 'utf8');

            const classification = await runClassifierForRangeAsync(root, base, base, { includeWorktree: true });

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
        } finally {
            await removeTemporaryDirectory(root);
        }
    });

    describe('push-diff-base.sh', () => {
        it.concurrent('returns unavailable-push-base for new refs even when HEAD has a parent', async () => {
            const root = await createTempRepositoryAsync();
            try {
                const source = join(root, 'app/app.vue');
                mkdirSync(resolve(source, '..'), { recursive: true });
                writeFileSync(source, '<template>1</template>\n', 'utf8');
                const first = await commitAllAsync(root, 'first root commit');
                writeFileSync(source, '<template>2</template>\n', 'utf8');
                const second = await commitAllAsync(root, 'second commit');

                await Promise.all(
                    (
                        [
                            ['0000000000000000000000000000000000000000', first],
                            ['0000000000000000000000000000000000000000', second],
                            ['', second],
                        ] as const
                    ).map(async ([before, head]) => {
                        const base = await runPushDiffBase(root, before ?? '', head ?? '');
                        expect(base).toBe('unavailable-push-base');
                        expect((await runClassifierForRangeAsync(root, base, head ?? '', { event: 'push' })).files).toBeNull();
                    }),
                );
            } finally {
                await removeTemporaryDirectory(root);
            }
        });

        it.skipIf(process.platform === 'win32')('diffs from the newest ancestor whose own push run is green', () => {
            const root = createTempRepository();
            const fakeBin = join(root, '.fake-bin');
            try {
                const commits = [1, 2, 3, 4].map((value) => {
                    writeFileSync(join(root, 'file.txt'), `${value}\n`, 'utf8');
                    return commitAll(root, `commit ${value}`);
                });
                const [oldGreen, green, red, head] = commits as [string, string, string, string];
                mkdirSync(fakeBin);
                const runBase = (ghScript: string, before = red, pushed = head) => {
                    writeFileSync(join(fakeBin, 'gh'), `#!/usr/bin/env bash\n${ghScript}\n`, 'utf8');
                    chmodSync(join(fakeBin, 'gh'), 0o755);
                    const result = spawnSync('bash', [pushDiffBasePath, before, pushed, 'ci.yml'], {
                        cwd: root,
                        encoding: 'utf8',
                        env: {
                            ...process.env,
                            GITHUB_REPOSITORY: 'evb0110/evb-viewer',
                            GITHUB_REF_NAME: 'main',
                            PATH: `${fakeBin}:${process.env.PATH ?? ''}`,
                        },
                    });
                    expect(result.status, result.stderr).toBe(0);
                    return result.stdout.trim();
                };
                // The run of `red` failed or was replaced in the queue, so this run has to cover its changes too.
                expect(runBase(`[[ "$*" == *"event=push"* ]] && printf '%s\\n' ${oldGreen} ${green}`)).toBe(green);
                expect(runBase(`echo ${'f'.repeat(40)}`)).toBe('unavailable-push-base');
                expect(runBase('exit 1')).toBe('unavailable-push-base');
                // Many merges can land between two green runs. Losing the green one sends the
                // publication policy through all published history, which can never pass.
                const later = Array.from({ length: 40 }, (_, index) => {
                    writeFileSync(join(root, 'file.txt'), `later ${index}\n`, 'utf8');
                    return commitAll(root, `later commit ${index}`);
                });
                expect(runBase(`printf '%s\\n' ${oldGreen} ${green}`, later.at(-2), later.at(-1))).toBe(green);
            } finally {
                removeTemporaryDirectorySync(root);
            }
        });
    });

    describe('selectLocalPrelandChecks (--local-preland)', () => {
        it.each([
            'app/modules/workspace-shell/components/AppShellRoot.css',
            'app/modules/workspace-shell/menu/registerTabsMenuBindings.ts',
            'app/components/settings/SettingsContent.vue',
            'app/platform/browser/nativeWasmTool.ts',
        ])('keeps shared app, workspace, and browser platform changes broad for %s', (file) => {
            expect(selectLocalPrelandChecks([file])).toMatchObject({
                browser_specs: ALL_BROWSER_SPECS,
                electron_lanes: ALL_LANES,
                needs_desktop_build: true,
                recommend_linux_host: true,
            });
        });

        it.each([
            { file: 'electron/features/documents/main/pdfOptimization.ts', expectedLanes: ALL_LANES },
            { file: 'electron/features/djvu/main/djvuConversion.ts', expectedLanes: ['e2e-documents', 'e2e-smoke'] },
        ])('scopes desktop-only electron changes out of browser_integration for $file', ({ file, expectedLanes }) => {
            expect(selectLocalPrelandChecks([file])).toMatchObject({
                browser_specs: [],
                electron_lanes: expectedLanes,
                needs_desktop_build: true,
                recommend_linux_host: true,
            });
        });

        it('maps every tracked tests/unit test file to its owning Vitest project or command from vitest.shared.config.ts', () => {
            const unitProjectConfigs = vitestProjects
                .filter(
                    (project) =>
                        typeof project.test?.name === 'string' &&
                        (project.test.name.startsWith('unit-') || project.test.name === 'electron-bundle-static-integrity'),
                )
                .map((project) => ({
                    name: project.test!.name as string,
                    include: (project.test!.include ?? []) as string[],
                    // CI runs the staged WASM tests in their own job, so its other
                    // unit jobs load a config that leaves them out.
                    exclude: (('exclude' in project.test! ? (project.test!.exclude ?? []) : []) as string[]).filter(
                        (file) => !STAGED_WASM_TESTS.includes(file),
                    ),
                }));
            const trackedUnitTests = runGit(process.cwd(), ['ls-files', 'tests/unit'])
                .split('\n')
                .filter((file) => file.endsWith('.test.ts'));
            expect(trackedUnitTests.length).toBeGreaterThan(0);
            for (const testFile of trackedUnitTests) {
                const owners = unitProjectConfigs
                    .filter(
                        ({ include, exclude }) =>
                            include.some((pattern) => matchesChangedAreaPattern(testFile, pattern)) &&
                            !exclude.some((pattern) => matchesChangedAreaPattern(testFile, pattern)),
                    )
                    .map(({ name }) => name);
                expect(owners.length, `${testFile} should match a Vitest project`).toBeGreaterThan(0);
                const plan = selectLocalPrelandChecks([testFile], { lanes: REQUIRED_LANES });
                for (const owner of owners) {
                    if (owner === 'electron-bundle-static-integrity') {
                        expect(plan.commands, `${testFile} must run ${owner}`).toContain('pnpm run test:electron-bundle-static-integrity');
                    } else {
                        expect(plan.unit_projects, `${testFile} is owned by ${owner} in vitest.shared.config.ts`).toContain(owner);
                    }
                }
            }
        });

        it('runs local preland commands sequentially and stops on the first failure', () => {
            const executed: string[] = [];
            const out: string[] = [];
            const err: string[] = [];
            const plan = selectLocalPrelandChecks(['oxlint-plugin-invariants.mjs']);
            expect(plan.commands.length).toBeGreaterThanOrEqual(2);

            const pass = runLocalPrelandPlan(plan, {
                runCommand: (command) => {
                    executed.push(command);
                    return 0;
                },
                stdout: (chunk) => out.push(chunk),
                stderr: (chunk) => err.push(chunk),
            });
            expect(pass).toEqual({ ok: true, exitCode: 0, completed: plan.commands, failedCommand: null });
            expect(executed).toEqual(plan.commands);
            expect(err).toEqual([]);

            executed.length = 0;
            const fail = runLocalPrelandPlan(plan, {
                runCommand: (command) => {
                    executed.push(command);
                    return executed.length === 1 ? 2 : 0;
                },
                stdout: (chunk) => out.push(chunk),
                stderr: (chunk) => err.push(chunk),
            });
            expect(fail).toEqual({ ok: false, exitCode: 2, completed: [], failedCommand: plan.commands[0] });
            expect(executed).toEqual([plan.commands[0]]);
            expect(err.join('')).toContain(plan.commands[0]!);

            const empty = runLocalPrelandPlan(
                { ...plan, commands: [] },
                {
                    runCommand: () => {
                        throw new Error('should not run');
                    },
                    stdout: (chunk) => out.push(chunk),
                },
            );
            expect(empty).toEqual({ ok: true, exitCode: 0, completed: [], failedCommand: null });
        });

        it('runs all browser specs for the shared browser runner', () => {
            expect(selectLocalPrelandChecks(['scripts/run-browser-integration.mjs'])).toMatchObject({
                unit_projects: ['unit-scripts'],
                browser_specs: ALL_BROWSER_SPECS,
                electron_lanes: [],
                recommend_linux_host: true,
            });
        });

        it('reports the separate macOS print projects for their nightly witnesses', () => {
            const visible = 'tests/e2e/electron/nightly/visible-window/macOsPrintAcceptance.e2e.test.ts';
            const exact = 'tests/e2e/electron/nightly/exact-pdf/macOsPrintAcceptance.e2e.test.ts';
            expect(selectLocalPrelandChecks([visible, exact]).required_host_gates).toEqual([
                { host: 'macos', gates: ['e2e-visible-window', 'e2e-exact-pdf'] },
            ]);
        });

        it('emits the shared presentation selection from the local CLI', () => {
            const parsed = runLocalClassifier([`--file=${OPTIMIZE_PREVIEW}`]);
            expect(parsed.unit_projects).toEqual(['unit-app']);
            expect(parsed.electron_lanes).toEqual(['e2e-save']);
            expect(parsed.browser_specs).toEqual([OPTIMIZE_BROWSER_SPEC]);
            expect(parsed.fallback_reasons).toEqual([]);
            expect(parsed.commands).toEqual(
                expect.arrayContaining([
                    'pnpm run lint && pnpm run typecheck',
                    'pnpm run build:fixture-codec',
                    'bash scripts/test-electron-e2e-headless.sh --no-build e2e-save',
                ]),
            );
        });

        it('builds fixture-codec before dependent unit and browser suites in local preland plans', () => {
            const tiffPlan = selectLocalPrelandChecks(['tests/unit/contracts/tiffEncoding.test.ts']);
            const buildIndex = tiffPlan.commands.indexOf('pnpm run build:fixture-codec');
            const unitIndex = tiffPlan.commands.findIndex((cmd) => cmd.includes('--project unit-core'));
            expect(buildIndex).toBeGreaterThan(-1);
            expect(unitIndex).toBeGreaterThan(buildIndex);

            const browserPlan = selectLocalPrelandChecks(['tests/integration/browser/browserDjvuPngExportAcceptance.test.ts']);
            const browserBuildIndex = browserPlan.commands.indexOf('pnpm run build:fixture-codec');
            const browserRunIndex = browserPlan.commands.findIndex((cmd) =>
                cmd.includes('tests/integration/browser/browserDjvuPngExportAcceptance.test.ts'),
            );
            expect(browserBuildIndex).toBeGreaterThan(-1);
            expect(browserRunIndex).toBeGreaterThan(browserBuildIndex);
        });

        it('records fallback_reasons when broad patterns or unknown paths widen selection', () => {
            const appCss = selectLocalPrelandChecks(['app/assets/css/toolbar-menu.css']);
            expect(appCss.fallback_reasons).toEqual([
                { file: 'app/assets/css/toolbar-menu.css', pattern: 'APP_PATTERNS', selected: 'all_real_app_tests' },
            ]);

            const unknown = selectLocalPrelandChecks(['unknown-folder/new-file.txt']);
            expect(unknown.fallback_reasons).toEqual([
                { file: 'unknown-folder/new-file.txt', pattern: 'unmatched_path', selected: 'all_gated_jobs' },
            ]);

            const docs = selectLocalPrelandChecks(['README.md']);
            expect(docs.fallback_reasons).toEqual([]);
        });

        it('keeps dev, transfer, verify, and worktree tooling scripts scoped to BASE_JOBS without triggering Rust or Android', () => {
            for (const file of [
                'scripts/wasm-transfer.mjs',
                'scripts/run-wasm-transfer.mjs',
                'scripts/verify.mjs',
                'scripts/share-worktree-files.mjs',
                'scripts/worktree-ready.mjs',
                'scripts/run-nuxt-typecheck.mjs',
                'scripts/test-rust.mjs',
                'scripts/visual-review/run.mjs',
            ]) {
                const selection = classifyChangedFiles([file], { event: 'pull_request' });
                expect(selection.selected, file).toEqual(BASE_JOBS);
                expect(selection.fallback_reasons, file).toEqual([]);
                const local = selectLocalPrelandChecks([file]);
                expect(local.needs_rust, file).toBe(false);
                expect(local.electron_lanes, file).toEqual([]);
                expect(local.browser_specs, file).toEqual([]);
            }
        });

        it('reports selected hosted jobs, Android lanes, and Windows packaging needs for fleet-preland --prepush', () => {
            const androidPlan = selectLocalPrelandChecks(['android/app/build.gradle']);
            expect(androidPlan).toMatchObject({
                needs_android_build: true,
                needs_android_e2e: true,
                needs_windows_gate: false,
                needs_windows_packaging: false,
            });
            expect(androidPlan.selected_ci_jobs).toEqual(expect.arrayContaining(['android_build', 'android_e2e']));

            const windowsPackagingPlan = selectLocalPrelandChecks(['electron-builder.yml']);
            expect(windowsPackagingPlan).toMatchObject({
                needs_android_build: false,
                needs_windows_gate: true,
                needs_windows_packaging: true,
                packaged_smoke: true,
            });
            expect(windowsPackagingPlan.selected_ci_jobs).toEqual(
                expect.arrayContaining(['strict_build', 'native_pdf_integration', 'windows_atomic_pdf_replacement']),
            );

            const docsPlan = selectLocalPrelandChecks(['README.md']);
            expect(docsPlan).toMatchObject({
                needs_android_build: false,
                needs_android_e2e: false,
                needs_windows_gate: false,
                needs_windows_packaging: false,
                selected_ci_jobs: ['publication_policy', 'lint'],
            });
        });

        it('keeps unrelated native changes scoped to Rust and policy until merge', () => {
            const prFocus = { event: 'pull_request', desktopFocus: true };
            const mainFocus = { event: 'push', ref: 'refs/heads/main', desktopFocus: true };

            for (const nativeFile of [
                'native/scan-job/src/lib.rs',
                'native/pdf-page-ops/src/incremental.rs',
                'native/rust-toolchain.toml',
            ]) {
                const prResult = classifyChangedFiles([nativeFile], prFocus);
                expect(prResult.desktopFocus, nativeFile).toBe(true);
                expect(prResult.selected, nativeFile).toContain('publication_policy');
                expect(prResult.selected, nativeFile).toContain('rust');
                for (const skipped of [
                    'lint',
                    'typecheck',
                    'unit_app',
                    'unit',
                    'build_wasm',
                    'strict_build',
                    'electron_e2e',
                    'browser_integration',
                    'native_pdf_integration',
                    'windows_atomic_pdf_replacement',
                    'scan_cleanup_oracles',
                    'android_build',
                    'android_e2e',
                    'landing',
                ]) {
                    expect(prResult.selected, `${nativeFile} should skip ${skipped}`).not.toContain(skipped);
                }

                const mainResult = classifyChangedFiles([nativeFile], mainFocus);
                expect(mainResult.complete_set, nativeFile).toBe(false);
                expect(mainResult.selected, nativeFile).toEqual(
                    expect.arrayContaining(['publication_policy', 'rust', 'scan_cleanup_catastrophe', 'desktop_native']),
                );
                for (const dailyOnly of ['strict_build', 'electron_e2e', 'browser_integration', 'android_build', 'android_e2e']) {
                    expect(mainResult.selected, `${nativeFile} on main should defer ${dailyOnly}`).not.toContain(dailyOnly);
                }
            }

            const combinedPr = classifyChangedFiles(['desktop/src/viewer.rs', 'native/pdf-page-ops/src/incremental.rs'], prFocus);
            expect(combinedPr.selected).toEqual(['publication_policy', 'rust', 'desktop_native']);

            // Mixed native/** + touched TS script runs lint/typecheck/unit + rust without dragging in Android/web/Electron.
            const mixedNativeTs = classifyChangedFiles(['native/scan-job/src/lib.rs', 'scripts/verify.mjs'], prFocus);
            expect(mixedNativeTs.selected).toEqual(
                expect.arrayContaining(['publication_policy', 'lint', 'typecheck', 'unit_app', 'unit', 'rust']),
            );
            expect(mixedNativeTs.selected).not.toContain('electron_e2e');
            expect(mixedNativeTs.selected).not.toContain('browser_integration');
            expect(mixedNativeTs.selected).not.toContain('scan_cleanup_oracles');
            expect(mixedNativeTs.selected).not.toContain('android_build');

            // Android, web/renderer, and Electron are deferred off main pushes to daily schedule and Stable candidates.
            for (const file of [
                'android/app/build.gradle',
                '.github/actions/setup-android/action.yml',
                'app/app.vue',
                'electron/main.ts',
            ]) {
                const { selected, complete_set } = classifyChangedFiles([file], mainFocus);
                expect(complete_set, file).toBe(false);
                expect(selected, file).not.toContain('strict_build');
                expect(selected, file).not.toContain('electron_e2e');
                expect(selected, file).not.toContain('android_build');
                expect(selected, file).not.toContain('browser_integration');
            }

            // Release/cache workflows and release actions stay on unit/lint baseline without triggering Android.
            for (const scopedWorkflow of [
                '.github/workflows/release.yml',
                '.github/workflows/cut-release.yml',
                '.github/workflows/store-appx.yml',
                '.github/workflows/warm-ci-caches.yml',
                '.github/actions/setup-release-env/action.yml',
                '.github/actions/setup-cargo-deny/action.yml',
            ]) {
                const res = classifyChangedFiles([scopedWorkflow], prFocus);
                expect(res.selected, scopedWorkflow).toEqual(BASE_JOBS);
                expect(res.selected, scopedWorkflow).not.toContain('android_build');
            }

            // Flipping DESKTOP_FOCUS off restores full cross-product gating for native/** immediately.
            const restored = classifyChangedFiles(['native/evb-engine/src/main.rs'], { event: 'pull_request', desktopFocus: false });
            expect(restored.selected).toEqual(expect.arrayContaining(['rust', 'strict_build', 'electron_e2e', 'browser_integration']));

            // Scheduled and manually dispatched runs ALWAYS ignore DESKTOP_FOCUS and select ALL_GATED_JOBS.
            for (const fullEvent of ['schedule', 'workflow_dispatch'] as const) {
                const full = classifyChangedFiles(null, { event: fullEvent, desktopFocus: true });
                expect(full.desktopFocus).toBeUndefined();
                expect(full.selected).toEqual([...ALL_GATED_JOBS]);
                expect(full.complete_set).toBe(true);
            }

            // requireWorkflowGates accepts native-only DESKTOP_FOCUS and rejects DESKTOP_FOCUS on schedule.
            const nativeFocusPr = classifyChangedFiles(['native/pdf-page-ops/src/incremental.rs'], prFocus);
            const focusOutputs = {
                selected: JSON.stringify(nativeFocusPr.selected),
                complete_set: 'false',
                docs_only: 'false',
                desktop_only: 'false',
                desktop_focus: 'true',
                lanes: '[]',
                browser_specs: '[]',
                browser_esbuild_shards: '[]',
                browser_nuxt_shards: '[]',
                rust_crates: JSON.stringify(nativeFocusPr.rust_crates),
                rust_shards: JSON.stringify(nativeFocusPr.rust_shards),
                rust_catastrophe: String(nativeFocusPr.rust_catastrophe),
                desktop_crates: '[]',
                desktop_matrix: '[]',
                wasm_cache_hit: 'false',
                native_cache_hit: 'false',
                packaging_scripts: 'false',
            };
            const skippedNeeds = Object.fromEntries(
                [
                    'build_wasm',
                    'build_native_linux',
                    'packaging_scripts',
                    'lint',
                    'typecheck',
                    'unit_app',
                    'unit',
                    'unit_wasm',
                    'desktop_native',
                    'desktop_native_parts',
                    'desktop_native_linux_build',
                    'desktop_native_linux_tests',
                    'desktop_native_linux_roundtrip',
                    'desktop_native_windows_exe',
                    'desktop_engine_tests',
                    'desktop_engine_tests_windows',
                    'scan_cleanup_catastrophe',
                    'strict_build',
                    'native_pdf_integration',
                    'windows_atomic_pdf_replacement',
                    'browser_integration_esbuild',
                    'browser_integration',
                    'scan_cleanup_oracles',
                    'landing',
                    'electron_e2e',
                    'android_build',
                    'android_e2e',
                ].map((job) => [job, { result: 'skipped' }]),
            );
            expect(() =>
                requireWorkflowGates(
                    {
                        ...skippedNeeds,
                        changed_areas: { result: 'success', outputs: focusOutputs },
                        publication_policy: { result: 'success' },
                        rust: { result: 'success' },
                    },
                    'pull_request',
                ),
            ).not.toThrow();
            expect(() =>
                requireWorkflowGates(
                    {
                        ...skippedNeeds,
                        changed_areas: { result: 'success', outputs: focusOutputs },
                        publication_policy: { result: 'skipped' },
                        rust: { result: 'success' },
                    },
                    'schedule',
                ),
            ).toThrow(/Incomplete changed-area job selection/u);

            // Declarative lane table in scripts/ci/lanes.ts is the single policy switch (no duplicated env var in ci.yml).
            expect(lanesTable.CI_POLICY_MODE).toBe('desktop-focus');
            const ciWorkflow = parseYaml(readFileSync(resolve(process.cwd(), '.github/workflows/ci.yml'), 'utf8')) as {
                on: { schedule?: Array<{ cron: string }> };
                env: Record<string, string>;
                jobs: Record<
                    string,
                    {
                        if?: string;
                        needs?: string | string[];
                        outputs?: Record<string, string>;
                        permissions?: Record<string, string>;
                        steps: Array<{ name?: string; run?: string; env?: Record<string, string> }>;
                    }
                >;
            };
            expect(ciWorkflow.env.DESKTOP_FOCUS).toBeUndefined();
            expect(ciWorkflow.on.schedule?.length ?? 0).toBeGreaterThanOrEqual(1);
            expect(ciWorkflow.jobs.changed_areas?.outputs?.desktop_focus).toBe('${{ steps.classify.outputs.desktop_focus }}');
            expect(ciWorkflow.jobs.notify_scheduled_failure?.if).toContain("github.event_name == 'schedule'");
            expect(ciWorkflow.jobs.notify_scheduled_failure?.permissions?.issues).toBe('write');
            const syncStep = ciWorkflow.jobs.notify_scheduled_failure?.steps.find(
                (step) => step.name === 'Sync daily full-CI status issue',
            );
            expect(syncStep?.run).toContain('gh issue close');
            expect(syncStep?.run).toContain('gh issue create');
        });

        it('detects whether evb-desktop has non-Linux integration tests and switches back automatically', () => {
            // Current repository: desktop/tests/draw_svg.rs starts the app's drawing process on every system.
            const realDesktopDir = resolve(process.cwd(), 'desktop');
            expect(needsDesktopIntegrationTestsForOs(realDesktopDir, 'Linux')).toBe(true);
            expect(needsDesktopIntegrationTestsForOs(realDesktopDir, 'macOS')).toBe(true);
            expect(needsDesktopIntegrationTestsForOs(realDesktopDir, 'Windows')).toBe(true);

            const tmpDesktop = mkdtempSync(join(tmpdir(), 'evb-desktop-tests-'));
            try {
                mkdirSync(join(tmpDesktop, 'tests'), { recursive: true });
                writeFileSync(join(tmpDesktop, 'Cargo.toml'), '[package]\nname = "evb-desktop"\n');
                writeFileSync(
                    join(tmpDesktop, 'tests', 'startup.rs'),
                    '//! Doc comment\n/* nested /* block */ comment */\n#![allow(dead_code)]\n#![cfg(target_os = "linux")]\n#[test]\nfn ok() {}\n',
                );
                expect(needsDesktopIntegrationTestsForOs(tmpDesktop, 'Linux')).toBe(true);
                expect(needsDesktopIntegrationTestsForOs(tmpDesktop, 'macOS')).toBe(false);
                expect(needsDesktopIntegrationTestsForOs(tmpDesktop, 'Windows')).toBe(false);

                // Adding any non-Linux top-level integration test automatically re-enables full tests.
                const crossPlatformTest = join(tmpDesktop, 'tests', 'pilot_edit.rs');
                writeFileSync(crossPlatformTest, '#[test]\nfn runs_everywhere() {}\n');
                expect(needsDesktopIntegrationTestsForOs(tmpDesktop, 'macOS')).toBe(true);
                expect(needsDesktopIntegrationTestsForOs(tmpDesktop, 'Windows')).toBe(true);
                rmSync(crossPlatformTest);
                expect(needsDesktopIntegrationTestsForOs(tmpDesktop, 'Windows')).toBe(false);

                // Adding a subdirectory integration test (`tests/<name>/main.rs`) also re-enables full tests.
                mkdirSync(join(tmpDesktop, 'tests', 'roundtrip_suite'), { recursive: true });
                writeFileSync(join(tmpDesktop, 'tests', 'roundtrip_suite', 'main.rs'), '#[test]\nfn works() {}\n');
                expect(needsDesktopIntegrationTestsForOs(tmpDesktop, 'macOS')).toBe(true);
                expect(needsDesktopIntegrationTestsForOs(tmpDesktop, 'Windows')).toBe(true);
                rmSync(join(tmpDesktop, 'tests', 'roundtrip_suite'), { recursive: true, force: true });
                expect(needsDesktopIntegrationTestsForOs(tmpDesktop, 'macOS')).toBe(false);

                // Explicit [[test]] targets in Cargo.toml fail open.
                writeFileSync(
                    join(tmpDesktop, 'Cargo.toml'),
                    '[package]\nname = "evb-desktop"\n[[test]]\nname = "custom"\npath = "custom.rs"\n',
                );
                expect(needsDesktopIntegrationTestsForOs(tmpDesktop, 'macOS')).toBe(true);
                expect(needsDesktopIntegrationTestsForOs(tmpDesktop, 'Windows')).toBe(true);
            } finally {
                rmSync(tmpDesktop, { recursive: true, force: true });
            }
        });

        it('declares every job in ci.yml, platform-breakpoint.yml, and ci-nightly.yml in scripts/ci/lanes.ts without drift', () => {
            const parsedWorkflows = Object.fromEntries(
                (['ci.yml', 'platform-breakpoint.yml', 'ci-nightly.yml'] as const).map((workflowFile) => [
                    workflowFile,
                    parseYaml(readFileSync(resolve(process.cwd(), '.github/workflows', workflowFile), 'utf8')) as {
                        jobs: Record<string, { 'runs-on'?: string; env?: Record<string, string> }>;
                    },
                ]),
            );
            for (const workflowFile of ['ci.yml', 'platform-breakpoint.yml', 'ci-nightly.yml'] as const) {
                const actualJobIds = Object.keys(parsedWorkflows[workflowFile]!.jobs).sort();
                const declaredJobIds = lanesTable.listDeclaredWorkflowJobIds(workflowFile);
                expect(declaredJobIds, `scripts/ci/lanes.ts must match every job in ${workflowFile}`).toEqual(actualJobIds);
            }
            // Verify platform-breakpoint.yml runner OS / target agrees with scripts/ci/lanes.ts platform declarations.
            const bpJobs = parsedWorkflows['platform-breakpoint.yml']!.jobs;
            expect(bpJobs.macos_desktop_native?.['runs-on']).toBe('macos-15');
            expect(bpJobs.macos_desktop_native?.env?.TARGET).toBe('aarch64-apple-darwin');
            expect(bpJobs.windows_desktop_native?.['runs-on']).toBe('windows-2025');
            expect(bpJobs.windows_desktop_native?.env?.TARGET).toBe('x86_64-pc-windows-msvc');
            expect(bpJobs.windows_desktop_exe?.['runs-on']).toBe('windows-2025');
            expect(bpJobs.windows_desktop_exe?.env?.TARGET).toBe('x86_64-pc-windows-msvc');
            expect(bpJobs.linux_package_dry_run?.['runs-on']).toBe('ubuntu-22.04');
            expect(bpJobs.linux_package_dry_run?.env?.TARGET).toBe('x86_64-unknown-linux-gnu');

            // Verify plain Node ESM loads scripts/ci/lanes.ts and its consumers directly with zero loader flags.
            const plainNodeCheck = spawnSync(
                process.execPath,
                [
                    '--input-type=module',
                    '-e',
                    'await import("./scripts/ci/lanes.ts"); await import("./scripts/ci/classify-changed-areas.mjs"); await import("./scripts/release/wait-for-exact-sha-ci.mjs"); await import("./scripts/release/cut-next.mjs");',
                ],
                { cwd: process.cwd(), encoding: 'utf8' },
            );
            expect(plainNodeCheck.status, plainNodeCheck.stderr).toBe(0);

            // Closed list of pull-request-blocking lanes in ci.yml (every ci.yml lane
            // without afterMerge, excluding the schedule-only failure notifier).
            // One in, one out: this array may change, never grow.
            const prBlockingLanes = [
                'build_native_linux',
                'build_wasm',
                'changed_areas',
                'desktop_engine_tests',
                'desktop_native_linux_build',
                'desktop_native_linux_clippy',
                'desktop_native_linux_roundtrip',
                'desktop_native_linux_tests',
                'desktop_native_windows_check',
                'gates_ok',
                'landing',
                'lint',
                'native_pdf_integration',
                'packaging_scripts',
                'publication_policy',
                'rust',
                'scan_cleanup_catastrophe',
                'typecheck',
                'unit',
                'unit_app',
                'unit_wasm',
            ] as const;
            expect(
                lanesTable.CI_LANES.filter(
                    (lane) =>
                        lane.workflows.some((ref) => ref.file === 'ci.yml') &&
                        lane.id !== 'notify_scheduled_failure' &&
                        lane.afterMerge !== true,
                )
                    .map((lane) => lane.id)
                    .sort(),
            ).toEqual([...prBlockingLanes]);

            expect(lanesTable.selectBreakpointJobs('desktop-focus')).toEqual([
                'linux_package_dry_run',
                'macos_desktop_native',
                'windows_desktop_exe',
                'windows_desktop_native',
            ]);
            expect(lanesTable.selectBreakpointJobs('desktop-focus', 'mac')).toEqual(['macos_desktop_native']);
            expect(lanesTable.selectReleaseGateRequirements('stable', 'desktop-focus').requireFullCi).toBe(true);
            expect(lanesTable.selectReleaseGateRequirements('stable', 'full').requireFullCi).toBe(false);
            expect(lanesTable.selectReleaseGateRequirements('nightly-next', 'desktop-focus').requirePlatformBreakpoint).toBe(true);
        });

        it('summarizes the lanes that run now and those that run after the merge', () => {
            // Readable GitHub Step Summary lists running lanes and deferred tiers.
            const tmpDir = mkdtempSync(join(tmpdir(), 'evb-lane-summary-'));
            try {
                const summaryFile = join(tmpDir, 'summary.md');
                const ciRun = spawnSync(
                    process.execPath,
                    [classifierPath, '--event=pull_request', '--file=desktop/src/viewport/controls/view.rs'],
                    { encoding: 'utf8', env: { ...process.env, GITHUB_STEP_SUMMARY: summaryFile } },
                );
                expect(ciRun.status, ciRun.stderr).toBe(0);
                const ciSummary = readFileSync(summaryFile, 'utf8');
                expect(ciSummary).toContain('CI Lane Selection');
                expect(ciSummary).toContain('Running now');
                expect(ciSummary).toContain('Runs later');
                expect(ciSummary).toContain('desktop_native_linux_tests');
                expect(ciSummary).toContain('desktop_native_linux_clippy');
                expect(ciSummary).toContain('breakpoint');
                expect(ciSummary).toContain('daily');

                const bpSummaryFile = join(tmpDir, 'bp-summary.md');
                const bpRun = spawnSync(process.execPath, [lanesTablePath, '--select-breakpoint'], {
                    encoding: 'utf8',
                    env: { ...process.env, GITHUB_STEP_SUMMARY: bpSummaryFile },
                });
                expect(bpRun.status, bpRun.stderr).toBe(0);
                const bpSummary = readFileSync(bpSummaryFile, 'utf8');
                expect(bpSummary).toContain('Platform Breakpoint Lane Selection');
                expect(bpSummary).toContain('desktop_native_macos');
                expect(bpSummary).toContain('package_dry_run_windows');
            } finally {
                rmSync(tmpDir, { recursive: true, force: true });
            }
        });

        it('keeps sparse-checkout scripts to imports from scripts/ and the root files every checkout has', () => {
            const scriptsRoot = resolve(process.cwd(), 'scripts');
            const entrypoints = [
                classifierPath,
                resolve(process.cwd(), 'scripts/check-publication-policy.mjs'),
                resolve(process.cwd(), 'scripts/release/live-release-freeze.mjs'),
            ];
            const visited = new Set<string>();
            const queue = [...entrypoints];
            while (queue.length > 0) {
                const filePath = queue.shift()!;
                if (visited.has(filePath)) {
                    continue;
                }
                visited.add(filePath);
                const source = readFileSync(filePath, 'utf8');
                const specifiers = [...source.matchAll(/^\s*(?:import|export)\s+[\s\S]*?\s+from\s+['"]([^'"]+)['"]/gm)].map(
                    (match) => match[1] ?? '',
                );
                for (const specifier of specifiers) {
                    if (specifier.startsWith('node:')) {
                        continue;
                    }
                    const resolvedTarget = resolve(dirname(filePath), specifier);
                    // Git always checks out the files directly in the root, also in a sparse checkout.
                    expect(
                        resolvedTarget.startsWith(`${scriptsRoot}/`) || dirname(resolvedTarget) === process.cwd(),
                        `${filePath} must only statically import modules inside scripts/ or root files (found ${specifier})`,
                    ).toBe(true);
                    queue.push(resolvedTarget);
                }
            }
        });
    });
});
