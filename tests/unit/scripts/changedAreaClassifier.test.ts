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
import { execFile, execFileSync, spawnSync } from 'node:child_process';
import { afterAll, beforeAll, describe, expect, it } from 'vitest';
import { parse as parseYaml } from 'yaml';
import { vitestProjects } from '../../../vitest.shared.config';

const execFileAsync = promisify(execFile);

const classifierPath = resolve(process.cwd(), 'scripts/ci/classify-changed-areas.mjs');
const lanesTablePath = resolve(process.cwd(), 'scripts/ci/lanes.ts');
const yieldSupersededPath = resolve(process.cwd(), 'scripts/ci/yield-superseded-main.mjs');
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
    rust_proved_shards: string[];
    rust_shards: IRustShard[];
    rust_catastrophe: boolean;
    desktop_crates: string[];
    desktop_scope: 'none' | 'neutral' | 'full';
    desktop_windows_exe: boolean;
    selected: string[];
    verifiedTree: boolean;
    wasmCacheHit: boolean;
}

interface IProvedRust {
    catastrophe: boolean;
    rustShards: IRustShard[];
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
    clippy: boolean;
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
    classifyChangedFiles: (
        files: string[] | null,
        options?: {
            event?: string;
            ref?: string;
            desktopFocus?: boolean;
            fileExists?: (file: string) => boolean;
            readFile?: (file: string) => string | null;
            readFileDiff?: ((file: string) => string | null) | undefined;
            prBody?: string;
            prLabels?: readonly string[];
            lanes?: IElectronLane[];
            provedRust?: IProvedRust | null;
            readCargoWorkspace?: () => { name: string; manifest_path: string; dependencies: { path?: string | null }[] }[];
            reusedBaseline?: { runId: string; attempt: string; wasmAttempt: string; commit: string } | null;
            verifiedTree?: boolean;
            wasmCacheHit?: boolean;
        },
    ) => IChangedAreaSelection;
    expandBrowserIntegrationShardMatrix: (browserSpecs: readonly string[]) => number[];
    expandDesktopNativeMatrix: (desktopSelected: boolean, desktopScope: 'none' | 'neutral' | 'full') => IDesktopNativeMatrixEntry[];
    expandSplitBrowserIntegrationShards: (browserSpecs: readonly string[]) => {
        esbuild: IBrowserShardEntry[];
        nuxt: IBrowserShardEntry[];
    };
    expandRustShardMatrix: (rustSelected: boolean, rustCrates?: readonly string[]) => IRustShard[];
    expandUnitAppShardMatrix: (unitAppSelected: boolean) => IUnitAppShard[];
    matchesChangedAreaPattern: (filePath: string, pattern: string) => boolean;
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
        outputFile?: string;
        provedRustJson?: string;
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
    if (options.provedRustJson !== undefined) {
        arguments_.push(`--proved-rust=${options.provedRustJson}`);
    }
    const { stdout } = await execFileAsync(process.execPath, arguments_, {
        cwd: root,
        encoding: 'utf8',
        env: { ...process.env, GITHUB_OUTPUT: options.outputFile, GITHUB_REF: options.ref ?? '' },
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

function runClassifierForRange(
    root: string,
    base: string,
    head: string,
    options: {
        event?: string;
        includeWorktree?: boolean;
        outputFile?: string;
        provedRustJson?: string;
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
    if (options.provedRustJson !== undefined) {
        arguments_.push(`--proved-rust=${options.provedRustJson}`);
    }
    const result = spawnSync(process.execPath, arguments_, {
        cwd: root,
        encoding: 'utf8',
        env: { ...process.env, GITHUB_OUTPUT: options.outputFile, GITHUB_REF: options.ref ?? '' },
    });
    expect(result.status, result.stderr).toBe(0);
    return JSON.parse(result.stdout) as IChangedAreaSelection & { files: string[] | null };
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
} = (await import(pathToFileURL(classifierPath).href)) as IChangedAreaClassifierModule;
const { needsDesktopIntegrationTestsForOs } = (await import(pathToFileURL(desktopIntegrationTestsPath).href)) as {
    needsDesktopIntegrationTestsForOs: (desktopDir: string, runnerOs: string) => boolean;
};
const { evaluateSupersededMainYield, watchAndYieldSupersededMain } = (await import(pathToFileURL(yieldSupersededPath).href)) as {
    evaluateSupersededMainYield: (input: {
        eventName: string;
        ref: string;
        currentRunId: number;
        jobs: readonly { name?: string; status?: string; conclusion?: string | null }[];
        mainPushRuns: readonly { id?: number; status?: string; event?: string; head_branch?: string }[];
    }) => { action: string; reason: string; failedJobs?: string[]; supersededByRunId?: number };
    watchAndYieldSupersededMain: (options: {
        repo: string;
        eventName: string;
        ref: string;
        currentRunId: number;
        pollIntervalMs?: number;
        maxWatchMs?: number;
        apiJson?: (endpoint: string) => unknown;
        cancelRun?: (repo: string, runId: number) => void;
        nowFn?: () => number;
        sleepFn?: (ms: number) => Promise<unknown>;
        stderr?: { write: (chunk: string) => unknown };
    }) => Promise<{ yielded: boolean; reason: string; failedJobs?: string[]; supersededByRunId?: number }>;
};
const lanesTable = (await import(pathToFileURL(lanesTablePath).href)) as {
    CI_LANES: readonly {
        id: string;
        workflows: readonly { file: string; jobId: string }[];
        tier: Readonly<Record<'desktop-focus' | 'full', string>>;
        inputs: readonly string[];
        platform: string;
        reason: string;
    }[];
    CI_POLICY_MODE: 'desktop-focus' | 'full';
    listDeclaredWorkflowJobIds: (file: 'ci.yml' | 'platform-breakpoint.yml' | 'ci-nightly.yml') => string[];
    selectBreakpointJobs: (mode?: 'desktop-focus' | 'full') => string[];
    selectBreakpointLanes: (mode?: 'desktop-focus' | 'full') => readonly { id: string }[];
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
const BASE_JOBS = ['publication_policy', 'lint', 'typecheck', 'unit_app', 'unit', 'build_wasm'];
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
        const pr = { event: 'pull_request' };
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
        expect(
            classifyChangedFiles(['README.md'], { event: 'push', ref: 'refs/heads/main', verifiedTree: true, desktopFocus: false })
                .selected,
        ).toEqual(['publication_policy', 'build_wasm']);
        expect(
            classifyChangedFiles(['README.md'], { event: 'push', ref: 'refs/heads/main', verifiedTree: true, desktopFocus: true }).selected,
        ).toEqual(['publication_policy']);
    });

    it('uses only lint and policy for documentation PRs', () => {
        const files = ['README.md', 'docs/architecture.md'];
        const options = { event: 'pull_request' };
        expect(classifyChangedFiles(files, options)).toMatchObject({
            selected: ['publication_policy', 'lint'],
            docsOnly: true,
            browser_specs: [],
            lanes: [],
        });
        for (const extraFile of ['.github/workflows/ci-nightly.yml', '.husky/pre-commit', 'app/app.vue']) {
            expect(classifyChangedFiles([...files, extraFile], options)).toMatchObject({
                docsOnly: false,
                selected: expect.arrayContaining(['typecheck', 'unit_app', 'unit', 'build_wasm']),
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
            expect(classifyChangedFiles([path], { event: 'pull_request' }).selected).toContain('desktop_native');
        }
    });

    it('rebuilds the native desktop when the assistant model manifest it embeds changes', () => {
        const selected = classifyChangedFiles(['electron/features/agent/t3ModelManifest.json'], { event: 'pull_request' }).selected;
        expect(selected).toContain('desktop_native');
        expect(classifyChangedFiles(['electron/features/agent/assistantService.ts'], { event: 'pull_request' }).selected).not.toContain(
            'desktop_native',
        );
    });

    it('runs only desktop_native for a desktop/-only change and adds it to a mixed change', () => {
        const pr = { event: 'pull_request' };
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
        const options = { event: 'pull_request' };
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
        const selection = classifyChangedFiles(['app/app.vue'], { event: 'pull_request' });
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

        const contractsSelection = classifyChangedFiles(['packages/contracts/electronApiDocuments.ts'], { event: 'pull_request' });
        expect(contractsSelection.selected).toContain('rust');
        expect(contractsSelection.selected).toContain('scan_cleanup_catastrophe');
        expect(contractsSelection.selected).toContain('landing');
        expect(contractsSelection.selected).toContain('scan_cleanup_oracles');
        expect(contractsSelection.lanes).toEqual(ALL_LANES);
    });

    it.each([BOOKMARK_CONTINUATION_SPEC, 'tests/integration/native/ocrTextLayerReaders.test.ts'])(
        'selects the native PDF suite, strict build and WASM for the reviewed test %s',
        (file) => {
            expect(classifyChangedFiles([file, 'docs/testing.md'], { event: 'pull_request' })).toMatchObject({
                selected: [...BASE_JOBS, 'strict_build', 'native_pdf_integration'],
                lanes: [],
                browser_specs: [],
            });
            expect(selectLocalPrelandChecks([file])).toMatchObject({
                unit_projects: ['integration-wasm'],
                needs_wasm: true,
                needs_desktop_build: true,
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
            const realPdfPageOps = classifyChangedFiles(['native/pdf-page-ops/src/lib.rs'], { event: 'pull_request' });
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
        const sharingWitness = 'tests/integration/native/windowsAtomicPdfReplacement.test.ts';
        expect(classifyChangedFiles([BOOKMARK_CONTINUATION_SPEC, processWitness], { event: 'pull_request' }).selected).toContain(
            'windows_atomic_pdf_replacement',
        );
        expect(selectLocalPrelandChecks([processWitness])).toMatchObject({
            needs_native_integration: false,
            electron_lanes: [],
            browser_specs: [],
            required_host_gates: [{ host: 'windows', gates: ['windows_atomic_pdf_replacement'] }],
        });
        expect(classifyChangedFiles([sharingWitness], { event: 'pull_request' })).toMatchObject({
            selected: [...BASE_JOBS, 'strict_build', 'native_pdf_integration', 'windows_atomic_pdf_replacement'],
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
        expect(classifyChangedFiles(files, { event: 'pull_request' })).toMatchObject(expected);
        expect(selectLocalPrelandChecks(files)).toMatchObject({
            electron_lanes: expected.lanes,
            browser_specs: expected.browser_specs,
        });
    });

    it('keeps full browser coverage on push and dispatch and scopes a test-only PR', () => {
        expect(classifyChangedFiles([OPTIMIZE_BROWSER_SPEC], { event: 'push' }).browser_specs).toEqual(ALL_BROWSER_SPECS);
        expect(classifyChangedFiles([], { event: 'workflow_dispatch' }).browser_specs).toEqual(ALL_BROWSER_SPECS);
        expect(classifyChangedFiles([OPTIMIZE_BROWSER_SPEC], { event: 'pull_request' }).browser_specs).toEqual([OPTIMIZE_BROWSER_SPEC]);
    });

    it.each([LANDING_SPEC, 'landing/nuxt.config.ts'])('runs Landing separately for a PR changing %s', (file) => {
        const pr = classifyChangedFiles([file], { event: 'pull_request' });
        expect(pr.selected).toContain('landing');
        expect(pr.selected).not.toContain('browser_integration');
        expect(pr).toMatchObject({ browser_specs: [] });

        const mixed = classifyChangedFiles(['.github/workflows/ci.yml', file], { event: 'pull_request' });
        expect(mixed).toMatchObject({ browser_specs: ALL_BROWSER_SPECS });
    });

    it.each([
        { name: 'browser spec', options: { fileExists: (file: string) => file !== OPTIMIZE_BROWSER_SPEC } },
        { name: 'Electron lane', options: { lanes: listRequiredElectronE2ELanes().filter((lane) => lane.name !== 'e2e-save') } },
    ])('widens both plans when a named $name is unavailable', ({ options }) => {
        const lanes = options.lanes?.map(({ name }) => name).sort() ?? ALL_LANES;
        expect(classifyChangedFiles([OPTIMIZE_PREVIEW], { ...options, event: 'pull_request' })).toMatchObject({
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
                            runClassifierForRangeAsync(root, before, head, { event: 'pull_request' }),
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
            const [hosted, local] = await Promise.all([
                runClassifierForRangeAsync(root, base, head, { event: 'push' }),
                runLocalClassifierAsync([`--base=${base}`, `--head=${head}`], root),
            ]);
            expect(hosted).toMatchObject({
                files: null,
                selected: ALL_JOBS,
                lanes: ALL_LANES,
                browser_specs: ALL_BROWSER_SPECS,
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
        expect(classifyChangedFiles([file], { event: 'pull_request' })).toMatchObject({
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
        expect(classifyChangedFiles([file], { event: 'pull_request' })).toMatchObject({
            selected: [...BASE_JOBS, 'strict_build', 'native_pdf_integration'],
            lanes: [],
            browser_specs: [],
            packaged_smoke: true,
        });
    });

    it('routes scripts/release/windows-pe-dependencies.mjs to desktop_native (full) as well as strict_build + native_pdf_integration', () => {
        expect(classifyChangedFiles(['scripts/release/windows-pe-dependencies.mjs'], { event: 'pull_request' })).toMatchObject({
            selected: [...BASE_JOBS, 'desktop_native', 'strict_build', 'native_pdf_integration'],
            desktop_scope: 'full',
            desktop_windows_exe: true,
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
        expect(classifyChangedFiles([file], { event: 'pull_request' })).toMatchObject({
            selected: BASE_JOBS,
            lanes: [],
            browser_specs: [],
            packaged_smoke: false,
        });
    });

    it('requests packaged smoke only for PR gates with packaging changes or an unavailable diff', () => {
        const packaging = 'app/platform/browser-api/engine.worker.ts';
        const pullRequest = { event: 'pull_request' };
        expect(classifyChangedFiles(['electron/utils/printHandoff.ts'], pullRequest)).toMatchObject({
            selected: DESKTOP_PRODUCT_JOBS,
            lanes: ALL_LANES,
            browser_specs: [],
            packaged_smoke: false,
        });
        expect(classifyChangedFiles(['unknown-folder/new-file.txt', packaging], pullRequest).packaged_smoke).toBe(true);
        expect(classifyChangedFiles(null, pullRequest).packaged_smoke).toBe(true);
        expect(classifyChangedFiles([packaging], { event: 'push' }).packaged_smoke).toBe(false);
    });

    it('scopes Electron E2E, native, WASM, and unit test helpers without dragging in Rust or Landing', () => {
        const e2eHelper = 'tests/e2e/electron/helpers/viewerCommittedSurfaceContract.ts';
        expect(classifyChangedFiles(['app/app.vue', e2eHelper], { event: 'pull_request' })).toMatchObject({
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

        expect(classifyChangedFiles(['tests/e2e/electron/globalSetup.ts'], { event: 'pull_request' })).toMatchObject({
            selected: [...BASE_JOBS, 'strict_build', 'electron_e2e'],
            lanes: ALL_LANES,
            browser_specs: [],
        });

        expect(classifyChangedFiles(['tests/integration/native/desktopPdfRasterEngine.test.ts'], { event: 'pull_request' })).toMatchObject({
            selected: [...BASE_JOBS, 'strict_build', 'native_pdf_integration', 'windows_atomic_pdf_replacement'],
            lanes: [],
            browser_specs: [],
        });

        expect(classifyChangedFiles(['tests/integration/wasm/browserWasmHostShim.ts'], { event: 'pull_request' })).toMatchObject({
            selected: BASE_JOBS,
            lanes: [],
            browser_specs: [],
        });

        expect(
            classifyChangedFiles(['tests/unit/app/modules/workspace-shell/workspaceTestFixtures.ts'], { event: 'pull_request' }),
        ).toMatchObject({
            selected: BASE_JOBS,
            lanes: [],
            browser_specs: [],
        });

        expect(classifyChangedFiles(['tests/unit/app/platform/browserPlatformTestDoubles.ts'], { event: 'pull_request' })).toMatchObject({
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
                const selection = classifyChangedFiles([target], { event: 'pull_request' });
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
            const selection = classifyChangedFiles([electronFile], { event: 'pull_request' });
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
            const selection = classifyChangedFiles([sharedFile], { event: 'pull_request' });
            expect(selection.lanes, `${sharedFile} is imported outside scan-cleanup`).toEqual(ALL_LANES);
            expect(selection.browser_specs, `${sharedFile} is imported outside scan-cleanup`).toEqual(ALL_BROWSER_SPECS);
        }

        // 4. Scan-cleanup-only files under packages/scan-cleanup/ stay scoped to scan-cleanup lanes, specs, and oracles.
        const scanCleanupOnly = classifyChangedFiles(['packages/scan-cleanup/core/formatScanCleanupOutputName.ts'], {
            event: 'pull_request',
        });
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
        expect(classifyChangedFiles(['electron/features/ocr/main/ocrWorker.ts'], { event: 'pull_request' })).toMatchObject({
            selected: [...BASE_JOBS, 'strict_build', 'native_pdf_integration', 'electron_e2e'],
            lanes: ['e2e-annotations', 'e2e-smoke'],
            browser_specs: [],
        });
        expect(classifyChangedFiles(['electron/features/scan-cleanup/main/controller.ts'], { event: 'pull_request' })).toMatchObject({
            selected: [...BASE_JOBS, 'strict_build', 'scan_cleanup_oracles', 'electron_e2e'],
            lanes: ['e2e-scan-cleanup', 'e2e-smoke'],
            browser_specs: [],
        });
        expect(classifyChangedFiles(['electron/features/djvu/main/djvuConversion.ts'], { event: 'pull_request' })).toMatchObject({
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
            const selection = classifyChangedFiles([file], { event: 'pull_request' });
            expect(selection.selected, file).toEqual(['publication_policy', ...ALL_GATED_JOBS]);
            expect(selection.lanes, file).toEqual(ALL_LANES);
        }

        const nullDiff = classifyChangedFiles(null, { event: 'push' });
        expect(nullDiff.selected).toEqual(['publication_policy', ...ALL_GATED_JOBS]);
        expect(nullDiff.lanes).toEqual(ALL_LANES);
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
            const selection = classifyChangedFiles([file], { event: 'pull_request' });
            expect(selection.selected, file).toEqual(['publication_policy', 'lint', 'typecheck', 'unit_app', 'unit', 'build_wasm']);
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
            const selection = classifyChangedFiles([file], { event: 'pull_request' });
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
        expect(classifyChangedFiles(['scripts/fixtures/scan-cleanup/fixture.pdf'], { event: 'pull_request' }).selected).toEqual(ALL_JOBS);
    });

    it.each([
        'app/modules/pdf-viewer/runtime/composables/pdf/usePdfCanvasRenderer.ts',
        'app/modules/pdf-viewer/runtime/rendering/usePdfPageRenderer.ts',
        'app/modules/pdf-viewer/runtime/rendering/usePdfAnnotationLayerRenderer.ts',
    ])('pins both e2e-documents and e2e-annotations for shared renderer %s', (file) => {
        const selection = classifyChangedFiles([file], { event: 'pull_request' });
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
                    strategy?: { 'fail-fast'?: boolean; matrix: { include?: string; shard?: number[] | string } };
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
            verifiedTree = false,
            provedRust: IProvedRust | null = null,
            wasmCacheHit = false,
            nativeCacheHit = false,
            extraOptions: {
                readFile?: (file: string) => string | null;
                readFileDiff?: ((file: string) => string | null) | undefined;
                prBody?: string;
                prLabels?: readonly string[];
                desktopFocus?: boolean;
            } = {},
        ): IWorkflowNeeds {
            const selection = classifyChangedFiles(files, {
                ...RUST_PR,
                event,
                provedRust,
                verifiedTree,
                wasmCacheHit,
                ...extraOptions,
            });
            const splitBrowser = expandSplitBrowserIntegrationShards(selection.browser_specs);
            const strictBuildSelected = selection.selected.includes('strict_build');
            return {
                ...Object.fromEntries(ALL_JOBS.map((job) => [job, { result: selection.selected.includes(job) ? 'success' : 'skipped' }])),
                build_native_linux: { result: strictBuildSelected && !nativeCacheHit ? 'success' : 'skipped' },
                desktop_native_windows_exe: { result: selection.desktop_windows_exe ? 'success' : 'skipped' },
                browser_integration: { result: splitBrowser.nuxt.length > 0 ? 'success' : 'skipped' },
                browser_integration_esbuild: { result: splitBrowser.esbuild.length > 0 ? 'success' : 'skipped' },
                changed_areas: {
                    result: 'success',
                    outputs: {
                        selected: JSON.stringify(selection.selected),
                        docs_only: JSON.stringify(selection.docsOnly),
                        desktop_only: JSON.stringify(selection.desktopOnly ?? false),
                        desktop_focus: JSON.stringify(selection.desktopFocus ?? false),
                        verified_tree: JSON.stringify(selection.verifiedTree),
                        wasm_cache_hit: JSON.stringify(selection.wasmCacheHit),
                        native_cache_hit: JSON.stringify(nativeCacheHit),
                        lanes: JSON.stringify(expandElectronE2ELaneMatrix(selection.lanes)),
                        selected_lanes: JSON.stringify(selection.lanes),
                        browser_specs: JSON.stringify(selection.browser_specs),
                        browser_shards: JSON.stringify(expandBrowserIntegrationShardMatrix(selection.browser_specs)),
                        browser_esbuild_shards: JSON.stringify(splitBrowser.esbuild),
                        browser_nuxt_shards: JSON.stringify(splitBrowser.nuxt),
                        rust_crates: JSON.stringify(selection.rust_crates),
                        rust_shards: JSON.stringify(selection.rust_shards),
                        rust_proved_shards: JSON.stringify(selection.rust_proved_shards),
                        rust_catastrophe: JSON.stringify(selection.rust_catastrophe),
                        desktop_crates: JSON.stringify(selection.desktop_crates),
                        desktop_scope: selection.desktop_scope,
                        desktop_matrix: JSON.stringify(
                            expandDesktopNativeMatrix(selection.selected.includes('desktop_native'), selection.desktop_scope),
                        ),
                        desktop_windows_exe: JSON.stringify(selection.desktop_windows_exe),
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
                    'desktop_native_windows_exe',
                    'browser_integration_esbuild',
                    ...ALL_JOBS,
                ]),
            );
            expect(gate.needs).toHaveLength(ALL_JOBS.length + 4);
            expect(jobs.typecheck?.needs).toBe('changed_areas');
            expect(jobs.build_native_linux?.needs).toBe('changed_areas');
            expect(jobs.strict_build?.needs).toEqual(['changed_areas', 'build_wasm', 'build_native_linux']);
            expect(jobs.unit_app?.needs).toEqual(['changed_areas', 'build_wasm']);
            expect(jobs.unit?.needs).toEqual(['changed_areas', 'build_wasm']);
            expect(jobs.unit?.steps.some(({ name }) => name === 'Typecheck')).toBe(false);
            expect(jobs.unit_app?.steps.some(({ name }) => name === 'Install unit-test image dependency')).toBe(false);
            expect(jobs.unit_app?.steps.some(({ name }) => name === 'Build Electron bundle')).toBe(false);
            expect(jobs.electron_e2e?.needs).toEqual(['changed_areas', 'strict_build']);
            expect(jobs.native_pdf_integration?.needs).toEqual(['changed_areas', 'strict_build']);
            expect(jobs.windows_atomic_pdf_replacement?.needs).toBe('changed_areas');
            expect(jobs.browser_integration_esbuild?.needs).toEqual(['changed_areas', 'build_wasm']);
            expect(jobs.browser_integration?.needs).toEqual(['changed_areas', 'build_wasm', 'strict_build']);
        });

        it('validates Wave-1 build_native_linux and native_cache_hit fail-closed in requireWorkflowGates', () => {
            const cacheHitNeeds = makeNeeds([OPTIMIZE_PREVIEW], 'pull_request', false, null, false, true);
            expect(cacheHitNeeds.build_native_linux).toEqual({ result: 'skipped' });
            expect(() => requireWorkflowGates(cacheHitNeeds, 'pull_request')).not.toThrow();

            const cacheMissSkipNeeds = makeNeeds([OPTIMIZE_PREVIEW], 'pull_request', false, null, false, false);
            cacheMissSkipNeeds.build_native_linux = { result: 'skipped' };
            expect(() => requireWorkflowGates(cacheMissSkipNeeds, 'pull_request')).toThrow('build_native_linux: skipped');

            const failedNativeNeeds = makeNeeds([OPTIMIZE_PREVIEW], 'pull_request', false, null, false, false);
            failedNativeNeeds.build_native_linux = { result: 'failure' };
            expect(() => requireWorkflowGates(failedNativeNeeds, 'pull_request')).toThrow('build_native_linux: failure');
        });

        it('wires unit_app as a single collapsed job with WASM transfer/cache restore and core+app+policy grouping', () => {
            const unitApp = jobs.unit_app!;
            expect(unitApp.name).toBe('Unit App & Core');
            expect(unitApp.strategy).toBeUndefined();
            expect(unitApp.steps.find(({ name }) => name === 'Setup CI environment')?.with).toMatchObject({
                'ubuntu-package-group': 'pdf',
            });
            expect(unitApp.steps.find(({ name }) => name === 'Verify and restore browser WASM')?.run).toContain(
                'node scripts/run-wasm-transfer.mjs restore browser browser-wasm.tar',
            );
            expect(unitApp.steps.find(({ name }) => name === 'Verify cached browser WASM')?.run).toContain(
                'node scripts/ensure-wasm-artifacts.mjs --restore-only',
            );
            const testStep = unitApp.steps.find(({ name }) => name === 'Unit app, core, and policy tests')!;
            expect(testStep.run).toContain('pnpm exec vitest run --project unit-core --project unit-app --project unit-policy');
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
            expect(clippyStep.env).toEqual({
                SHARD_CRATES: '${{ toJSON(matrix.crates) }}',
                SHARD_EXCLUDE: '${{ toJSON(matrix.exclude) }}',
                RUN_FMT: '${{ matrix.workspace_checks }}',
                RUN_CLIPPY: '${{ matrix.clippy }}',
            });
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
            expect(fullShards.map(({ shard }) => shard)).toEqual(['scan-cleanup-lib', 'scan-cleanup-suite', 'pdf-page-ops', 'other']);
            expect(fullShards.filter(({ workspace_checks }) => workspace_checks).map(({ shard }) => shard)).toEqual(['other']);
            expect(fullShards.every(({ cache_key }) => cache_key === 'native-test-fast-v3')).toBe(true);
            expect(fullShards.filter(({ save_cache }) => save_cache).map(({ shard }) => shard)).toEqual(['other']);
            expect(fullShards.find(({ shard }) => shard === 'scan-cleanup-lib')).toMatchObject({
                targets: 'lib',
                clippy: false,
                save_cache: false,
            });
            expect(fullShards.find(({ shard }) => shard === 'scan-cleanup-suite')).toMatchObject({
                targets: 'suite-bins',
                clippy: true,
                save_cache: false,
            });
            expect(expandRustShardMatrix(true, ['evb-pdf-search'])).toMatchObject([
                { shard: 'other', crates: ['evb-pdf-search'], exclude: [], workspace_checks: true },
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
            const steps = jobs.native_pdf_integration!.steps;
            const setupStep = steps.find(({ name }) => name === 'Setup CI environment');
            expect(setupStep?.with).toMatchObject({ 'stage-tessdata': 'true' });
            const smokeIndex = steps.findIndex(({ name }) => name === 'Smoke test unpacked Linux app');
            expect(steps[smokeIndex]?.if).toBe("${{ needs.changed_areas.outputs.packaged_smoke == 'true' }}");
            expect(jobs.changed_areas?.outputs?.packaged_smoke).toBe('${{ steps.classify.outputs.packaged_smoke }}');
            expect(steps.slice(0, smokeIndex).map(({ name }) => name)).toEqual(
                expect.arrayContaining(['Setup CI environment', 'Unpack build']),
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
            expect(jobs.unit!.steps.find(({ name }) => name === 'Unit electron and script tests')).toMatchObject({
                env: { EVB_REQUIRE_SCAN_CLEANUP_WASM_TESTS: '1' },
                run: 'pnpm exec vitest run --project integration-wasm --project unit-electron --project unit-scripts',
            });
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
            { event: 'push', files: [], verifiedTree: true },
            { event: 'push', files: ['native/pdf-search/src/lib.rs'], verifiedTree: true },
            { event: 'workflow_dispatch', files: [] },
        ])('allows selected successes and applicable skips for $event', ({ event, files, verifiedTree }) => {
            expect(() => requireWorkflowGates(makeNeeds(files, event, verifiedTree), event)).not.toThrow();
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

            const missingWinExe = makeNeeds(['desktop/src/main.rs']);
            missingWinExe.desktop_native_windows_exe = { result: 'skipped' };
            expect(() => requireWorkflowGates(missingWinExe, 'pull_request')).toThrow('desktop_native_windows_exe: skipped');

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

            // Verified-tree main push may bypass no-op build_wasm when release WASM caches hit.
            const verifiedWasmHit = makeNeeds(['desktop/src/main.rs'], 'push', true, null, true);
            expect(JSON.parse(verifiedWasmHit.changed_areas.outputs.selected!)).toEqual(['publication_policy']);
            expect(verifiedWasmHit.changed_areas.outputs.wasm_cache_hit).toBe('true');
            expect(() => requireWorkflowGates(verifiedWasmHit, 'push')).not.toThrow();

            // Platform-neutral desktop PR runs Linux full + Windows check without Windows exe unless opted in.
            const neutralReader = () => 'pub fn pure_helper(x: i32) -> i32 { x + 1 }\n';
            const neutralNeeds = makeNeeds(['desktop/src/assistant/attachments.rs'], 'pull_request', false, null, false, false, {
                readFile: neutralReader,
            });
            expect(neutralNeeds.changed_areas.outputs.desktop_scope).toBe('neutral');
            expect(neutralNeeds.changed_areas.outputs.desktop_windows_exe).toBe('false');
            expect(neutralNeeds.desktop_native_windows_exe?.result).toBe('skipped');
            expect(() => requireWorkflowGates(neutralNeeds, 'pull_request')).not.toThrow();

            // Opt-in [windows-exe] requires desktop_native_windows_exe even on a neutral PR.
            const optInNeeds = makeNeeds(['desktop/src/assistant/attachments.rs'], 'pull_request', false, null, false, false, {
                readFile: neutralReader,
                prLabels: ['windows-exe'],
            });
            expect(optInNeeds.changed_areas.outputs.desktop_scope).toBe('neutral');
            expect(optInNeeds.changed_areas.outputs.desktop_windows_exe).toBe('true');
            optInNeeds.desktop_native_windows_exe = { result: 'skipped' };
            expect(() => requireWorkflowGates(optInNeeds, 'pull_request')).toThrow('desktop_native_windows_exe: skipped');

            // Reject tampering: push cannot use neutral desktop_scope, and neutral PR cannot omit Windows check.
            const badPushScope = makeNeeds(['desktop/src/assistant/attachments.rs'], 'push', false, null, false, false, {
                readFile: neutralReader,
            });
            expect(badPushScope.changed_areas.outputs.desktop_scope).toBe('full');
            expect(badPushScope.changed_areas.outputs.desktop_windows_exe).toBe('true');
            badPushScope.changed_areas.outputs.desktop_scope = 'neutral';
            expect(() => requireWorkflowGates(badPushScope, 'push')).toThrow('Invalid desktop_native scope selection');

            const tamperedMatrix = makeNeeds(['desktop/src/assistant/attachments.rs'], 'pull_request', false, null, false, false, {
                readFile: neutralReader,
            });
            tamperedMatrix.changed_areas.outputs.desktop_matrix = JSON.stringify([expandDesktopNativeMatrix(true, 'neutral')[0]]);
            expect(() => requireWorkflowGates(tamperedMatrix, 'pull_request')).toThrow('Invalid desktop_native matrix selection');
        });

        it('scopes desktop_native matrix across fixture changed-path lists, PR opt-ins, and main push', () => {
            const neutralCode = 'pub fn pure_helper(x: i32) -> i32 { x + 1 }\n';
            const fixtureFiles: Record<string, string | null> = {
                'desktop/src/assistant/chat.rs': neutralCode,
                'desktop/tests/ui_state.rs': neutralCode,
                'desktop/src/cfg_windows.rs': '#[cfg(target_os = "windows")]\npub fn win() {}\n',
                'desktop/src/cfg_macro.rs': 'pub fn is_win() -> bool { cfg!(windows) }\n',
                'desktop/src/objc_bridge.rs': 'use objc2::runtime::AnyObject;\n',
                'desktop/src/libc_call.rs': 'pub fn pid() -> i32 { unsafe { libc::getpid() } }\n',
                'desktop/src/application/dock.rs': neutralCode,
                'desktop/src/assistant/secrets/macos.rs': neutralCode,
                'desktop/src/deleted.rs': null,
            };
            const readFixture = (file: string) => (file in fixtureFiles ? fixtureFiles[file]! : null);

            // Platform-neutral PR: Linux tests + Linux clippy/fmt + Windows check in parallel, no Windows exe by default.
            const neutralPr = classifyChangedFiles(['desktop/src/assistant/chat.rs', 'desktop/tests/ui_state.rs'], {
                ...RUST_PR,
                event: 'pull_request',
                readFile: readFixture,
            });
            expect(neutralPr.desktop_scope).toBe('neutral');
            expect(neutralPr.desktop_windows_exe).toBe(false);
            expect(expandDesktopNativeMatrix(true, neutralPr.desktop_scope)).toEqual([
                {
                    os: 'ubuntu-22.04',
                    target: 'x86_64-unknown-linux-gnu',
                    mode: 'tests',
                    label: 'Desktop Native Tests (x86_64-unknown-linux-gnu)',
                },
                {
                    os: 'ubuntu-22.04',
                    target: 'x86_64-unknown-linux-gnu',
                    mode: 'clippy',
                    label: 'Desktop Native Clippy & Fmt (x86_64-unknown-linux-gnu)',
                },
                {
                    os: 'windows-2025',
                    target: 'x86_64-pc-windows-msvc',
                    mode: 'check',
                    label: 'Desktop Native Check (x86_64-pc-windows-msvc)',
                },
            ]);

            // Opt-in via PR label or PR body marker enables Desktop Native Windows Exe.
            for (const opt of [{ prLabels: ['windows-exe'] }, { prBody: 'Need D25 artifact [windows-exe] for bgk-win11 check.' }]) {
                const winExePr = classifyChangedFiles(['desktop/src/assistant/chat.rs'], {
                    ...RUST_PR,
                    event: 'pull_request',
                    readFile: readFixture,
                    ...opt,
                });
                expect(winExePr.desktop_scope).toBe('neutral');
                expect(winExePr.desktop_windows_exe).toBe(true);
            }

            // Opt-in via all-desktop-os label or body marker forces full 3-OS + Windows exe.
            for (const opt of [{ prLabels: ['all-desktop-os'] }, { prBody: '[all-desktop-os]' }]) {
                const fullOptIn = classifyChangedFiles(['desktop/src/assistant/chat.rs'], {
                    ...RUST_PR,
                    event: 'pull_request',
                    readFile: readFixture,
                    ...opt,
                });
                expect(fullOptIn.desktop_scope).toBe('full');
                expect(fullOptIn.desktop_windows_exe).toBe(true);
            }

            // Platform-sensitive files fail open to full 3-OS + Windows exe.
            for (const sensitivePath of [
                'desktop/src/cfg_windows.rs',
                'desktop/src/cfg_macro.rs',
                'desktop/src/objc_bridge.rs',
                'desktop/src/libc_call.rs',
                'desktop/src/application/dock.rs',
                'desktop/src/assistant/secrets/macos.rs',
                'desktop/src/deleted.rs',
                'desktop/Cargo.toml',
                'desktop/Cargo.lock',
                'desktop/build.rs',
                'desktop/vendor/gpui_platform_linux/src/lib.rs',
                'desktop/updater/src/lib.rs',
                'desktop/scripts/build-payload.mjs',
                'packages/i18n-core/index.ts',
            ]) {
                const fullPr = classifyChangedFiles([sensitivePath], {
                    ...RUST_PR,
                    event: 'pull_request',
                    readFile: readFixture,
                });
                expect(fullPr.desktop_scope, sensitivePath).toBe('full');
                expect(fullPr.desktop_windows_exe, sensitivePath).toBe(true);
                expect(expandDesktopNativeMatrix(true, fullPr.desktop_scope)).toHaveLength(4);
            }

            // Under full mode, push to main and workflow_dispatch ALWAYS stay full 3-OS + Windows exe even for neutral files.
            for (const event of ['push', 'workflow_dispatch'] as const) {
                const nonPr = classifyChangedFiles(['desktop/src/assistant/chat.rs'], {
                    ...RUST_PR,
                    desktopFocus: false,
                    event,
                    readFile: readFixture,
                });
                expect(nonPr.desktop_scope, event).toBe('full');
                expect(nonPr.desktop_windows_exe, event).toBe(true);
            }
            // Under desktop-focus (D45), neutral main push uses Linux full + Windows check while workflow_dispatch/schedule stay full.
            const neutralMainFocus = classifyChangedFiles(['desktop/src/assistant/chat.rs'], {
                ...RUST_PR,
                desktopFocus: true,
                event: 'push',
                readFile: readFixture,
            });
            expect(neutralMainFocus.desktop_scope).toBe('neutral');
            expect(neutralMainFocus.desktop_windows_exe).toBe(false);
            for (const fullEvent of ['workflow_dispatch', 'schedule'] as const) {
                const fullFocus = classifyChangedFiles(['desktop/src/assistant/chat.rs'], {
                    ...RUST_PR,
                    desktopFocus: true,
                    event: fullEvent,
                    readFile: readFixture,
                });
                expect(fullFocus.desktop_scope, fullEvent).toBe('full');
                expect(fullFocus.desktop_windows_exe, fullEvent).toBe(true);
            }
        });

        it('matches runtime cfg!(...) per diff hunk while escalating compile-time #[cfg(...)] whole-file and failing open', () => {
            const uiWithRuntimeCfg = [
                'pub fn menu_dropdown_height(viewport_height: f32) -> f32 {',
                '    viewport_height - 48.0',
                '}',
                'pub fn macos_only_helper(base: f32) -> f32 {',
                '    base + 4.0',
                '}',
                "pub fn shortcut_label() -> &'static str {",
                '    if cfg!(target_os = "macos") {',
                '        let _ = macos_only_helper(12.0);',
                '        "Cmd+K"',
                '    } else {',
                '        "Ctrl+K"',
                '    }',
                '}',
            ].join('\n');
            const compileTimeCfgFile = [
                'pub fn shared_helper() -> i32 { 1 }',
                '#[cfg(target_os = "macos")]',
                'pub fn mac_titlebar() {}',
            ].join('\n');
            const files: Record<string, string> = {
                'desktop/src/ui/menu_bar.rs': uiWithRuntimeCfg,
                'desktop/src/viewport/scan.rs': uiWithRuntimeCfg,
                'desktop/src/ui/mod.rs': compileTimeCfgFile,
                'desktop/src/removed_cfg.rs': 'pub fn now_portable() -> i32 { 42 }\n',
            };
            const readFixture = (file: string) => files[file] ?? null;

            // 1. #2790/#2795 shape: file contains unrelated runtime cfg!(target_os = "macos"),
            //    diff hunk edits layout math elsewhere -> stays neutral (both cfg! branches compile on Linux + Windows check).
            const unrelatedUiEdit = classifyChangedFiles(['desktop/src/ui/menu_bar.rs'], {
                ...RUST_PR,
                desktopFocus: true,
                event: 'pull_request',
                readFile: readFixture,
                readFileDiff: () =>
                    '@@ -1,3 +1,3 @@\n pub fn menu_dropdown_height(viewport_height: f32) -> f32 {\n-    viewport_height - 40.0\n+    viewport_height - 48.0\n }\n',
            });
            expect(unrelatedUiEdit.desktop_scope).toBe('neutral');
            expect(unrelatedUiEdit.desktop_windows_exe).toBe(false);

            // 2. #2793 shape: diff hunk itself adds or modifies a runtime cfg!(...) branch -> escalates to full 3-OS.
            const runtimeCfgHunk = classifyChangedFiles(['desktop/src/viewport/scan.rs'], {
                ...RUST_PR,
                desktopFocus: true,
                event: 'pull_request',
                readFile: readFixture,
                readFileDiff: () =>
                    '@@ -10,4 +10,7 @@\n+    let expected_notch: f32 = if cfg!(target_os = "linux") {\n+        120.0\n+    } else if cfg!(windows) {\n+        120.0\n+    } else { 1.0 };\n',
            });
            expect(runtimeCfgHunk.desktop_scope).toBe('full');
            expect(runtimeCfgHunk.desktop_windows_exe).toBe(true);

            // 3. Compile-time #[cfg(...)] file: escalates whole-file whether the hunk edits #[cfg(...)] directly or elsewhere in the file,
            //    and removing a #[cfg(...)] block from a previously platform-gated file also escalates via the diff hunk.
            const compileCfgDirectHunk = classifyChangedFiles(['desktop/src/ui/mod.rs'], {
                ...RUST_PR,
                desktopFocus: true,
                event: 'pull_request',
                readFile: readFixture,
                readFileDiff: () =>
                    '@@ -2,2 +2,2 @@\n #[cfg(target_os = "macos")]\n-pub fn mac_titlebar() {}\n+pub fn mac_titlebar() { /* updated */ }\n',
            });
            expect(compileCfgDirectHunk.desktop_scope).toBe('full');
            expect(compileCfgDirectHunk.desktop_windows_exe).toBe(true);

            const compileCfgOtherHunk = classifyChangedFiles(['desktop/src/ui/mod.rs'], {
                ...RUST_PR,
                desktopFocus: true,
                event: 'pull_request',
                readFile: readFixture,
                readFileDiff: () => '@@ -1,1 +1,1 @@\n-pub fn shared_helper() -> i32 { 0 }\n+pub fn shared_helper() -> i32 { 1 }\n',
            });
            expect(compileCfgOtherHunk.desktop_scope).toBe('full');

            const removedCompileCfg = classifyChangedFiles(['desktop/src/removed_cfg.rs'], {
                ...RUST_PR,
                desktopFocus: true,
                event: 'pull_request',
                readFile: readFixture,
                readFileDiff: () => '@@ -1,3 +1,1 @@\n-#[cfg(windows)]\n-pub fn win_only() {}\n+pub fn now_portable() -> i32 { 42 }\n',
            });
            expect(removedCompileCfg.desktop_scope).toBe('full');

            // 4. Edit inside a helper only called from a runtime cfg!(target_os = "macos") branch:
            //    stays neutral on purpose (both branches still type-check on Linux clippy + Windows check;
            //    runtime behavioral regressions on macOS are accepted D45 risk caught at the 2-hourly and pre-Nightly breakpoints).
            const helperUnderRuntimeCfg = classifyChangedFiles(['desktop/src/ui/menu_bar.rs'], {
                ...RUST_PR,
                desktopFocus: true,
                event: 'pull_request',
                readFile: readFixture,
                readFileDiff: () =>
                    '@@ -4,3 +4,3 @@\n pub fn macos_only_helper(base: f32) -> f32 {\n-    base + 2.0\n+    base + 4.0\n }\n',
            });
            expect(helperUnderRuntimeCfg.desktop_scope).toBe('neutral');
            expect(helperUnderRuntimeCfg.desktop_windows_exe).toBe(false);

            // 5. Fail-open: when diff is unavailable (returns null or readFileDiff omitted), runtime cfg!(...) escalates to full.
            for (const readFileDiff of [undefined, () => null]) {
                const unavailableDiff = classifyChangedFiles(['desktop/src/ui/menu_bar.rs'], {
                    ...RUST_PR,
                    desktopFocus: true,
                    event: 'pull_request',
                    readFile: readFixture,
                    readFileDiff,
                });
                expect(unavailableDiff.desktop_scope).toBe('full');
                expect(unavailableDiff.desktop_windows_exe).toBe(true);
            }
        });

        it('runs single-pass gates_ok on non-draft PRs and skips changed_areas and gates_ok on drafts', () => {
            const ciWorkflow = parseYaml(readFileSync(resolve(process.cwd(), '.github/workflows/ci.yml'), 'utf8')) as {
                concurrency: { group: string; 'cancel-in-progress': string };
            };
            expect(ciWorkflow.concurrency.group).toContain('github.ref');
            expect(ciWorkflow.concurrency.group).not.toContain("github.event_name == 'pull_request' && github.ref || github.run_id");
            expect(ciWorkflow.concurrency['cancel-in-progress']).toBe("${{ github.event_name == 'pull_request' }}");
            expect(jobs.publication_policy?.name).toBe('Publication Policy');
            expect(gate.name).toBe('gates_ok');
            expect(jobs.changed_areas?.if?.replace(/\s+/gu, ' ').trim()).toBe(
                "${{ !(github.event_name == 'pull_request' && github.event.pull_request.draft) }}",
            );
            expect(gate.if?.replace(/\s+/gu, ' ').trim()).toBe(
                "${{ always() && !(github.event_name == 'pull_request' && github.event.pull_request.draft) }}",
            );
            const nightly = parseYaml(readFileSync(resolve(process.cwd(), '.github/workflows/ci-nightly.yml'), 'utf8')) as {
                jobs: Record<string, { needs?: string | string[]; steps?: { run?: string; with?: Record<string, string> }[] }>;
            };
            expect(nightly.jobs.nightly_android_build).toBeDefined();
            // Both builds consume one shared WASM build; a cold build in each passed their time limits.
            for (const jobId of ['electron_e2e_macos_build', 'nightly_android_build']) {
                const job = nightly.jobs[jobId];
                expect(job?.needs, jobId).toBe('nightly_browser_wasm');
                expect(
                    job?.steps?.filter((step) => step.with?.wasm !== undefined),
                    jobId,
                ).toEqual([]);
                expect(
                    job?.steps?.some((step) => step.run?.includes('run-wasm-transfer.mjs restore browser')),
                    jobId,
                ).toBe(true);
            }
            expect(nightly.jobs.nightly_browser_wasm?.steps?.find((step) => step.with?.wasm === 'true')?.with).toMatchObject({
                'scan-simd-oracle': 'true',
            });
            expect(nightly.jobs.report?.needs).toContain('nightly_browser_wasm');
            expect(nightly.jobs.nightly_android_e2e?.needs).toContain('nightly_android_build');
            expect(nightly.jobs.nightly_desktop_native_release).toBeDefined();
            expect(nightly.jobs.report?.needs).toEqual(
                expect.arrayContaining(['nightly_android_build', 'nightly_android_e2e', 'nightly_desktop_native_release']),
            );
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
                    ['unit_app', makeNeeds([OPTIMIZE_PREVIEW], 'pull_request', false)],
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
            for (const jobName of ['unit_app', 'unit'] as const) {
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

            for (const jobName of ['unit_app', 'unit', 'strict_build', 'browser_integration_esbuild', 'browser_integration'] as const) {
                const condition = jobs[jobName]?.if ?? '';
                expect(condition, jobName).toContain("needs.build_wasm.result == 'skipped'");
                expect(condition, jobName).toContain("needs.changed_areas.outputs.wasm_cache_hit == 'true'");
            }
            expect(jobs.windows_atomic_pdf_replacement?.if ?? '').not.toContain('needs.build_wasm');
            for (const jobName of ['native_pdf_integration', 'scan_cleanup_oracles', 'electron_e2e'] as const) {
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
            expect(writeReceiptStep.env).toMatchObject({
                RUST_SHARDS_JSON: "${{ needs.rust.result == 'success' && needs.changed_areas.outputs.rust_shards || '[]' }}",
            });
            expect(writeReceiptStep.run).toContain('scripts/ci/exact-head-receipt.mjs --write');
            expect(writeReceiptStep.run).toContain('--lanes-json "$lanes_json"');
            expect(writeReceiptStep.run).toContain('--browser-specs-json "$BROWSER_SPECS_JSON"');
            expect(writeReceiptStep.run).toContain('--rust-shards-json "$RUST_SHARDS_JSON"');
            expect(jobs.changed_areas?.outputs?.rust_proved_shards).toBe('${{ steps.classify.outputs.rust_proved_shards }}');
            const classifyStep = jobs.changed_areas!.steps.find(({ id }) => id === 'classify')!;
            expect(classifyStep.run).toContain('push-diff-base.sh --proof-file "$proof_file"');
            expect(classifyStep.run).toContain('exact-head-receipt.mjs --read-rust-proof');
            expect(classifyStep.run).toContain('--proved-rust=$proved_rust_json');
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
                desktop_native_windows_exe: { result: selection.selected.includes('desktop_native') ? 'success' : 'skipped' },
                browser_integration: { result: splitBrowser.nuxt.length > 0 ? 'success' : 'skipped' },
                browser_integration_esbuild: { result: splitBrowser.esbuild.length > 0 ? 'success' : 'skipped' },
                changed_areas: {
                    result: 'success',
                    outputs: {
                        selected: JSON.stringify(selection.selected),
                        docs_only: JSON.stringify(selection.docsOnly),
                        verified_tree: JSON.stringify(selection.verifiedTree),
                        wasm_cache_hit: 'false',
                        native_cache_hit: 'false',
                        lanes: JSON.stringify(expandElectronE2ELaneMatrix(selection.lanes)),
                        selected_lanes: JSON.stringify(selection.lanes),
                        browser_specs: JSON.stringify(selection.browser_specs),
                        browser_shards: JSON.stringify(expandBrowserIntegrationShardMatrix(selection.browser_specs)),
                        browser_esbuild_shards: JSON.stringify(splitBrowser.esbuild),
                        browser_nuxt_shards: JSON.stringify(splitBrowser.nuxt),
                        rust_crates: JSON.stringify(selection.rust_crates),
                        rust_shards: JSON.stringify(selection.rust_shards),
                        rust_proved_shards: JSON.stringify(selection.rust_proved_shards),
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
            const wasmCacheHitNeeds = makeNeeds([OPTIMIZE_PREVIEW], 'pull_request', false, null, true);
            expect(JSON.parse(wasmCacheHitNeeds.changed_areas.outputs.selected!)).not.toContain('build_wasm');
            expect(() => requireWorkflowGates(wasmCacheHitNeeds, 'pull_request')).not.toThrow();
            expect(() => requireWorkflowGates(wasmCacheHitNeeds, 'push')).toThrow('Incomplete changed-area job selection');
            const electronWasmCacheHitNeeds = makeNeeds(['electron/main.ts'], 'pull_request', false, null, true);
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
            const needs = makeNeeds([OPTIMIZE_PREVIEW], 'pull_request', false);
            needs.changed_areas.outputs[key] = value;
            expect(() => requireWorkflowGates(needs, 'pull_request')).toThrow();
        });

        it('rejects a non-empty unit_app_shards matrix when unit_app is unselected', () => {
            const docsNeeds = makeNeeds(['README.md']);
            docsNeeds.changed_areas.outputs.unit_app_shards = JSON.stringify(expandUnitAppShardMatrix(true));
            expect(() => requireWorkflowGates(docsNeeds, 'pull_request')).toThrow('Invalid unit_app selection matrix');
        });

        it('validates verified-tree Rust proof subsets and rejects inconsistent rust_shards or rust_proved_shards', () => {
            const fullShards = expandRustShardMatrix(true, []);
            const scanCleanupShards = expandRustShardMatrix(true, ['evb-scan-cleanup']);
            const pdfPageOpsShards = expandRustShardMatrix(true, ['evb-pdf-page-ops']);

            // Full closure proof skips both rust and scan_cleanup_catastrophe on verified-tree push.
            const fullProved = makeNeeds(['native/scan-cleanup/src/lib.rs'], 'push', true, {
                rustShards: scanCleanupShards,
                catastrophe: true,
            });
            expect(JSON.parse(fullProved.changed_areas.outputs.selected!)).toEqual(['publication_policy', 'build_wasm']);
            expect(() => requireWorkflowGates(fullProved, 'push')).not.toThrow();

            const fullShardsNoCatastrophe = makeNeeds(['native/scan-cleanup/src/lib.rs'], 'push', true, {
                rustShards: scanCleanupShards,
                catastrophe: false,
            });
            expect(JSON.parse(fullShardsNoCatastrophe.changed_areas.outputs.selected!)).toEqual([
                'publication_policy',
                'build_wasm',
                'scan_cleanup_catastrophe',
            ]);
            expect(() => requireWorkflowGates(fullShardsNoCatastrophe, 'push')).not.toThrow();

            const partialWithCatastrophe = makeNeeds(['native/scan-cleanup/src/lib.rs'], 'push', true, {
                rustShards: scanCleanupShards.filter((s) => s.shard === 'scan-cleanup-lib'),
                catastrophe: true,
            });
            expect(JSON.parse(partialWithCatastrophe.changed_areas.outputs.selected!)).toEqual([
                'publication_policy',
                'build_wasm',
                'rust',
            ]);
            expect(() => requireWorkflowGates(partialWithCatastrophe, 'push')).not.toThrow();

            // pdf-page-ops closure does not include evb-scan-cleanup, so catastrophe is not required.
            const pdfPageOpsProved = makeNeeds(['native/pdf-page-ops/src/lib.rs'], 'push', true, {
                rustShards: pdfPageOpsShards,
                catastrophe: false,
            });
            expect(JSON.parse(pdfPageOpsProved.changed_areas.outputs.selected!)).toEqual(['publication_policy', 'build_wasm']);
            expect(() => requireWorkflowGates(pdfPageOpsProved, 'push')).not.toThrow();

            // Rejects missing remaining shard in rust_shards.
            const missingShard = structuredClone(partialWithCatastrophe);
            missingShard.changed_areas.outputs.rust_shards = JSON.stringify([fullShards.find((s) => s.shard === 'pdf-page-ops')]);
            expect(() => requireWorkflowGates(missingShard, 'push')).toThrow('Invalid rust selection matrix');

            // Rejects non-empty rust_shards when rust is unselected.
            const extraShard = structuredClone(fullProved);
            extraShard.changed_areas.outputs.rust_shards = JSON.stringify([fullShards[0]]);
            expect(() => requireWorkflowGates(extraShard, 'push')).toThrow('Invalid rust selection matrix');

            // Rejects partial rust_proved_shards when rust is unselected.
            const incompleteProved = structuredClone(fullProved);
            incompleteProved.changed_areas.outputs.rust_proved_shards = JSON.stringify(['scan-cleanup-lib']);
            expect(() => requireWorkflowGates(incompleteProved, 'push')).toThrow('Invalid rust selection matrix');

            // Rejects unknown or duplicate rust_proved_shards names.
            const unknownProved = structuredClone(partialWithCatastrophe);
            unknownProved.changed_areas.outputs.rust_proved_shards = JSON.stringify(['scan-cleanup-lib', 'bogus-shard']);
            expect(() => requireWorkflowGates(unknownProved, 'push')).toThrow('Invalid rust selection matrix');

            const duplicateProved = structuredClone(partialWithCatastrophe);
            duplicateProved.changed_areas.outputs.rust_proved_shards = JSON.stringify(['scan-cleanup-lib', 'scan-cleanup-lib']);
            expect(() => requireWorkflowGates(duplicateProved, 'push')).toThrow('Invalid rust selection matrix');

            // Rejects non-empty rust_proved_shards on non-verified-tree PR runs.
            const prWithProved = makeNeeds(['native/scan-cleanup/src/lib.rs'], 'pull_request', false);
            prWithProved.changed_areas.outputs.rust_proved_shards = JSON.stringify(['scan-cleanup-lib']);
            expect(() => requireWorkflowGates(prWithProved, 'pull_request')).toThrow('Invalid rust selection matrix');

            // Rejects extra non-verified-tree jobs (e.g. lint) on verified tree.
            const extraJob = structuredClone(fullProved);
            extraJob.changed_areas.outputs.selected = JSON.stringify(['publication_policy', 'lint', 'build_wasm']);
            extraJob.lint = { result: 'success' };
            expect(() => requireWorkflowGates(extraJob, 'push')).toThrow('Incomplete changed-area job selection');

            // Rejects rust_catastrophe=true when scan_cleanup_catastrophe is omitted from selected on a verified tree.
            const missingCatastrophe = structuredClone(fullProved);
            missingCatastrophe.changed_areas.outputs.rust_catastrophe = 'true';
            expect(() => requireWorkflowGates(missingCatastrophe, 'push')).toThrow('Incomplete changed-area job selection');

            // Rejects non-boolean rust_catastrophe on a verified tree.
            const invalidCatastrophe = structuredClone(fullProved);
            invalidCatastrophe.changed_areas.outputs.rust_catastrophe = '';
            expect(() => requireWorkflowGates(invalidCatastrophe, 'push')).toThrow('Incomplete changed-area job selection');
        });

        it('passes the presentation selection from GITHUB_OUTPUT to the aggregate', () => {
            const root = mkdtempSync(join(tmpdir(), 'evb-changed-areas-output-'));
            try {
                const outputFile = join(root, 'github-output');
                const classified = spawnSync(process.execPath, [classifierPath, '--event=pull_request', `--file=${OPTIMIZE_PREVIEW}`], {
                    encoding: 'utf8',
                    env: { ...process.env, GITHUB_OUTPUT: outputFile },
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

            const classification = await runClassifierForRangeAsync(root, base, head, { event: 'pull_request', outputFile });

            expect(classification.files).toEqual(expect.arrayContaining([removedElectronTest, removedBrowserTest]));
            const expectedSplitBrowser = expandSplitBrowserIntegrationShards(ALL_BROWSER_SPECS);
            expect(readFileSync(outputFile, 'utf8').trim().split('\n')).toEqual([
                `selected=${JSON.stringify(BROWSER_AND_ELECTRON_JOBS.filter((job) => job !== 'android_build'))}`,
                'docs_only=false',
                'desktop_only=false',
                `desktop_focus=${JSON.stringify(lanesTable.CI_POLICY_MODE === 'desktop-focus')}`,
                'verified_tree=false',
                'wasm_cache_hit=false',
                `lanes=${JSON.stringify(expandElectronE2ELaneMatrix(['e2e-smoke']))}`,
                'selected_lanes=["e2e-smoke"]',
                `browser_specs=${JSON.stringify(ALL_BROWSER_SPECS)}`,
                'browser_shards=[1,2,3,4]',
                `browser_esbuild_shards=${JSON.stringify(expectedSplitBrowser.esbuild)}`,
                `browser_nuxt_shards=${JSON.stringify(expectedSplitBrowser.nuxt)}`,
                'packaged_smoke=false',
                'rust_crates=[]',
                'rust_shards=[]',
                'rust_proved_shards=[]',
                'rust_catastrophe=true',
                'desktop_crates=[]',
                'desktop_scope=none',
                'desktop_matrix=[]',
                'desktop_windows_exe=false',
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
            expect(classification.verifiedTree).toBe(false);
        } finally {
            await removeTemporaryDirectory(root);
        }
    });

    it('runs only unproven affected Rust shards and catastrophe oracle on verified-tree pushes and blocks reuse on workspace changes', () => {
        const fullShards = expandRustShardMatrix(true, []);
        const scanCleanupClosure = ['evb-engine', 'evb-scan-cleanup', 'evb-scan-job'];
        const scanCleanupShards = expandRustShardMatrix(true, scanCleanupClosure);
        const pdfPageOpsClosure = ['evb-engine', 'evb-pdf-page-ops', 'evb-scan-job'];
        const pdfPageOpsShards = expandRustShardMatrix(true, pdfPageOpsClosure);
        const pdfSearchClosure = ['evb-engine', 'evb-pdf-search'];
        const pdfSearchShards = expandRustShardMatrix(true, pdfSearchClosure);

        // Proving the exact affected scan-cleanup closure + catastrophe skips both rust and scan_cleanup_catastrophe.
        expect(
            classifyChangedFiles(['native/scan-cleanup/src/lib.rs'], {
                event: 'push',
                desktopFocus: false,
                verifiedTree: true,
                provedRust: { rustShards: scanCleanupShards, catastrophe: true },
            }),
        ).toMatchObject({
            selected: ['publication_policy', 'build_wasm'],
            rust_crates: scanCleanupClosure,
            rust_shards: [],
            rust_proved_shards: ['scan-cleanup-lib', 'scan-cleanup-suite', 'other'],
            rust_catastrophe: false,
            verifiedTree: true,
        });

        // Proving the closure without catastrophe skips rust and runs scan_cleanup_catastrophe.
        expect(
            classifyChangedFiles(['native/scan-cleanup/src/lib.rs'], {
                event: 'push',
                desktopFocus: false,
                verifiedTree: true,
                provedRust: { rustShards: scanCleanupShards, catastrophe: false },
            }),
        ).toMatchObject({
            selected: ['publication_policy', 'build_wasm', 'scan_cleanup_catastrophe'],
            rust_crates: scanCleanupClosure,
            rust_shards: [],
            rust_proved_shards: ['scan-cleanup-lib', 'scan-cleanup-suite', 'other'],
            rust_catastrophe: true,
        });

        // Partial scan-cleanup PR proof (missing `other` for evb-engine/evb-scan-job) runs only the missing shard.
        expect(
            classifyChangedFiles(['native/scan-cleanup/src/lib.rs'], {
                event: 'push',
                desktopFocus: false,
                verifiedTree: true,
                provedRust: { rustShards: scanCleanupShards.filter((s) => s.shard !== 'other'), catastrophe: true },
            }),
        ).toMatchObject({
            selected: ['publication_policy', 'build_wasm', 'rust'],
            rust_crates: scanCleanupClosure,
            rust_shards: scanCleanupShards.filter((s) => s.shard === 'other'),
            rust_proved_shards: ['scan-cleanup-lib', 'scan-cleanup-suite'],
            rust_catastrophe: false,
        });

        // Scoped pdf-page-ops closure proof skips both rust and catastrophe (evb-scan-cleanup is unaffected).
        expect(
            classifyChangedFiles(['native/pdf-page-ops/src/lib.rs'], {
                event: 'push',
                desktopFocus: false,
                verifiedTree: true,
                provedRust: { rustShards: pdfPageOpsShards, catastrophe: false },
            }),
        ).toMatchObject({
            selected: ['publication_policy', 'build_wasm'],
            rust_crates: pdfPageOpsClosure,
            rust_shards: [],
            rust_proved_shards: ['pdf-page-ops', 'other'],
            rust_catastrophe: false,
        });

        // Proving the exact pdf-search closure skips rust and catastrophe; a mismatched shard reruns the closure.
        expect(
            classifyChangedFiles(['native/pdf-search/src/lib.rs'], {
                event: 'push',
                desktopFocus: false,
                verifiedTree: true,
                provedRust: { rustShards: pdfSearchShards, catastrophe: false },
            }),
        ).toMatchObject({
            selected: ['publication_policy', 'build_wasm'],
            rust_crates: pdfSearchClosure,
            rust_shards: [],
            rust_proved_shards: ['other'],
            rust_catastrophe: false,
        });

        // A shard without workspace_checks: true does not satisfy required `other`.
        expect(
            classifyChangedFiles(['native/pdf-search/src/lib.rs'], {
                event: 'push',
                desktopFocus: false,
                verifiedTree: true,
                provedRust: {
                    rustShards: pdfSearchShards.map((s) => (s.shard === 'other' ? { ...s, workspace_checks: false } : s)),
                    catastrophe: false,
                },
            }),
        ).toMatchObject({
            selected: ['publication_policy', 'build_wasm', 'rust'],
            rust_crates: pdfSearchClosure,
            rust_shards: pdfSearchShards,
            rust_proved_shards: [],
            rust_catastrophe: false,
        });

        // Workspace/dependency files block BOTH Rust shard reuse and catastrophe reuse so main caches stay warm.
        for (const workspaceFile of [
            'native/Cargo.lock',
            'native/Cargo.toml',
            'rust-toolchain.toml',
            'native/.config/nextest.toml',
            'native/.cargo/config.toml',
        ]) {
            expect(
                classifyChangedFiles(['native/scan-cleanup/src/lib.rs', workspaceFile], {
                    event: 'push',
                    desktopFocus: false,
                    verifiedTree: true,
                    provedRust: { rustShards: fullShards, catastrophe: true },
                }),
                workspaceFile,
            ).toMatchObject({
                selected: ['publication_policy', 'build_wasm', 'rust', 'scan_cleanup_catastrophe'],
                rust_crates: [],
                rust_shards: fullShards,
                rust_proved_shards: [],
                rust_catastrophe: true,
            });
        }

        // CLI --proved-rust integration on verified-tree push (temp repo without Cargo.toml fails closed to full matrix)
        // and malformed JSON fail-closed fallback.
        const root = createTempRepository();
        try {
            writeFileSync(join(root, 'README.md'), '# Fixture\n');
            commitAll(root, 'add repository fixture');
            const rustFile = 'native/scan-cleanup/src/lib.rs';
            mkdirSync(resolve(root, rustFile, '..'), { recursive: true });
            writeFileSync(join(root, rustFile), 'pub const CLEANUP: bool = true;\n');
            const head = commitAll(root, 'change scan-cleanup');

            expect(
                runClassifierForRange(root, head, head, {
                    event: 'push',
                    provedRustJson: JSON.stringify({ rustShards: scanCleanupShards.filter((s) => s.shard !== 'other'), catastrophe: true }),
                }),
            ).toMatchObject({
                selected: ['publication_policy', 'rust'],
                rust_crates: [],
                rust_shards: fullShards.filter((s) => s.shard === 'pdf-page-ops' || s.shard === 'other'),
                rust_proved_shards: ['scan-cleanup-lib', 'scan-cleanup-suite'],
                rust_catastrophe: false,
                verifiedTree: true,
            });

            expect(
                runClassifierForRange(root, head, head, {
                    event: 'push',
                    provedRustJson: '{not-json',
                }),
            ).toMatchObject({
                selected: ['publication_policy', 'rust', 'scan_cleanup_catastrophe'],
                rust_crates: [],
                rust_shards: fullShards,
                rust_proved_shards: [],
                rust_catastrophe: true,
                verifiedTree: true,
            });
        } finally {
            removeTemporaryDirectorySync(root);
        }
    });

    it.concurrent('falls back to the full Rust suite for a verified merge when Cargo metadata is unavailable', async () => {
        const root = await createTempRepositoryAsync();
        try {
            writeFileSync(join(root, 'README.md'), '# Fixture\n');
            await commitAllAsync(root, 'add repository fixture');
            const rustFile = 'native/pdf-search/src/lib.rs';
            mkdirSync(resolve(root, rustFile, '..'), { recursive: true });
            writeFileSync(join(root, rustFile), 'pub const SEARCH: bool = true;\n');
            const head = await commitAllAsync(root, 'change a Rust leaf');

            expect(await runClassifierForRangeAsync(root, head, head, { event: 'push' })).toMatchObject({
                selected: ['publication_policy', 'rust', 'scan_cleanup_catastrophe'],
                verifiedTree: true,
                rust_crates: [],
                rust_catastrophe: true,
            });
            expect(await runClassifierForRangeAsync(root, head, head, { event: 'push', ref: 'refs/heads/main' })).toMatchObject({
                selected: ['publication_policy', 'rust', 'scan_cleanup_catastrophe'],
                verifiedTree: true,
                rust_crates: [],
                rust_catastrophe: true,
            });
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

        it('reuses a verified synthetic-merge main tree via exact-head-receipt.mjs and fails closed on mismatch or merge-rename coverage gaps', () => {
            const root = createTempRepository();
            const fakeBin = join(root, '.fake-bin');
            const writeReceiptZip = (zipPath: string, content: string) => {
                const stageDir = mkdtempSync(join(root, '.zip-stage-'));
                try {
                    const entryPath = join(stageDir, 'ci-exact-head-receipt.json');
                    writeFileSync(entryPath, content, 'utf8');
                    rmSync(zipPath, { force: true });
                    execFileSync('zip', ['-q', '-j', zipPath, entryPath]);
                } finally {
                    removeTemporaryDirectorySync(stageDir);
                }
            };
            try {
                mkdirSync(fakeBin, { recursive: true });
                mkdirSync(join(root, 'docs'), { recursive: true });
                writeFileSync(join(root, 'docs/base.md'), '# Base\n', 'utf8');
                const commonBase = commitAll(root, 'common base');

                runGit(root, ['checkout', '-b', 'pr-branch']);
                writeFileSync(join(root, 'docs/pr.md'), '# PR docs change\n', 'utf8');
                const prHead = commitAll(root, 'pr docs commit');

                runGit(root, ['checkout', '-']);
                writeFileSync(join(root, 'docs/main.md'), '# Main moved forward\n', 'utf8');
                const beforeSha = commitAll(root, 'main docs advance');

                runGit(root, ['merge', '--no-ff', prHead, '-m', 'Merge docs PR']);
                const headSha = runGit(root, ['rev-parse', 'HEAD']);
                const headTreeSha = runGit(root, ['rev-parse', 'HEAD^{tree}']);
                const prTreeSha = runGit(root, ['rev-parse', `${prHead}^{tree}`]);
                expect(headTreeSha).not.toBe(prTreeSha);
                expect(commonBase).not.toBe(beforeSha);

                const zipPath = join(fakeBin, 'receipt.zip');
                const ghStubPath = join(fakeBin, 'gh');
                const writeGhStub = (currentBefore: string, currentHead: string, currentPrHead: string) => {
                    writeFileSync(
                        ghStubPath,
                        `#!/usr/bin/env bash
set -euo pipefail
args="$*"
if [[ "$args" == *"actions/workflows/ci.yml/runs"* && "$args" == *"event=push"* ]]; then
  echo "${currentBefore}"
  exit 0
fi
if [[ "$args" == *"commits/${currentHead}/pulls"* ]]; then
  echo "1"
  exit 0
fi
if [[ "$args" == *"actions/workflows/ci.yml/runs"* && "$args" == *"head_sha=${currentPrHead}"* ]]; then
  echo "pull_request 77001 1"
  exit 0
fi
if [[ "$args" == *"actions/runs/77001/attempts/1/jobs"* && "$args" == *"--jq"* ]]; then
  echo "2"
  exit 0
fi
if [[ "$args" == *"actions/runs/77001/attempts/1/jobs"* ]]; then
  echo '{"jobs":[{"name":"Changed Area Detection (base:main)","conclusion":"success"},{"name":"gates_ok","conclusion":"success"}]}'
  exit 0
fi
if [[ "$args" == *"actions/runs/77001/artifacts"* ]]; then
  echo '{"artifacts":[{"id":9001,"name":"ci-exact-head-receipt-attempt-1","expired":false,"workflow_run":{"id":77001}}]}'
  exit 0
fi
if [[ "$args" == *"actions/runs/77001"* ]]; then
  echo '{"id":77001,"run_attempt":1,"status":"completed","conclusion":"success","event":"pull_request","head_sha":"${currentPrHead}","repository":{"id":55},"head_repository":{"id":55}}'
  exit 0
fi
if [[ "$args" == *"actions/artifacts/9001/zip"* ]]; then
  cat "${zipPath}"
  exit 0
fi
exit 1
`,
                        'utf8',
                    );
                    chmodSync(ghStubPath, 0o755);
                };
                writeGhStub(beforeSha, headSha, prHead);

                const receiptBase = {
                    schemaVersion: 1,
                    repository: 'evb0110/evb-viewer',
                    workflow: 'ci.yml',
                    event: 'pull_request',
                    baseRef: 'main',
                    baseSha: beforeSha,
                    prHeadSha: prHead,
                    testedCommitSha: 'f'.repeat(40),
                    testedTreeSha: headTreeSha,
                    runId: '77001',
                    runAttempt: '1',
                    gateMode: 'gates_ok',
                    nodeVersion: '26.13.0',
                    selectedJobs: ['publication_policy', 'lint'],
                    passedJobs: ['publication_policy', 'lint'],
                    lanes: [],
                    browserSpecs: [],
                    wasmProducerRunId: '',
                    wasmProducerAttempt: '',
                    createdAt: '2026-12-08T12:00:00.000Z',
                };
                const runWithStub = (currentBefore = beforeSha, currentHead = headSha) =>
                    spawnSync('bash', [pushDiffBasePath, currentBefore, currentHead, 'ci.yml'], {
                        cwd: root,
                        encoding: 'utf8',
                        env: {
                            ...process.env,
                            GITHUB_REPOSITORY: 'evb0110/evb-viewer',
                            GITHUB_REF_NAME: 'main',
                            PATH: `${fakeBin}:${process.env.PATH ?? ''}`,
                        },
                    });

                writeReceiptZip(zipPath, JSON.stringify(receiptBase));
                const okResult = runWithStub();
                expect(okResult.status, okResult.stderr).toBe(0);
                expect(okResult.stdout.trim()).toBe(headSha);

                // Fails closed to beforeSha when receipt is draft_gates instead of gates_ok.
                writeReceiptZip(zipPath, JSON.stringify({ ...receiptBase, gateMode: 'draft_gates' }));
                const draftResult = runWithStub();
                expect(draftResult.status, draftResult.stderr).toBe(0);
                expect(draftResult.stdout.trim()).toBe(beforeSha);

                // Fails closed to beforeSha when testedTreeSha differs from merged head tree.
                writeReceiptZip(zipPath, JSON.stringify({ ...receiptBase, testedTreeSha: prTreeSha }));
                const mismatchResult = runWithStub();
                expect(mismatchResult.status, mismatchResult.stderr).toBe(0);
                expect(mismatchResult.stdout.trim()).toBe(beforeSha);

                // Scoped single-browser-spec synthetic merge reuses the applicable PR gate when receipt covers that spec.
                mkdirSync(dirname(join(root, OPTIMIZE_BROWSER_SPEC)), { recursive: true });
                writeFileSync(join(root, OPTIMIZE_BROWSER_SPEC), 'export const v = 1;\n', 'utf8');
                commitAll(root, 'add scoped browser spec');

                runGit(root, ['checkout', '-b', 'pr-scoped-browser']);
                writeFileSync(join(root, OPTIMIZE_BROWSER_SPEC), 'export const v = 2;\n', 'utf8');
                const scopedPrHead = commitAll(root, 'update scoped browser spec');

                runGit(root, ['checkout', '-']);
                writeFileSync(join(root, 'docs/concurrent.md'), '# Concurrent main edit\n', 'utf8');
                const scopedBeforeSha = commitAll(root, 'concurrent main docs edit');

                runGit(root, ['merge', '--no-ff', scopedPrHead, '-m', 'Merge scoped browser PR']);
                const scopedHeadSha = runGit(root, ['rev-parse', 'HEAD']);
                const scopedHeadTreeSha = runGit(root, ['rev-parse', 'HEAD^{tree}']);
                writeGhStub(scopedBeforeSha, scopedHeadSha, scopedPrHead);
                writeReceiptZip(
                    zipPath,
                    JSON.stringify({
                        ...receiptBase,
                        baseSha: scopedBeforeSha,
                        prHeadSha: scopedPrHead,
                        testedTreeSha: scopedHeadTreeSha,
                        selectedJobs: ['publication_policy', 'lint', 'typecheck', 'unit_app', 'unit', 'build_wasm', 'browser_integration'],
                        passedJobs: ['publication_policy', 'lint', 'typecheck', 'unit_app', 'unit', 'build_wasm', 'browser_integration'],
                        lanes: [],
                        browserSpecs: [OPTIMIZE_BROWSER_SPEC],
                        wasmProducerRunId: '77001',
                        wasmProducerAttempt: '1',
                    }),
                );
                const scopedResult = runWithStub(scopedBeforeSha, scopedHeadSha);
                expect(scopedResult.status, scopedResult.stderr).toBe(0);
                expect(scopedResult.stdout.trim()).toBe(scopedHeadSha);

                // Real Git 3-way merge-rename: main moves an electron-only file into app/ while PR edits the old path.
                // Synthetic and merged trees match, but PR omitted browser_integration which push diff requires.
                const electronFile = 'electron/features/documents/main/sample.ts';
                const movedAppFile = 'app/sample.ts';
                mkdirSync(dirname(join(root, electronFile)), { recursive: true });
                writeFileSync(join(root, electronFile), 'export const value = 1;\nexport const extra = 2;\n', 'utf8');
                commitAll(root, 'add desktop-only sample');

                runGit(root, ['checkout', '-b', 'pr-rename-edit']);
                writeFileSync(join(root, electronFile), 'export const value = 1;\nexport const extra = 3;\n', 'utf8');
                const renamePrHead = commitAll(root, 'edit desktop-only sample');

                runGit(root, ['checkout', '-']);
                mkdirSync(dirname(join(root, movedAppFile)), { recursive: true });
                runGit(root, ['mv', electronFile, movedAppFile]);
                const renameBeforeSha = commitAll(root, 'move sample into app');

                runGit(root, ['merge', '--no-ff', renamePrHead, '-m', 'Merge rename PR']);
                const renameHeadSha = runGit(root, ['rev-parse', 'HEAD']);
                const renameHeadTreeSha = runGit(root, ['rev-parse', 'HEAD^{tree}']);
                writeGhStub(renameBeforeSha, renameHeadSha, renamePrHead);
                writeReceiptZip(
                    zipPath,
                    JSON.stringify({
                        ...receiptBase,
                        baseSha: renameBeforeSha,
                        prHeadSha: renamePrHead,
                        testedTreeSha: renameHeadTreeSha,
                        selectedJobs: [
                            'publication_policy',
                            'lint',
                            'typecheck',
                            'unit_app',
                            'unit',
                            'build_wasm',
                            'strict_build',
                            'native_pdf_integration',
                            'windows_atomic_pdf_replacement',
                            'electron_e2e',
                        ],
                        passedJobs: [
                            'publication_policy',
                            'lint',
                            'typecheck',
                            'unit_app',
                            'unit',
                            'build_wasm',
                            'strict_build',
                            'native_pdf_integration',
                            'windows_atomic_pdf_replacement',
                            'electron_e2e',
                        ],
                        lanes: ALL_LANES,
                        browserSpecs: [],
                        wasmProducerRunId: '77001',
                        wasmProducerAttempt: '1',
                    }),
                );
                const renameResult = runWithStub(renameBeforeSha, renameHeadSha);
                expect(renameResult.status, renameResult.stderr).toBe(0);
                expect(renameResult.stdout.trim()).toBe(renameBeforeSha);
            } finally {
                removeTemporaryDirectorySync(root);
            }
        });

        it('accepts single-parent squash merges via matching PR receipt, writes --proof-file on PR reuse, and falls back on mismatch or ambiguity', () => {
            const root = createTempRepository();
            const fakeBin = join(root, '.fake-bin');
            const writeReceiptZip = (zipPath: string, content: string) => {
                const stageDir = mkdtempSync(join(root, '.zip-stage-'));
                try {
                    const entryPath = join(stageDir, 'ci-exact-head-receipt.json');
                    writeFileSync(entryPath, content, 'utf8');
                    rmSync(zipPath, { force: true });
                    execFileSync('zip', ['-q', '-j', zipPath, entryPath]);
                } finally {
                    removeTemporaryDirectorySync(stageDir);
                }
            };
            try {
                mkdirSync(fakeBin, { recursive: true });
                mkdirSync(join(root, 'docs'), { recursive: true });
                writeFileSync(join(root, 'docs/base.md'), '# Base\n', 'utf8');
                const beforeSha = commitAll(root, 'base docs');

                // Single-parent squash merge commit on main; PR head SHA does not exist locally.
                writeFileSync(join(root, 'docs/squash.md'), '# Squash PR\n', 'utf8');
                const squashHeadSha = commitAll(root, 'squash PR into main');
                const squashHeadTreeSha = runGit(root, ['rev-parse', 'HEAD^{tree}']);
                const missingLocalPrHeadSha = 'a'.repeat(40);
                expect(spawnSync('git', ['rev-parse', '--verify', '--quiet', `${squashHeadSha}^2`], { cwd: root }).status).not.toBe(0);

                const zipPath = join(fakeBin, 'receipt.zip');
                const pullsPayloadPath = join(fakeBin, 'pulls-slurped.json');
                const ghStubPath = join(fakeBin, 'gh');
                const writeSquashGhStub = (runsLine: string) => {
                    writeFileSync(
                        ghStubPath,
                        `#!/usr/bin/env bash
set -euo pipefail
args="$*"
if [[ "$args" == *"actions/workflows/ci.yml/runs"* && "$args" == *"event=push"* ]]; then
  echo "${beforeSha}"
  exit 0
fi
if [[ "$args" == *"commits/${squashHeadSha}/pulls"* ]]; then
  if [[ "$args" == *"--slurp"* && "$args" == *"--jq"* ]]; then
    echo "cannot use --slurp with --jq" >&2
    exit 1
  fi
  cat "${pullsPayloadPath}"
  exit 0
fi
if [[ "$args" == *"actions/workflows/ci.yml/runs"* && "$args" == *"head_sha=${missingLocalPrHeadSha}"* ]]; then
  echo "${runsLine}"
  exit 0
fi
if [[ "$args" == *"actions/runs/88001/attempts/2/jobs"* && "$args" == *"--jq"* ]]; then
  echo "2"
  exit 0
fi
if [[ "$args" == *"actions/runs/88001/attempts/2/jobs"* ]]; then
  echo '{"jobs":[{"name":"Changed Area Detection (base:main)","conclusion":"success"},{"name":"gates_ok","conclusion":"success"}]}'
  exit 0
fi
if [[ "$args" == *"actions/runs/88001/artifacts"* ]]; then
  echo '{"artifacts":[{"id":9101,"name":"ci-exact-head-receipt-attempt-2","expired":false,"workflow_run":{"id":88001}}]}'
  exit 0
fi
if [[ "$args" == *"actions/runs/88001"* ]]; then
  echo '{"id":88001,"run_attempt":2,"status":"completed","conclusion":"success","event":"pull_request","head_sha":"${missingLocalPrHeadSha}","repository":{"id":55},"head_repository":{"id":55}}'
  exit 0
fi
if [[ "$args" == *"actions/artifacts/9101/zip"* ]]; then
  cat "${zipPath}"
  exit 0
fi
exit 1
`,
                        'utf8',
                    );
                    chmodSync(ghStubPath, 0o755);
                };
                writeSquashGhStub('pull_request 88001 2');

                const receiptV2 = {
                    schemaVersion: 2,
                    repository: 'evb0110/evb-viewer',
                    workflow: 'ci.yml',
                    event: 'pull_request',
                    baseRef: 'main',
                    baseSha: beforeSha,
                    prHeadSha: missingLocalPrHeadSha,
                    testedCommitSha: 'b'.repeat(40),
                    testedTreeSha: squashHeadTreeSha,
                    runId: '88001',
                    runAttempt: '2',
                    gateMode: 'gates_ok',
                    nodeVersion: '26.13.0',
                    selectedJobs: ['publication_policy', 'lint'],
                    passedJobs: ['publication_policy', 'lint'],
                    lanes: [],
                    browserSpecs: [],
                    rustShards: [],
                    wasmProducerRunId: '',
                    wasmProducerAttempt: '',
                    createdAt: '2026-12-11T12:00:00.000Z',
                };
                const proofFile = join(root, 'push-proof');
                const runSquash = (extraArgs: string[] = []) =>
                    spawnSync('bash', [pushDiffBasePath, ...extraArgs, beforeSha, squashHeadSha, 'ci.yml'], {
                        cwd: root,
                        encoding: 'utf8',
                        env: {
                            ...process.env,
                            GITHUB_REPOSITORY: 'evb0110/evb-viewer',
                            GITHUB_REF_NAME: 'main',
                            PATH: `${fakeBin}:${process.env.PATH ?? ''}`,
                        },
                    });

                // Multi-page slurped response with one matching PR on page 2 and unrelated PR on page 1.
                writeFileSync(
                    pullsPayloadPath,
                    JSON.stringify([
                        [
                            {
                                merged_at: '2026-12-10T10:00:00Z',
                                merge_commit_sha: '0'.repeat(40),
                                base: { ref: 'main' },
                                head: { sha: 'c'.repeat(40) },
                            },
                        ],
                        [
                            {
                                merged_at: '2026-12-11T12:00:00Z',
                                merge_commit_sha: squashHeadSha,
                                base: { ref: 'main' },
                                head: { sha: missingLocalPrHeadSha },
                            },
                        ],
                    ]),
                    'utf8',
                );
                writeReceiptZip(zipPath, JSON.stringify(receiptV2));

                const squashOk = runSquash(['--proof-file', proofFile]);
                expect(squashOk.status, squashOk.stderr).toBe(0);
                expect(squashOk.stdout.trim()).toBe(squashHeadSha);
                expect(readFileSync(proofFile, 'utf8').trim()).toBe(`88001 2 ${missingLocalPrHeadSha}`);

                // --ancestor-only stays unchanged and clears/skips the proof file.
                const ancestorOnly = runSquash(['--ancestor-only', '--proof-file', proofFile]);
                expect(ancestorOnly.status, ancestorOnly.stderr).toBe(0);
                expect(ancestorOnly.stdout.trim()).toBe(beforeSha);
                expect(existsSync(proofFile)).toBe(false);

                // Wrong testedTreeSha falls back to beforeSha and writes no proof file.
                writeReceiptZip(zipPath, JSON.stringify({ ...receiptV2, testedTreeSha: 'd'.repeat(40) }));
                const wrongTree = runSquash(['--proof-file', proofFile]);
                expect(wrongTree.status, wrongTree.stderr).toBe(0);
                expect(wrongTree.stdout.trim()).toBe(beforeSha);
                expect(existsSync(proofFile)).toBe(false);

                // Ambiguous 2 matching PRs fall back to beforeSha and write no proof file.
                writeReceiptZip(zipPath, JSON.stringify(receiptV2));
                writeFileSync(
                    pullsPayloadPath,
                    JSON.stringify([
                        [
                            {
                                merged_at: '2026-12-11T12:00:00Z',
                                merge_commit_sha: squashHeadSha,
                                base: { ref: 'main' },
                                head: { sha: missingLocalPrHeadSha },
                            },
                            {
                                merged_at: '2026-12-11T12:01:00Z',
                                merge_commit_sha: squashHeadSha,
                                base: { ref: 'main' },
                                head: { sha: 'e'.repeat(40) },
                            },
                        ],
                    ]),
                    'utf8',
                );
                const ambiguous = runSquash(['--proof-file', proofFile]);
                expect(ambiguous.status, ambiguous.stderr).toBe(0);
                expect(ambiguous.stdout.trim()).toBe(beforeSha);
                expect(existsSync(proofFile)).toBe(false);

                // Fast-forward 2-parent merge: PR run writes proof file, push run writes nothing.
                runGit(root, ['checkout', '-b', 'ff-pr']);
                writeFileSync(join(root, 'docs/ff.md'), '# FF PR\n', 'utf8');
                const ffPrHead = commitAll(root, 'ff pr commit');
                runGit(root, ['checkout', '-']);
                runGit(root, ['merge', '--no-ff', ffPrHead, '-m', 'Merge ff pr']);
                const ffMergeHead = runGit(root, ['rev-parse', 'HEAD']);

                const writeFfGhStub = (runsLine: string) => {
                    writeFileSync(
                        ghStubPath,
                        `#!/usr/bin/env bash
set -euo pipefail
args="$*"
if [[ "$args" == *"actions/workflows/ci.yml/runs"* && "$args" == *"event=push"* ]]; then
  echo "${squashHeadSha}"
  exit 0
fi
if [[ "$args" == *"commits/${ffMergeHead}/pulls"* ]]; then
  echo "1"
  exit 0
fi
if [[ "$args" == *"actions/workflows/ci.yml/runs"* && "$args" == *"head_sha=${ffPrHead}"* ]]; then
  echo "${runsLine}"
  exit 0
fi
if [[ "$args" == *"actions/runs/99001/attempts/1/jobs"* && "$args" == *"--jq"* ]]; then
  echo "2"
  exit 0
fi
exit 1
`,
                        'utf8',
                    );
                    chmodSync(ghStubPath, 0o755);
                };

                writeFfGhStub('pull_request 99001 1');
                const ffPrResult = spawnSync('bash', [pushDiffBasePath, '--proof-file', proofFile, squashHeadSha, ffMergeHead, 'ci.yml'], {
                    cwd: root,
                    encoding: 'utf8',
                    env: {
                        ...process.env,
                        GITHUB_REPOSITORY: 'evb0110/evb-viewer',
                        GITHUB_REF_NAME: 'main',
                        PATH: `${fakeBin}:${process.env.PATH ?? ''}`,
                    },
                });
                expect(ffPrResult.status, ffPrResult.stderr).toBe(0);
                expect(ffPrResult.stdout.trim()).toBe(ffMergeHead);
                expect(readFileSync(proofFile, 'utf8').trim()).toBe(`99001 1 ${ffPrHead}`);

                writeFfGhStub('push 99002 1');
                const ffPushResult = spawnSync(
                    'bash',
                    [pushDiffBasePath, '--proof-file', proofFile, squashHeadSha, ffMergeHead, 'ci.yml'],
                    {
                        cwd: root,
                        encoding: 'utf8',
                        env: {
                            ...process.env,
                            GITHUB_REPOSITORY: 'evb0110/evb-viewer',
                            GITHUB_REF_NAME: 'main',
                            PATH: `${fakeBin}:${process.env.PATH ?? ''}`,
                        },
                    },
                );
                expect(ffPushResult.status, ffPushResult.stderr).toBe(0);
                expect(ffPushResult.stdout.trim()).toBe(ffMergeHead);
                expect(existsSync(proofFile)).toBe(false);
            } finally {
                removeTemporaryDirectorySync(root);
            }
        });

        it('chains proofs across coalesced PR merges, writes only the last proof, and fails closed on intermediate Rust merges', () => {
            const root = createTempRepository();
            const fakeBin = mkdtempSync(join(tmpdir(), 'evb-chain-fake-bin-'));
            try {
                mkdirSync(join(root, 'docs'), { recursive: true });
                writeFileSync(join(root, 'docs/base.md'), '# Base\n', 'utf8');
                const greenBase = commitAll(root, 'green base');

                // Coalesced merge 1 (docs-only PR, main push run was cancelled).
                runGit(root, ['checkout', '-b', 'pr-one']);
                writeFileSync(join(root, 'docs/one.md'), '# PR 1\n', 'utf8');
                const prOneHead = commitAll(root, 'pr one');
                runGit(root, ['checkout', '-']);
                runGit(root, ['merge', '--no-ff', prOneHead, '-m', 'Merge PR 1']);
                const mergeOne = runGit(root, ['rev-parse', 'HEAD']);

                // Coalesced merge 2 (docs-only PR on top of merge 1).
                runGit(root, ['checkout', '-b', 'pr-two']);
                writeFileSync(join(root, 'docs/two.md'), '# PR 2\n', 'utf8');
                const prTwoHead = commitAll(root, 'pr two');
                runGit(root, ['checkout', '-']);
                runGit(root, ['merge', '--no-ff', prTwoHead, '-m', 'Merge PR 2']);
                const mergeTwo = runGit(root, ['rev-parse', 'HEAD']);

                const proofFile = join(fakeBin, 'chain-proof');
                const ghStubPath = join(fakeBin, 'gh');
                const writeChainStub = (passingPush: string, merges: Array<{ mergeSha: string; prHead: string; runId: string }>) => {
                    const pullCases = merges
                        .map((m) => `if [[ "$args" == *"commits/${m.mergeSha}/pulls"* ]]; then echo "1"; exit 0; fi`)
                        .join('\n');
                    const runCases = merges
                        .map((m) => `if [[ "$args" == *"head_sha=${m.prHead}"* ]]; then echo "pull_request ${m.runId} 1"; exit 0; fi`)
                        .join('\n');
                    const jobCases = merges
                        .map((m) => `if [[ "$args" == *"actions/runs/${m.runId}/attempts/1/jobs"* ]]; then echo "2"; exit 0; fi`)
                        .join('\n');
                    writeFileSync(
                        ghStubPath,
                        `#!/usr/bin/env bash
set -euo pipefail
args="$*"
if [[ "$args" == *"actions/workflows/ci.yml/runs"* && "$args" == *"event=push"* ]]; then
  echo "${passingPush}"
  exit 0
fi
${pullCases}
${runCases}
${jobCases}
exit 1
`,
                        'utf8',
                    );
                    chmodSync(ghStubPath, 0o755);
                };

                const runChain = (before: string, head: string) =>
                    spawnSync('bash', [pushDiffBasePath, '--proof-file', proofFile, before, head, 'ci.yml'], {
                        cwd: root,
                        encoding: 'utf8',
                        env: {
                            ...process.env,
                            GITHUB_REPOSITORY: 'evb0110/evb-viewer',
                            GITHUB_REF_NAME: 'main',
                            PATH: `${fakeBin}:${process.env.PATH ?? ''}`,
                        },
                    });

                writeChainStub(greenBase, [
                    { mergeSha: mergeOne, prHead: prOneHead, runId: '88001' },
                    { mergeSha: mergeTwo, prHead: prTwoHead, runId: '88002' },
                ]);
                const chained = runChain(mergeOne, mergeTwo);
                expect(chained.status, chained.stderr).toBe(0);
                expect(chained.stdout.trim()).toBe(mergeTwo);
                expect(readFileSync(proofFile, 'utf8').trim()).toBe(`88002 1 ${prTwoHead}`);

                // Fails closed to greenBase when an intermediate merge lacks proof.
                writeChainStub(greenBase, [{ mergeSha: mergeTwo, prHead: prTwoHead, runId: '88002' }]);
                const brokenLink = runChain(mergeOne, mergeTwo);
                expect(brokenLink.status, brokenLink.stderr).toBe(0);
                expect(brokenLink.stdout.trim()).toBe(greenBase);
                expect(existsSync(proofFile)).toBe(false);

                // Fails closed when an intermediate coalesced merge touched Rust.
                runGit(root, ['checkout', '-b', 'pr-rust']);
                mkdirSync(join(root, 'native/pdf-search/src'), { recursive: true });
                writeFileSync(join(root, 'native/pdf-search/src/lib.rs'), 'pub const X: u8 = 1;\n', 'utf8');
                const prRustHead = commitAll(root, 'pr rust');
                runGit(root, ['checkout', '-']);
                runGit(root, ['merge', '--no-ff', prRustHead, '-m', 'Merge Rust PR']);
                const mergeRust = runGit(root, ['rev-parse', 'HEAD']);

                runGit(root, ['checkout', '-b', 'pr-after-rust']);
                writeFileSync(join(root, 'docs/after-rust.md'), '# After Rust\n', 'utf8');
                const prAfterRustHead = commitAll(root, 'pr after rust');
                runGit(root, ['checkout', '-']);
                runGit(root, ['merge', '--no-ff', prAfterRustHead, '-m', 'Merge docs PR after Rust']);
                const mergeAfterRust = runGit(root, ['rev-parse', 'HEAD']);

                writeChainStub(mergeTwo, [
                    { mergeSha: mergeRust, prHead: prRustHead, runId: '88003' },
                    { mergeSha: mergeAfterRust, prHead: prAfterRustHead, runId: '88004' },
                ]);
                const rustIntermediate = runChain(mergeRust, mergeAfterRust);
                expect(rustIntermediate.status, rustIntermediate.stderr).toBe(0);
                expect(rustIntermediate.stdout.trim()).toBe(mergeTwo);
                expect(existsSync(proofFile)).toBe(false);

                // Prefix-advancing: proves earlier non-overlapping PR merges and stops at
                // the first overlapping merge (both overlapping desktop/ and overlapping app/),
                // so main tests only the unproved combined tail instead of re-running earlier PRs.
                runGit(root, ['checkout', '-b', 'pr-desktop-1']);
                mkdirSync(join(root, 'desktop/src'), { recursive: true });
                writeFileSync(join(root, 'desktop/src/a.rs'), 'pub const A: u8 = 1;\n', 'utf8');
                const prDesktop1Head = commitAll(root, 'pr desktop 1');
                runGit(root, ['checkout', '-']);
                runGit(root, ['merge', '--no-ff', prDesktop1Head, '-m', 'Merge desktop PR 1']);
                const mergeDesktop1 = runGit(root, ['rev-parse', 'HEAD']);

                // Second desktop PR branched BEFORE mergeDesktop1 (same-area overlap!).
                runGit(root, ['checkout', '-b', 'pr-desktop-2', mergeAfterRust]);
                mkdirSync(join(root, 'desktop/src'), { recursive: true });
                writeFileSync(join(root, 'desktop/src/b.rs'), 'pub const B: u8 = 2;\n', 'utf8');
                const prDesktop2Head = commitAll(root, 'pr desktop 2');
                runGit(root, ['checkout', '-']);
                runGit(root, ['merge', '--no-ff', prDesktop2Head, '-m', 'Merge overlapping desktop PR 2']);
                const mergeDesktop2 = runGit(root, ['rev-parse', 'HEAD']);

                writeChainStub(mergeAfterRust, [
                    { mergeSha: mergeDesktop1, prHead: prDesktop1Head, runId: '88005' },
                    { mergeSha: mergeDesktop2, prHead: prDesktop2Head, runId: '88006' },
                ]);
                const overlapDesktop = runChain(mergeDesktop1, mergeDesktop2);
                expect(overlapDesktop.status, overlapDesktop.stderr).toBe(0);
                // Advances past proved mergeDesktop1, stops at overlapping mergeDesktop2 so
                // main diffs mergeDesktop1..mergeDesktop2 (testing the combined desktop tree).
                expect(overlapDesktop.stdout.trim()).toBe(mergeDesktop1);
                expect(existsSync(proofFile)).toBe(false);

                // Same rule for app/: two overlapping app/ PRs must test the combined tree on main.
                runGit(root, ['checkout', '-b', 'pr-app-1']);
                mkdirSync(join(root, 'app'), { recursive: true });
                writeFileSync(join(root, 'app/one.ts'), 'export const ONE = 1;\n', 'utf8');
                const prApp1Head = commitAll(root, 'pr app 1');
                runGit(root, ['checkout', '-']);
                runGit(root, ['merge', '--no-ff', prApp1Head, '-m', 'Merge app PR 1']);
                const mergeApp1 = runGit(root, ['rev-parse', 'HEAD']);

                runGit(root, ['checkout', '-b', 'pr-app-2', mergeDesktop2]);
                mkdirSync(join(root, 'app'), { recursive: true });
                writeFileSync(join(root, 'app/two.ts'), 'export const TWO = 2;\n', 'utf8');
                const prApp2Head = commitAll(root, 'pr app 2');
                runGit(root, ['checkout', '-']);
                runGit(root, ['merge', '--no-ff', prApp2Head, '-m', 'Merge overlapping app PR 2']);
                const mergeApp2 = runGit(root, ['rev-parse', 'HEAD']);

                writeChainStub(mergeDesktop2, [
                    { mergeSha: mergeApp1, prHead: prApp1Head, runId: '88007' },
                    { mergeSha: mergeApp2, prHead: prApp2Head, runId: '88008' },
                ]);
                const overlapApp = runChain(mergeApp1, mergeApp2);
                expect(overlapApp.status, overlapApp.stderr).toBe(0);
                expect(overlapApp.stdout.trim()).toBe(mergeApp1);
                expect(existsSync(proofFile)).toBe(false);
            } finally {
                removeTemporaryDirectorySync(fakeBin);
                removeTemporaryDirectorySync(root);
            }
        });

        it('accepts strictly disjoint concurrent desktop/ and docs/ merges while failing closed on shared-domain or edited merges', () => {
            const root = createTempRepository();
            const fakeBin = mkdtempSync(join(tmpdir(), 'evb-disjoint-fake-bin-'));
            const writeReceiptZip = (zipPath: string, content: string) => {
                const stageDir = mkdtempSync(join(fakeBin, 'zip-stage-'));
                try {
                    const entryPath = join(stageDir, 'ci-exact-head-receipt.json');
                    writeFileSync(entryPath, content, 'utf8');
                    rmSync(zipPath, { force: true });
                    execFileSync('zip', ['-q', '-j', zipPath, entryPath]);
                } finally {
                    removeTemporaryDirectorySync(stageDir);
                }
            };
            try {
                mkdirSync(join(root, 'docs'), { recursive: true });
                mkdirSync(join(root, 'desktop/src'), { recursive: true });
                mkdirSync(join(root, 'packages/i18n-core'), { recursive: true });
                mkdirSync(dirname(join(root, OPTIMIZE_BROWSER_SPEC)), { recursive: true });
                writeFileSync(join(root, 'docs/base.md'), '# Base\n', 'utf8');
                writeFileSync(join(root, 'desktop/src/main.rs'), 'fn main() {}\n', 'utf8');
                writeFileSync(join(root, 'packages/i18n-core/index.ts'), 'export const LOCALE = "en";\n', 'utf8');
                writeFileSync(join(root, OPTIMIZE_BROWSER_SPEC), 'export const v = 1;\n', 'utf8');
                const m1 = commitAll(root, 'initial baseline');
                const defaultBranch = runGit(root, ['rev-parse', '--abbrev-ref', 'HEAD']);

                const zipPath = join(fakeBin, 'receipt.zip');
                const ghStubPath = join(fakeBin, 'gh');
                const writeDisjointGhStub = (currentBefore: string, currentHead: string, currentPrHead: string) => {
                    writeFileSync(
                        ghStubPath,
                        `#!/usr/bin/env bash
set -euo pipefail
args="$*"
if [[ "$args" == *"actions/workflows/ci.yml/runs"* && "$args" == *"event=push"* ]]; then
  echo "${currentBefore}"
  exit 0
fi
if [[ "$args" == *"commits/${currentHead}/pulls"* ]]; then
  echo "1"
  exit 0
fi
if [[ "$args" == *"actions/workflows/ci.yml/runs"* && "$args" == *"head_sha=${currentPrHead}"* ]]; then
  echo "pull_request 78001 1"
  exit 0
fi
if [[ "$args" == *"actions/runs/78001/attempts/1/jobs"* && "$args" == *"--jq"* ]]; then
  echo "2"
  exit 0
fi
if [[ "$args" == *"actions/runs/78001/attempts/1/jobs"* ]]; then
  echo '{"jobs":[{"name":"Changed Area Detection (base:main)","conclusion":"success"},{"name":"gates_ok","conclusion":"success"}]}'
  exit 0
fi
if [[ "$args" == *"actions/runs/78001/artifacts"* ]]; then
  echo '{"artifacts":[{"id":9201,"name":"ci-exact-head-receipt-attempt-1","expired":false,"workflow_run":{"id":78001}}]}'
  exit 0
fi
if [[ "$args" == *"actions/runs/78001"* ]]; then
  echo '{"id":78001,"run_attempt":1,"status":"completed","conclusion":"success","event":"pull_request","head_sha":"${currentPrHead}","repository":{"id":55},"head_repository":{"id":55}}'
  exit 0
fi
if [[ "$args" == *"actions/artifacts/9201/zip"* ]]; then
  cat "${zipPath}"
  exit 0
fi
exit 1
`,
                        'utf8',
                    );
                    chmodSync(ghStubPath, 0o755);
                };
                const runDisjoint = (currentBefore: string, currentHead: string) =>
                    spawnSync('bash', [pushDiffBasePath, currentBefore, currentHead, 'ci.yml'], {
                        cwd: root,
                        encoding: 'utf8',
                        env: {
                            ...process.env,
                            GITHUB_REPOSITORY: 'evb0110/evb-viewer',
                            GITHUB_REF_NAME: 'main',
                            PATH: `${fakeBin}:${process.env.PATH ?? ''}`,
                        },
                    });

                // Case 1: Concurrent desktop/ commit on main + browser test PR tested against m1 -> accepted!
                runGit(root, ['checkout', '-b', 'pr-browser-disjoint', m1]);
                writeFileSync(join(root, OPTIMIZE_BROWSER_SPEC), 'export const v = 2;\n', 'utf8');
                const prBrowserHead = commitAll(root, 'update browser spec');
                const prBrowserTree = runGit(root, ['rev-parse', `${prBrowserHead}^{tree}`]);

                runGit(root, ['checkout', defaultBranch]);
                writeFileSync(join(root, 'desktop/src/main.rs'), 'fn main() { /* concurrent desktop change */ }\n', 'utf8');
                const m2Desktop = commitAll(root, 'concurrent desktop commit');

                runGit(root, ['merge', '--no-ff', prBrowserHead, '-m', 'Merge browser PR after desktop']);
                const mergeDesktopAndBrowser = runGit(root, ['rev-parse', 'HEAD']);
                writeDisjointGhStub(m2Desktop, mergeDesktopAndBrowser, prBrowserHead);
                writeReceiptZip(
                    zipPath,
                    JSON.stringify({
                        schemaVersion: 2,
                        repository: 'evb0110/evb-viewer',
                        workflow: 'ci.yml',
                        event: 'pull_request',
                        baseRef: 'main',
                        baseSha: m1,
                        prHeadSha: prBrowserHead,
                        testedCommitSha: prBrowserHead,
                        testedTreeSha: prBrowserTree,
                        runId: '78001',
                        runAttempt: '1',
                        gateMode: 'gates_ok',
                        nodeVersion: '26.13.0',
                        selectedJobs: ['publication_policy', 'lint', 'typecheck', 'unit_app', 'unit', 'build_wasm', 'browser_integration'],
                        passedJobs: ['publication_policy', 'lint', 'typecheck', 'unit_app', 'unit', 'build_wasm', 'browser_integration'],
                        lanes: [],
                        browserSpecs: [OPTIMIZE_BROWSER_SPEC],
                        rustShards: [],
                        wasmProducerRunId: '',
                        wasmProducerAttempt: '',
                        createdAt: '2026-12-21T10:00:00.000Z',
                    }),
                );
                const desktopDisjointRes = runDisjoint(m2Desktop, mergeDesktopAndBrowser);
                expect(desktopDisjointRes.status, desktopDisjointRes.stderr).toBe(0);
                expect(desktopDisjointRes.stdout.trim()).toBe(mergeDesktopAndBrowser);

                // Case 2: Concurrent desktop/ commit + PR touching desktop input (packages/i18n-core/) -> fails closed!
                runGit(root, ['checkout', '-b', 'pr-i18n-input', m1]);
                writeFileSync(join(root, 'packages/i18n-core/index.ts'), 'export const LOCALE = "fr";\n', 'utf8');
                const prI18nHead = commitAll(root, 'update i18n-core');
                const prI18nTree = runGit(root, ['rev-parse', `${prI18nHead}^{tree}`]);

                runGit(root, ['checkout', defaultBranch]);
                runGit(root, ['reset', '--hard', m2Desktop]);
                runGit(root, ['merge', '--no-ff', prI18nHead, '-m', 'Merge i18n-core PR after desktop']);
                const mergeDesktopAndI18n = runGit(root, ['rev-parse', 'HEAD']);
                writeDisjointGhStub(m2Desktop, mergeDesktopAndI18n, prI18nHead);
                writeReceiptZip(
                    zipPath,
                    JSON.stringify({
                        schemaVersion: 2,
                        repository: 'evb0110/evb-viewer',
                        workflow: 'ci.yml',
                        event: 'pull_request',
                        baseRef: 'main',
                        baseSha: m1,
                        prHeadSha: prI18nHead,
                        testedCommitSha: prI18nHead,
                        testedTreeSha: prI18nTree,
                        runId: '78001',
                        runAttempt: '1',
                        gateMode: 'gates_ok',
                        nodeVersion: '26.13.0',
                        selectedJobs: ALL_JOBS,
                        passedJobs: ALL_JOBS,
                        lanes: ALL_LANES,
                        browserSpecs: ALL_BROWSER_SPECS,
                        rustShards: [],
                        wasmProducerRunId: '',
                        wasmProducerAttempt: '',
                        createdAt: '2026-12-21T10:00:00.000Z',
                    }),
                );
                const desktopInputOverlapRes = runDisjoint(m2Desktop, mergeDesktopAndI18n);
                expect(desktopInputOverlapRes.status, desktopInputOverlapRes.stderr).toBe(0);
                expect(desktopInputOverlapRes.stdout.trim()).toBe(m2Desktop);

                // Case 3: Concurrent docs/ commit on main + browser test PR -> accepted!
                runGit(root, ['checkout', defaultBranch]);
                runGit(root, ['reset', '--hard', m1]);
                writeFileSync(join(root, 'docs/concurrent-note.md'), '# Note\n', 'utf8');
                const m2Docs = commitAll(root, 'concurrent docs commit');
                runGit(root, ['merge', '--no-ff', prBrowserHead, '-m', 'Merge browser PR after docs']);
                const mergeDocsAndBrowser = runGit(root, ['rev-parse', 'HEAD']);
                writeDisjointGhStub(m2Docs, mergeDocsAndBrowser, prBrowserHead);
                writeReceiptZip(
                    zipPath,
                    JSON.stringify({
                        schemaVersion: 2,
                        repository: 'evb0110/evb-viewer',
                        workflow: 'ci.yml',
                        event: 'pull_request',
                        baseRef: 'main',
                        baseSha: m1,
                        prHeadSha: prBrowserHead,
                        testedCommitSha: prBrowserHead,
                        testedTreeSha: prBrowserTree,
                        runId: '78001',
                        runAttempt: '1',
                        gateMode: 'gates_ok',
                        nodeVersion: '26.13.0',
                        selectedJobs: ['publication_policy', 'lint', 'typecheck', 'unit_app', 'unit', 'build_wasm', 'browser_integration'],
                        passedJobs: ['publication_policy', 'lint', 'typecheck', 'unit_app', 'unit', 'build_wasm', 'browser_integration'],
                        lanes: [],
                        browserSpecs: [OPTIMIZE_BROWSER_SPEC],
                        rustShards: [],
                        wasmProducerRunId: '',
                        wasmProducerAttempt: '',
                        createdAt: '2026-12-21T10:00:00.000Z',
                    }),
                );
                const docsDisjointRes = runDisjoint(m2Docs, mergeDocsAndBrowser);
                expect(docsDisjointRes.status, docsDisjointRes.stderr).toBe(0);
                expect(docsDisjointRes.stdout.trim()).toBe(mergeDocsAndBrowser);

                // Case 4: Extra manual edit snuck into merge commit -> fails closed!
                runGit(root, ['checkout', defaultBranch]);
                runGit(root, ['reset', '--hard', m2Docs]);
                runGit(root, ['merge', '--no-ff', '--no-commit', prBrowserHead]);
                writeFileSync(join(root, 'docs/sneaky.md'), '# Sneaky\n', 'utf8');
                runGit(root, ['add', 'docs/sneaky.md']);
                runGit(root, ['commit', '-m', 'Edited merge commit']);
                const editedMerge = runGit(root, ['rev-parse', 'HEAD']);
                writeDisjointGhStub(m2Docs, editedMerge, prBrowserHead);
                const editedMergeRes = runDisjoint(m2Docs, editedMerge);
                expect(editedMergeRes.status, editedMergeRes.stderr).toBe(0);
                expect(editedMergeRes.stdout.trim()).toBe(m2Docs);
            } finally {
                removeTemporaryDirectorySync(fakeBin);
                removeTemporaryDirectorySync(root);
            }
        });

        it('refuses fast-forward PR reuse when a desktop PR only ran neutral Linux + Windows check so main runs full 3-OS + Windows exe', () => {
            const root = createTempRepository();
            const fakeBin = join(root, '.fake-bin');
            try {
                mkdirSync(fakeBin, { recursive: true });
                mkdirSync(join(root, 'desktop/src/assistant'), { recursive: true });
                writeFileSync(join(root, 'desktop/src/assistant/attachments.rs'), 'pub fn a() -> i32 { 1 }\n', 'utf8');
                const m1 = commitAll(root, 'base desktop');

                runGit(root, ['checkout', '-b', 'pr-neutral-desktop', m1]);
                writeFileSync(join(root, 'desktop/src/assistant/attachments.rs'), 'pub fn a() -> i32 { 2 }\n', 'utf8');
                const prHead = commitAll(root, 'neutral desktop edit');

                runGit(root, ['checkout', '-']);
                runGit(root, ['merge', '--no-ff', prHead, '-m', 'Merge neutral desktop PR']);
                const headSha = runGit(root, ['rev-parse', 'HEAD']);

                const ghStubPath = join(fakeBin, 'gh');
                const writeStub = (jobsJson: string) => {
                    writeFileSync(
                        ghStubPath,
                        `#!/usr/bin/env bash
set -euo pipefail
jq_expr=""
args=("$@")
for ((i=0; i<\${#args[@]}; i++)); do
  if [ "\${args[$i]}" = "--jq" ] && [ $((i + 1)) -lt \${#args[@]} ]; then
    jq_expr="\${args[$((i + 1))]}"
  fi
done
joined="$*"
if [[ "$joined" == *"actions/workflows/ci.yml/runs"* && "$joined" == *"event=push"* ]]; then
  echo "${m1}"
  exit 0
fi
if [[ "$joined" == *"commits/${headSha}/pulls"* ]]; then
  echo "1"
  exit 0
fi
if [[ "$joined" == *"actions/workflows/ci.yml/runs"* && "$joined" == *"head_sha=${prHead}"* ]]; then
  echo "pull_request 79001 1"
  exit 0
fi
if [[ "$joined" == *"actions/runs/79001/attempts/1/jobs"* ]]; then
  if [ -n "$jq_expr" ]; then
    jq -r "$jq_expr" <<< '${jobsJson}'
  else
    printf '%s\\n' '${jobsJson}'
  fi
  exit 0
fi
exit 1
`,
                        'utf8',
                    );
                    chmodSync(ghStubPath, 0o755);
                };

                const runCheck = (extraEnv: Record<string, string> = {}) =>
                    spawnSync('bash', [pushDiffBasePath, m1, headSha, 'ci.yml'], {
                        cwd: root,
                        encoding: 'utf8',
                        env: {
                            ...process.env,
                            GITHUB_REPOSITORY: 'evb0110/evb-viewer',
                            GITHUB_REF_NAME: 'main',
                            PATH: `${fakeBin}:${process.env.PATH ?? ''}`,
                            ...extraEnv,
                        },
                    });

                // Neutral PR (Linux full + Windows check only, no macOS / Windows full / Windows Exe):
                // - In full mode (EVB_CI_DESKTOP_FOCUS=false): refused so main runs full 3-OS + Windows Exe.
                // - In desktop-focus mode (D45): accepted because main push also runs neutral Linux + Windows check.
                writeStub(
                    JSON.stringify({
                        jobs: [
                            { name: 'Changed Area Detection (base:main)', conclusion: 'success' },
                            { name: 'gates_ok', conclusion: 'success' },
                            { name: 'Desktop Native (x86_64-unknown-linux-gnu)', conclusion: 'success' },
                            { name: 'Desktop Native Check (x86_64-pc-windows-msvc)', conclusion: 'success' },
                        ],
                    }),
                );
                const partialFullModeRes = runCheck({ EVB_CI_DESKTOP_FOCUS: 'false' });
                expect(partialFullModeRes.status, partialFullModeRes.stderr).toBe(0);
                expect(partialFullModeRes.stdout.trim()).toBe(m1);

                const partialFocusModeRes = runCheck({ EVB_CI_DESKTOP_FOCUS: 'true' });
                expect(partialFocusModeRes.status, partialFocusModeRes.stderr).toBe(0);
                expect(partialFocusModeRes.stdout.trim()).toBe(headSha);

                // Neutral PR with split Linux Tests + Clippy & Fmt + Windows Check:
                // - In full mode: refused; in desktop-focus mode: accepted.
                // - If only one of Tests or Clippy & Fmt passed: refused even in desktop-focus mode.
                writeStub(
                    JSON.stringify({
                        jobs: [
                            { name: 'Changed Area Detection (base:main)', conclusion: 'success' },
                            { name: 'gates_ok', conclusion: 'success' },
                            { name: 'Desktop Native Tests (x86_64-unknown-linux-gnu)', conclusion: 'success' },
                            { name: 'Desktop Native Clippy & Fmt (x86_64-unknown-linux-gnu)', conclusion: 'success' },
                            { name: 'Desktop Native Check (x86_64-pc-windows-msvc)', conclusion: 'success' },
                        ],
                    }),
                );
                const splitFocusModeRes = runCheck({ EVB_CI_DESKTOP_FOCUS: 'true' });
                expect(splitFocusModeRes.status, splitFocusModeRes.stderr).toBe(0);
                expect(splitFocusModeRes.stdout.trim()).toBe(headSha);

                writeStub(
                    JSON.stringify({
                        jobs: [
                            { name: 'Changed Area Detection (base:main)', conclusion: 'success' },
                            { name: 'gates_ok', conclusion: 'success' },
                            { name: 'Desktop Native Tests (x86_64-unknown-linux-gnu)', conclusion: 'success' },
                            { name: 'Desktop Native Check (x86_64-pc-windows-msvc)', conclusion: 'success' },
                        ],
                    }),
                );
                const missingClippyRes = runCheck({ EVB_CI_DESKTOP_FOCUS: 'true' });
                expect(missingClippyRes.status, missingClippyRes.stderr).toBe(0);
                expect(missingClippyRes.stdout.trim()).toBe(m1);

                // Full 3-OS (split Linux + macOS + Windows) + Windows Exe PR -> accepted in full mode as well!
                writeStub(
                    JSON.stringify({
                        jobs: [
                            { name: 'Changed Area Detection (base:main)', conclusion: 'success' },
                            { name: 'gates_ok', conclusion: 'success' },
                            { name: 'Desktop Native Tests (x86_64-unknown-linux-gnu)', conclusion: 'success' },
                            { name: 'Desktop Native Clippy & Fmt (x86_64-unknown-linux-gnu)', conclusion: 'success' },
                            { name: 'Desktop Native (aarch64-apple-darwin)', conclusion: 'success' },
                            { name: 'Desktop Native (x86_64-pc-windows-msvc)', conclusion: 'success' },
                            { name: 'Desktop Native Windows Exe', conclusion: 'success' },
                        ],
                    }),
                );
                const fullRes = runCheck({ EVB_CI_DESKTOP_FOCUS: 'false' });
                expect(fullRes.status, fullRes.stderr).toBe(0);
                expect(fullRes.stdout.trim()).toBe(headSha);
            } finally {
                removeTemporaryDirectorySync(fakeBin);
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
                    exclude: ('exclude' in project.test! ? (project.test!.exclude ?? []) : []) as string[],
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

        it('scopes per-push native/** edits to Rust + policy under DESKTOP_FOCUS while preserving Android/web/Electron on their own sources and daily full schedule runs', () => {
            const prFocus = { event: 'pull_request', desktopFocus: true, readFile: () => 'fn helper() {}' };
            const mainFocus = { event: 'push', ref: 'refs/heads/main', desktopFocus: true, readFile: () => 'fn helper() {}' };

            // Fixture list: pure native/** edits (engine, crates, Cargo.lock, rust-toolchain)
            // run Rust (+ catastrophe when scan-cleanup affected) and publication_policy only.
            for (const nativeFile of [
                'native/evb-engine/src/main.rs',
                'native/pdf-page-ops/src/incremental.rs',
                'native/Cargo.lock',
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
                expect(mainResult.desktopFocus, nativeFile).toBe(true);
                expect(mainResult.selected, nativeFile).toEqual(['publication_policy', 'rust', 'scan_cleanup_catastrophe']);
            }

            // Combined desktop/** + native/** keeps platform-neutral scoping on both PR and main under D45 desktop-focus,
            // while platform-sensitive desktop files (or full mode) escalate to full 3-OS + Windows exe.
            const combinedPr = classifyChangedFiles(['desktop/src/viewer.rs', 'native/pdf-page-ops/src/incremental.rs'], prFocus);
            expect(combinedPr.selected).toEqual(['publication_policy', 'rust', 'desktop_native']);
            expect(combinedPr.desktop_scope).toBe('neutral');
            expect(combinedPr.desktop_windows_exe).toBe(false);

            const combinedMain = classifyChangedFiles(['desktop/src/viewer.rs', 'native/pdf-page-ops/src/incremental.rs'], mainFocus);
            expect(combinedMain.selected).toEqual(['publication_policy', 'rust', 'desktop_native', 'scan_cleanup_catastrophe']);
            expect(combinedMain.desktop_scope).toBe('neutral');
            expect(combinedMain.desktop_windows_exe).toBe(false);

            const combinedPlatformMain = classifyChangedFiles(
                ['desktop/vendor/gpui_platform_windows/src/lib.rs', 'native/pdf-page-ops/src/incremental.rs'],
                mainFocus,
            );
            expect(combinedPlatformMain.desktop_scope).toBe('full');
            expect(combinedPlatformMain.desktop_windows_exe).toBe(true);

            // Mixed native/** + touched TS script runs lint/typecheck/unit + rust without dragging in Android/web/Electron.
            const mixedNativeTs = classifyChangedFiles(['native/scan-job/src/lib.rs', 'scripts/verify.mjs'], prFocus);
            expect(mixedNativeTs.selected).toEqual(
                expect.arrayContaining(['publication_policy', 'lint', 'typecheck', 'unit_app', 'unit', 'rust']),
            );
            expect(mixedNativeTs.selected).not.toContain('electron_e2e');
            expect(mixedNativeTs.selected).not.toContain('browser_integration');
            expect(mixedNativeTs.selected).not.toContain('scan_cleanup_oracles');
            expect(mixedNativeTs.selected).not.toContain('android_build');

            // Android, web/renderer, and Electron still run when their own sources change.
            for (const androidFile of ['android/app/build.gradle', '.github/actions/setup-android/action.yml']) {
                const androidRes = classifyChangedFiles([androidFile], prFocus);
                expect(androidRes.selected, androidFile).toEqual(expect.arrayContaining(['build_wasm', 'android_build', 'android_e2e']));
            }
            expect(classifyChangedFiles(['app/app.vue'], prFocus).selected).toEqual(
                expect.arrayContaining(['strict_build', 'electron_e2e', 'browser_integration']),
            );
            expect(classifyChangedFiles(['app/app.vue'], prFocus).selected).not.toContain('android_build');
            expect(classifyChangedFiles(['electron/main.ts'], prFocus).selected).toEqual(
                expect.arrayContaining(['strict_build', 'electron_e2e']),
            );
            expect(classifyChangedFiles(['electron/main.ts'], prFocus).selected).not.toContain('android_build');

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
                expect(full.desktop_scope).toBe('full');
                expect(full.desktop_windows_exe).toBe(true);
            }

            // Verified-tree main push for native/** skips build_wasm under DESKTOP_FOCUS.
            const verifiedNative = classifyChangedFiles(['native/pdf-page-ops/src/incremental.rs'], {
                event: 'push',
                ref: 'refs/heads/main',
                desktopFocus: true,
                verifiedTree: true,
                provedRust: {
                    rustShards: classifyChangedFiles(['native/pdf-page-ops/src/incremental.rs'], prFocus).rust_shards,
                    catastrophe: false,
                },
            });
            expect(verifiedNative.selected).toEqual(['publication_policy']);

            // requireWorkflowGates accepts native-only DESKTOP_FOCUS and rejects DESKTOP_FOCUS on schedule.
            const nativeFocusPr = classifyChangedFiles(['native/pdf-page-ops/src/incremental.rs'], prFocus);
            const focusOutputs = {
                selected: JSON.stringify(nativeFocusPr.selected),
                verified_tree: 'false',
                docs_only: 'false',
                desktop_only: 'false',
                desktop_focus: 'true',
                lanes: '[]',
                browser_specs: '[]',
                browser_esbuild_shards: '[]',
                browser_nuxt_shards: '[]',
                rust_crates: JSON.stringify(nativeFocusPr.rust_crates),
                rust_shards: JSON.stringify(nativeFocusPr.rust_shards),
                rust_proved_shards: '[]',
                rust_catastrophe: String(nativeFocusPr.rust_catastrophe),
                desktop_crates: '[]',
                desktop_scope: 'none',
                desktop_windows_exe: 'false',
                desktop_matrix: '[]',
                wasm_cache_hit: 'false',
                native_cache_hit: 'false',
            };
            const skippedNeeds = Object.fromEntries(
                [
                    'build_wasm',
                    'build_native_linux',
                    'lint',
                    'typecheck',
                    'unit_app',
                    'unit',
                    'desktop_native',
                    'desktop_native_windows_exe',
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
            // Current repository: desktop/tests/startup.rs is Linux-only.
            const realDesktopDir = resolve(process.cwd(), 'desktop');
            expect(needsDesktopIntegrationTestsForOs(realDesktopDir, 'Linux')).toBe(true);
            expect(needsDesktopIntegrationTestsForOs(realDesktopDir, 'macOS')).toBe(false);
            expect(needsDesktopIntegrationTestsForOs(realDesktopDir, 'Windows')).toBe(false);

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

            expect(lanesTable.selectBreakpointJobs('desktop-focus')).toEqual([
                'linux_package_dry_run',
                'macos_desktop_native',
                'windows_desktop_exe',
                'windows_desktop_native',
            ]);
            expect(lanesTable.selectReleaseGateRequirements('stable', 'desktop-focus').requireFullCi).toBe(true);
            expect(lanesTable.selectReleaseGateRequirements('stable', 'full').requireFullCi).toBe(false);
            expect(lanesTable.selectReleaseGateRequirements('nightly-next', 'desktop-focus').requirePlatformBreakpoint).toBe(true);
        });

        it('maps fixture changed-path lists to expected lanes across PR, main push, breakpoint, daily schedule, and release triggers', () => {
            const neutralCode = 'pub fn pure_ui() -> i32 { 42 }\n';
            const files: Record<string, string | null> = {
                'desktop/src/ui/panel.rs': neutralCode,
                'desktop/src/win_only.rs': '#[cfg(windows)]\npub fn w() {}\n',
                'desktop/src/mac_only.rs': '#[cfg(target_os = "macos")]\npub fn m() {}\n',
            };
            const readFixture = (file: string) => (file in files ? files[file]! : null);

            // 1. Neutral desktop edit on PR and main push -> Linux full + Windows check only; macOS/Windows tests/exe deferred to breakpoint.
            for (const event of ['pull_request', 'push'] as const) {
                const res = classifyChangedFiles(['desktop/src/ui/panel.rs'], {
                    event,
                    desktopFocus: true,
                    readFile: readFixture,
                });
                expect(res.selected, event).toEqual(['publication_policy', 'desktop_native']);
                expect(res.desktop_scope, event).toBe('neutral');
                expect(res.desktop_windows_exe, event).toBe(false);
                expect(expandDesktopNativeMatrix(true, res.desktop_scope).map((e) => e.label)).toEqual([
                    'Desktop Native Tests (x86_64-unknown-linux-gnu)',
                    'Desktop Native Clippy & Fmt (x86_64-unknown-linux-gnu)',
                    'Desktop Native Check (x86_64-pc-windows-msvc)',
                ]);
            }

            // 2. Every platform-sensitive file class escalates to full 3-OS + Windows exe per push (PR & main).
            for (const sensitivePath of [
                'desktop/src/win_only.rs',
                'desktop/src/mac_only.rs',
                'desktop/vendor/gpui_platform_windows/src/window.rs',
                'desktop/Cargo.toml',
                'desktop/Cargo.lock',
                'desktop/rust-toolchain.toml',
                'desktop/scripts/hosted-macos/Window.swift',
                'desktop/scripts/package.mjs',
                'desktop/scripts/package-windows.mjs',
                'desktop/scripts/windows-dll-policy.mjs',
                'desktop/scripts/build-report.mjs',
            ]) {
                for (const event of ['pull_request', 'push'] as const) {
                    const res = classifyChangedFiles([sensitivePath], {
                        event,
                        desktopFocus: true,
                        readFile: readFixture,
                    });
                    expect(res.desktop_scope, `${event}:${sensitivePath}`).toBe('full');
                    expect(res.desktop_windows_exe, `${event}:${sensitivePath}`).toBe(true);
                }
            }

            // 3. Workflow edits fail open to full CI + full 3-OS desktop.
            const wfRes = classifyChangedFiles(['.github/workflows/platform-breakpoint.yml'], {
                event: 'pull_request',
                desktopFocus: true,
                readFile: readFixture,
            });
            expect(wfRes.selected).toEqual(ALL_JOBS);
            expect(wfRes.desktop_scope).toBe('full');
            expect(wfRes.desktop_windows_exe).toBe(true);

            // 4. Readable GitHub Step Summary lists running lanes and deferred tiers.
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
                expect(ciSummary).toContain('Deferred to later tiers');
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

        it('yields only doomed main push runs after a required job fails and a newer main push is queued', async () => {
            const baseJobs = [
                { name: 'Publication Policy', status: 'completed', conclusion: 'success' },
                { name: 'Changed Area Detection', status: 'completed', conclusion: 'success' },
                { name: 'Browser Integration (UI 1/4)', status: 'completed', conclusion: 'failure' },
                { name: 'Android Build', status: 'in_progress', conclusion: null },
                { name: 'Yield superseded failed main run', status: 'in_progress', conclusion: null },
            ];
            const queuedNewer = [
                { id: 200, status: 'pending', event: 'push', head_branch: 'main' },
                { id: 100, status: 'in_progress', event: 'push', head_branch: 'main' },
            ];

            // Never runs on pull_request, schedule, or non-main branches.
            expect(
                evaluateSupersededMainYield({
                    eventName: 'pull_request',
                    ref: 'refs/heads/main',
                    currentRunId: 100,
                    jobs: baseJobs,
                    mainPushRuns: queuedNewer,
                }),
            ).toEqual({ action: 'stop', reason: 'not_main_push' });
            expect(
                evaluateSupersededMainYield({
                    eventName: 'schedule',
                    ref: 'refs/heads/main',
                    currentRunId: 100,
                    jobs: baseJobs,
                    mainPushRuns: queuedNewer,
                }),
            ).toEqual({ action: 'stop', reason: 'not_main_push' });
            expect(
                evaluateSupersededMainYield({
                    eventName: 'push',
                    ref: 'refs/heads/feature',
                    currentRunId: 100,
                    jobs: baseJobs,
                    mainPushRuns: queuedNewer,
                }),
            ).toEqual({ action: 'stop', reason: 'not_main_push' });

            // Never yields a healthy in-progress main push even when a newer run is queued.
            expect(
                evaluateSupersededMainYield({
                    eventName: 'push',
                    ref: 'refs/heads/main',
                    currentRunId: 100,
                    jobs: baseJobs.map((j) => (j.name === 'Browser Integration (UI 1/4)' ? { ...j, conclusion: 'success' } : j)),
                    mainPushRuns: queuedNewer,
                }),
            ).toEqual({ action: 'wait', reason: 'healthy_in_progress', failedJobs: [] });

            // Never yields a failed main push when nothing newer is queued (preserves full diagnostics for latest main).
            expect(
                evaluateSupersededMainYield({
                    eventName: 'push',
                    ref: 'refs/heads/main',
                    currentRunId: 100,
                    jobs: baseJobs,
                    mainPushRuns: [{ id: 100, status: 'in_progress', event: 'push', head_branch: 'main' }],
                }),
            ).toEqual({
                action: 'wait',
                reason: 'failed_but_latest_main',
                failedJobs: ['Browser Integration (UI 1/4)'],
            });

            // Yields only after a required job has recorded failure AND a newer main push is queued.
            expect(
                evaluateSupersededMainYield({
                    eventName: 'push',
                    ref: 'refs/heads/main',
                    currentRunId: 100,
                    jobs: baseJobs,
                    mainPushRuns: queuedNewer,
                }),
            ).toEqual({
                action: 'yield',
                reason: 'failed_and_superseded',
                failedJobs: ['Browser Integration (UI 1/4)'],
                supersededByRunId: 200,
            });

            // Watcher loop cancels exactly once after failure + queued newer run, and stays quiet on API errors.
            let poll = 0;
            let now = 0;
            const cancelled: number[] = [];
            const res = await watchAndYieldSupersededMain({
                repo: 'evb0110/evb-viewer',
                eventName: 'push',
                ref: 'refs/heads/main',
                currentRunId: 100,
                pollIntervalMs: 1000,
                maxWatchMs: 10_000,
                nowFn: () => now,
                sleepFn: async (ms) => {
                    now += ms;
                },
                apiJson: (endpoint) => {
                    if (endpoint.includes('/jobs')) {
                        poll++;
                        if (poll === 1) {
                            throw new Error('transient 502');
                        }
                        return { jobs: baseJobs };
                    }
                    return { workflow_runs: poll >= 3 ? queuedNewer : [queuedNewer[1]] };
                },
                cancelRun: (_repo, runId) => {
                    cancelled.push(runId);
                },
                stderr: { write: () => true },
            });
            expect(res).toEqual({
                yielded: true,
                reason: 'failed_and_superseded',
                failedJobs: ['Browser Integration (UI 1/4)'],
                supersededByRunId: 200,
            });
            expect(cancelled).toEqual([100]);

            // Workflow invariant: yield_superseded_main runs ONLY on push to refs/heads/main and is isolated from gates_ok.
            const ciDoc = parseYaml(readFileSync(resolve(process.cwd(), '.github/workflows/ci.yml'), 'utf8')) as {
                jobs: Record<string, { if?: string; needs?: string | string[]; permissions?: Record<string, string> }>;
            };
            expect(ciDoc.jobs.yield_superseded_main?.if).toContain("github.event_name == 'push'");
            expect(ciDoc.jobs.yield_superseded_main?.if).toContain("github.ref == 'refs/heads/main'");
            expect(ciDoc.jobs.yield_superseded_main?.permissions).toEqual({ actions: 'write', contents: 'read' });
            expect(ciDoc.jobs.gates_ok?.needs).not.toContain('yield_superseded_main');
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
