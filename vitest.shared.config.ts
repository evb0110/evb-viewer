import { existsSync, readFileSync, statSync } from 'node:fs';
import path from 'node:path';
import type { TestProjectConfiguration } from 'vitest/config';
import {
    ThreadsPoolWorker,
    type PoolOptions,
    type PoolRunnerInitializer,
    type PoolTask,
    type ReportedHookContext,
    type Reporter,
    type TestCase,
    type TestModule,
    type TestRunEndReason,
    type TestSuite,
} from 'vitest/node';
import AutoImport from 'unplugin-auto-import/vite';
import Vue from '@vitejs/plugin-vue';
import { vitestResolveAlias } from './scripts/vitestResolveAlias.ts';
import { listNightlyElectronE2ELanes, listRequiredElectronE2ELanes } from './scripts/electron-e2e-lanes.mjs';
import { resolveHostResourceBudget } from './scripts/lib/host-resource-budget.mjs';
import { selectUnitAppShardFiles, UNIT_APP_TEST_PATTERN } from './scripts/lib/unit-app-shards.mjs';

const hostResourceBudget = resolveHostResourceBudget();
export const defaultVitestMaxWorkers = hostResourceBudget.vitestMaxWorkers;

export interface IProgressReporterOptions {
    label?: string;
    now?: () => number;
    write?: (chunk: string) => void;
    maxActiveEntries?: number;
}

const DEFAULT_MAX_ACTIVE_ENTRIES = 10;
const PROGRESS_SIGNAL_NAMES: readonly NodeJS.Signals[] = ['SIGINT', 'SIGTERM'];

function formatProgressPrefix(rawLabel: string | undefined): string {
    const trimmed = rawLabel?.trim() ?? '';
    if (!trimmed) {
        return '';
    }
    return trimmed.startsWith('[') && trimmed.endsWith(']') ? `${trimmed} ` : `[${trimmed}] `;
}

interface IActiveHookEntry {
    moduleId: string;
    ownerKey: string;
    hookName: string;
    startedAt: number;
}

function getHookOwner(hook: ReportedHookContext): { moduleId: string; ownerKey: string } {
    if (hook.entity.type === 'module') {
        return {
            moduleId: hook.entity.relativeModuleId,
            ownerKey: hook.entity.relativeModuleId,
        };
    }
    return {
        moduleId: hook.entity.module.relativeModuleId,
        ownerKey: `${hook.entity.module.relativeModuleId} > ${hook.entity.fullName}`,
    };
}

function formatHookKey(hook: ReportedHookContext): string {
    return `${getHookOwner(hook).ownerKey} [${hook.name}]`;
}

function hasTimeoutError(errors: readonly { message?: unknown }[] | undefined): boolean {
    return Boolean(errors?.some((error) => typeof error?.message === 'string' && /timed out/iu.test(error.message)));
}

// The supervised browser CLI and headless Electron E2E runner add this reporter
// to verbose results for piped CI logs and active-test timeout diagnostics.
export default class BrowserIntegrationProgressReporter implements Reporter {
    private readonly activeModules = new Map<string, number>();
    private readonly activeHooks = new Map<string, IActiveHookEntry>();
    private readonly activeTests = new Map<string, number>();
    private readonly now: () => number;
    private readonly write: (chunk: string) => void;
    private readonly maxActiveEntries: number;
    private readonly explicitLabel: string | undefined;
    private signalListeners: Array<{ signal: NodeJS.Signals; listener: () => void }> = [];

    constructor(options: IProgressReporterOptions = {}) {
        this.explicitLabel = options.label;
        this.now = options.now ?? (() => Date.now());
        this.write = options.write ?? ((chunk) => process.stdout.write(chunk));
        this.maxActiveEntries = options.maxActiveEntries ?? DEFAULT_MAX_ACTIVE_ENTRIES;
    }

    private get prefix(): string {
        return formatProgressPrefix(this.explicitLabel ?? process.env.EVB_PROGRESS_LABEL);
    }

    private emit(line: string): void {
        this.write(`${this.prefix}${line}\n`);
    }

    onInit(): void {
        this.detachSignalListeners();
        for (const signal of PROGRESS_SIGNAL_NAMES) {
            const listener = () => {
                this.reportActiveSnapshot(signal);
            };
            process.on(signal, listener);
            this.signalListeners.push({ signal, listener });
        }
    }

    onTestRunEnd(modules: readonly TestModule[], _errors: readonly unknown[], reason: TestRunEndReason): void {
        this.detachSignalListeners();
        this.activeTests.clear();
        this.activeHooks.clear();
        this.activeModules.clear();

        if (reason === 'passed' && process.env.EVB_REQUIRE_PASS_PER_FILE === '1') {
            const empty = modules.filter((file) => file.children.allTests('passed').next().done);
            if (empty.length) {
                throw new Error(`No passing tests in required files: ${empty.map((file) => file.relativeModuleId).join(', ')}`);
            }
        }
    }

    onProcessTimeout(): void {
        this.reportActiveSnapshot('process timeout');
    }

    onTestModuleStart(testModule: TestModule): void {
        this.activeModules.set(testModule.relativeModuleId, this.now());
        this.emit(`[file started] ${testModule.relativeModuleId}`);
    }

    onHookStart(hook: ReportedHookContext): void {
        const { moduleId, ownerKey } = getHookOwner(hook);
        this.activeHooks.set(formatHookKey(hook), {
            hookName: hook.name,
            moduleId,
            ownerKey,
            startedAt: this.now(),
        });
    }

    onHookEnd(hook: ReportedHookContext): void {
        this.activeHooks.delete(formatHookKey(hook));
    }

    private clearHooksForTest(moduleId: string, testKey: string): void {
        for (const [hookKey, entry] of this.activeHooks) {
            if (entry.moduleId === moduleId && entry.ownerKey === testKey) {
                this.activeHooks.delete(hookKey);
            }
        }
    }

    private clearHooksForSuite(moduleId: string, suiteKey: string): void {
        for (const [hookKey, entry] of this.activeHooks) {
            if (entry.moduleId === moduleId && entry.ownerKey === suiteKey) {
                this.activeHooks.delete(hookKey);
            }
        }
    }

    private clearHooksForModule(moduleId: string): void {
        for (const [hookKey, entry] of this.activeHooks) {
            if (entry.moduleId === moduleId) {
                this.activeHooks.delete(hookKey);
            }
        }
    }

    onTestCaseReady(test: TestCase): void {
        if (test.options.mode === 'run' || test.options.mode === 'only') {
            const key = `${test.module.relativeModuleId} > ${test.fullName}`;
            this.activeTests.set(key, this.now());
            this.emit(`[test started] ${key}`);
        }
    }

    onTestCaseResult(test: TestCase): void {
        const moduleId = test.module.relativeModuleId;
        const key = `${moduleId} > ${test.fullName}`;
        const startedAt = this.activeTests.get(key);
        const result = test.result();
        if (result.state === 'failed' && hasTimeoutError(result.errors)) {
            this.reportActiveSnapshot('test/hook timeout');
        }
        this.activeTests.delete(key);
        this.clearHooksForTest(moduleId, key);
        if (startedAt !== undefined || test.options.mode === 'run' || test.options.mode === 'only') {
            const diagnosticDuration = test.diagnostic()?.duration;
            const durationMs =
                typeof diagnosticDuration === 'number' && Number.isFinite(diagnosticDuration)
                    ? diagnosticDuration
                    : startedAt === undefined
                      ? 0
                      : Math.max(0, this.now() - startedAt);
            this.emit(`[test finished] ${key} [${result.state}] (${(durationMs / 1000).toFixed(3)}s)`);
        }
    }

    onTestSuiteResult(testSuite: TestSuite): void {
        const moduleId = testSuite.module.relativeModuleId;
        const suiteKey = `${moduleId} > ${testSuite.fullName}`;
        if (hasTimeoutError(testSuite.errors())) {
            this.reportActiveSnapshot('suite hook timeout');
        }
        this.clearHooksForSuite(moduleId, suiteKey);
    }

    onTestModuleEnd(testModule: TestModule): void {
        if (hasTimeoutError(testModule.errors())) {
            this.reportActiveSnapshot('module hook timeout');
        }
        this.activeModules.delete(testModule.relativeModuleId);
        this.clearHooksForModule(testModule.relativeModuleId);
        const { duration } = testModule.diagnostic();
        this.emit(`[file finished] ${testModule.relativeModuleId} (${(duration / 1000).toFixed(3)}s)`);
    }

    formatActiveSnapshot(reason: string): string {
        const currentTime = this.now();
        const entries: string[] = [];
        const appendCategory = (kind: string, map: Map<string, number>) => {
            for (const [name, startedAt] of map) {
                const elapsedSeconds = (Math.max(0, currentTime - startedAt) / 1000).toFixed(1);
                entries.push(`${kind}: ${name} (${elapsedSeconds}s)`);
            }
        };
        appendCategory('test', this.activeTests);
        for (const [name, entry] of this.activeHooks) {
            const elapsedSeconds = (Math.max(0, currentTime - entry.startedAt) / 1000).toFixed(1);
            entries.push(`hook: ${name} (${elapsedSeconds}s)`);
        }
        appendCategory('file', this.activeModules);

        if (entries.length === 0) {
            return `${this.prefix}[timeout/signal active] (${reason}) none`;
        }
        const shown = entries.slice(0, this.maxActiveEntries);
        const omittedCount = entries.length - shown.length;
        const suffix = omittedCount > 0 ? `; ... (+${omittedCount} more)` : '';
        return `${this.prefix}[timeout/signal active] (${reason}) ${shown.join('; ')}${suffix}`;
    }

    reportActiveSnapshot(reason: string): void {
        this.write(`${this.formatActiveSnapshot(reason)}\n`);
    }

    private detachSignalListeners(): void {
        for (const { signal, listener } of this.signalListeners) {
            process.off(signal, listener);
        }
        this.signalListeners = [];
    }
}

const vitestResolveConfig = { alias: vitestResolveAlias };

const desktopWasmPinsSetup = 'tests/setupDesktopWasmPins.ts';
const unitTestSetupFiles = ['tests/setup.ts', desktopWasmPinsSetup];
const appUnitTestSetupFiles = [...unitTestSetupFiles, 'tests/setupApp.ts'];
export const unitSlowTestThresholdMs = 300;
export const electronE2ETeardownTimeoutMs = 30_000;

const vitestProjectNames = {
    unitCore: 'unit-core',
    unitApp: 'unit-app',
    unitElectron: 'unit-electron',
    unitScripts: 'unit-scripts',
    unitPolicy: 'unit-policy',
    browserIntegration: 'browser-integration',
    integrationWasm: 'integration-wasm',
    nativeIntegration: 'native-integration',
    electronBundleStaticIntegrity: 'electron-bundle-static-integrity',
} as const;

const electronBundleStaticIntegrityTestFiles = ['tests/unit/electron/bundleIntegrity.test.ts'];
const browserIntegrationTestFiles = ['tests/integration/browser/**/*.test.ts'];
const unitPolicyTestFiles = ['tests/unit/scripts/*Policy.test.ts'];
const unitAppTestFiles =
    process.env.EVB_UNIT_APP_SHARD !== undefined ? selectUnitAppShardFiles(process.env.EVB_UNIT_APP_SHARD) : [UNIT_APP_TEST_PATTERN];

function createUnitAutoImportPlugin() {
    return AutoImport({
        imports: ['vue'],
        // The toast store keeps Nuxt app state; component tests stub it as a
        // global, as they do the other Nuxt-provided composables.
        dirs: ['app/composables/**', '!app/composables/useToast.ts'],
    });
}

const NEEDS_ISOLATION_PATTERN =
    /\b(?:vi\.(?:mock|doMock|unmock|doUnmock|resetModules|importActual|importMock|stubGlobal|stubEnv|unstubAllGlobals|unstubAllEnvs|useFakeTimers)\s*\(|process\.chdir\s*\(|Object\.defineProperty\s*\(\s*(?:globalThis|global|window|document|navigator|process)\b|process\.env\.[A-Za-z0-9_]+\s*=|\bdelete\s+process\.env\.)/u;
const LOCAL_TEST_IMPORT_PATTERN =
    /\b(?:import|export)\s+(?!type\b)(?:[^'"]*?\s+from\s+)?['"]((?:\.\.?\/|@tests\/)[^'"]+)['"]|\bimport\s*\(\s*['"]((?:\.\.?\/|@tests\/)[^'"]+)['"]\s*\)/gu;
const TESTS_ROOT = path.resolve(import.meta.dirname, 'tests');
const RESOLVE_EXTENSIONS = ['', '.ts', '.mts', '.js', '.mjs', '/index.ts', '/index.js'] as const;
const SELECTIVE_ISOLATION_POOL_NAME = 'selective-isolation-threads';
const fileIsolationCache = new Map<string, boolean>();

function resolveLocalTestImport(importerPath: string, specifier: string): string | null {
    const base = specifier.startsWith('@tests/')
        ? path.resolve(TESTS_ROOT, specifier.slice('@tests/'.length))
        : path.resolve(path.dirname(importerPath), specifier);
    for (const ext of RESOLVE_EXTENSIONS) {
        const candidate = `${base}${ext}`;
        if (!existsSync(candidate)) {
            continue;
        }
        try {
            if (statSync(candidate).isFile()) {
                return candidate;
            }
        } catch {
            // Try next extension candidate.
        }
    }
    return null;
}

function isUnderTestsRoot(filepath: string): boolean {
    const relative = path.relative(TESTS_ROOT, path.resolve(filepath));
    return relative !== '' && !relative.startsWith('..') && !path.isAbsolute(relative);
}

export function fileRequiresIsolation(filepath: string | undefined, visited = new Set<string>()): boolean {
    if (!filepath) {
        return true;
    }
    const resolvedPath = path.resolve(filepath);
    if (visited.has(resolvedPath)) {
        return false;
    }
    const isRoot = visited.size === 0;
    visited.add(resolvedPath);
    let source: string;
    let cacheKey: string;
    try {
        cacheKey = `${resolvedPath}:${String(statSync(resolvedPath).mtimeMs)}`;
        const cached = fileIsolationCache.get(cacheKey);
        if (cached !== undefined) {
            return cached;
        }
        source = readFileSync(resolvedPath, 'utf8');
    } catch {
        return true;
    }
    let isolated = NEEDS_ISOLATION_PATTERN.test(source);
    if (!isolated) {
        for (const match of source.matchAll(LOCAL_TEST_IMPORT_PATTERN)) {
            const specifier = match[1] ?? match[2];
            if (!specifier) {
                continue;
            }
            const target = resolveLocalTestImport(resolvedPath, specifier);
            if (target && isUnderTestsRoot(target) && fileRequiresIsolation(target, visited)) {
                isolated = true;
                break;
            }
        }
    }
    if (isRoot) {
        fileIsolationCache.set(cacheKey, isolated);
    }
    return isolated;
}

function taskRequiresIsolation(files: readonly { filepath?: string }[] | undefined): boolean {
    return !files || files.length === 0 || files.some((file) => fileRequiresIsolation(file.filepath));
}

class SelectiveIsolationThreadsPoolWorker extends ThreadsPoolWorker {
    override readonly name = SELECTIVE_ISOLATION_POOL_NAME;
    private readonly environmentName: string;
    private dirty = false;

    constructor(options: PoolOptions) {
        super(options);
        this.environmentName = options.environment.name;
    }

    override send(message: unknown): void {
        const files = (message as { context?: { files?: readonly { filepath?: string }[] } } | null)?.context?.files;
        if (files && taskRequiresIsolation(files)) {
            this.dirty = true;
        }
        super.send(message as Parameters<ThreadsPoolWorker['send']>[0]);
    }

    canReuse(task: PoolTask): boolean {
        if (this.dirty) {
            return false;
        }
        if (task.context.environment.name !== this.environmentName) {
            return false;
        }
        return !taskRequiresIsolation(task.context.files);
    }
}

const selectiveIsolationThreadsPool: PoolRunnerInitializer = {
    name: SELECTIVE_ISOLATION_POOL_NAME,
    createPoolWorker(options) {
        return new SelectiveIsolationThreadsPoolWorker(options);
    },
};

function createUnitTestProject(
    name: string,
    include: string[],
    {
        autoImport = false,
        vueComponents = false,
        exclude = [],
        setupFiles,
        // Policy specs run process-changing CLI checks in child processes.
        isolate = name !== vitestProjectNames.unitPolicy,
        pool,
        fileParallelism,
        maxWorkers,
        groupOrder,
        env,
    }: {
        autoImport?: boolean;
        vueComponents?: boolean;
        exclude?: string[];
        setupFiles?: string[];
        isolate?: boolean;
        pool?: 'forks' | 'threads' | PoolRunnerInitializer;
        fileParallelism?: boolean;
        maxWorkers?: number;
        groupOrder?: number;
        env?: Record<string, string>;
    } = {},
) {
    const sourceRunImageCombine = (
        [vitestProjectNames.integrationWasm, vitestProjectNames.nativeIntegration, vitestProjectNames.unitElectron] as readonly string[]
    ).includes(name);
    const cliMaxWorkersArg = process.argv.find((arg) => arg.startsWith('--maxWorkers=') || arg.startsWith('--max-workers='));
    const cliMaxWorkersIndex = process.argv.findIndex((arg) => arg === '--maxWorkers' || arg === '--max-workers');
    const explicitCliMaxWorkers = cliMaxWorkersArg
        ? cliMaxWorkersArg.slice(cliMaxWorkersArg.indexOf('=') + 1)
        : cliMaxWorkersIndex !== -1
          ? process.argv[cliMaxWorkersIndex + 1]
          : undefined;
    const effectiveDefaultSingleWorker =
        explicitCliMaxWorkers === undefined &&
        (process.env.VITEST_MAX_WORKERS === '1' || (process.env.VITEST_MAX_WORKERS === undefined && defaultVitestMaxWorkers === 1));
    const singleWorkerCliRequested =
        explicitCliMaxWorkers === '1' || process.argv.includes('--no-file-parallelism') || effectiveDefaultSingleWorker;
    const useSelectiveIsolation =
        isolate &&
        pool === undefined &&
        fileParallelism !== false &&
        maxWorkers !== 1 &&
        !singleWorkerCliRequested &&
        (name === vitestProjectNames.unitCore ||
            name === vitestProjectNames.unitApp ||
            name === vitestProjectNames.unitElectron ||
            name === vitestProjectNames.unitScripts);
    const effectivePool = useSelectiveIsolation
        ? selectiveIsolationThreadsPool
        : (pool ?? (name.startsWith('unit-') ? ('threads' as const) : undefined));
    const effectiveIsolate = useSelectiveIsolation ? false : isolate;
    const resolvedExclude = [...electronBundleStaticIntegrityTestFiles, ...exclude];
    return {
        plugins: [...(vueComponents ? [Vue()] : []), ...(autoImport ? [createUnitAutoImportPlugin()] : [])],
        resolve: vitestResolveConfig,
        test: {
            name,
            include,
            exclude: resolvedExclude,
            globals: false,
            fsModuleCache: true,
            isolate: effectiveIsolate,
            ...(effectivePool === undefined ? {} : { pool: effectivePool }),
            ...(fileParallelism === undefined ? {} : { fileParallelism }),
            ...(maxWorkers === undefined ? {} : { maxWorkers }),
            ...(groupOrder === undefined ? {} : { sequence: { groupOrder } }),
            ...(env === undefined ? {} : { env }),
            // Timeouts catch hangs; they are not speed budgets. Each limit sits
            // several times above the slowest passing test of its layer on a
            // loaded CI runner, so runner noise cannot fail a correct test.
            ...(name === vitestProjectNames.browserIntegration || name === vitestProjectNames.nativeIntegration
                ? {
                      testTimeout: 120_000,
                      hookTimeout: 180_000,
                  }
                : {
                      testTimeout: 30_000,
                      hookTimeout: 60_000,
                  }),
            ...(name === vitestProjectNames.browserIntegration
                ? {
                      expect: { poll: { timeout: 15_000 } },
                      globalSetup: ['scripts/run-browser-integration.mjs'],
                  }
                : {}),
            ...(sourceRunImageCombine
                ? {
                      globalSetup:
                          name === vitestProjectNames.unitElectron
                              ? ['tests/setupUnitElectronGlobal.ts', 'tests/helpers/stageImageCombineWorkers.ts']
                              : ['tests/helpers/stageImageCombineWorkers.ts'],
                  }
                : {}),
            setupFiles: [
                ...(setupFiles ?? unitTestSetupFiles),
                ...(sourceRunImageCombine ? ['tests/helpers/useStagedImageCombineWorkers.ts'] : []),
            ],
        },
    } satisfies TestProjectConfiguration;
}

function createBundleIntegrityTestProject() {
    return {
        resolve: vitestResolveConfig,
        test: {
            name: vitestProjectNames.electronBundleStaticIntegrity,
            include: electronBundleStaticIntegrityTestFiles,
            globals: false,
            setupFiles: unitTestSetupFiles,
        },
    } satisfies TestProjectConfiguration;
}

function createElectronE2ETestProject({ name, directory }: { name: string; directory: string }) {
    // A required lane runs two files at once on Linux CI, where every worker
    // owns a private X server (workerXvfbSetup.ts); on macOS concurrent apps
    // would share one clipboard and focus. Nightly lanes hold wall-clock
    // budgets on very large documents, so they always run one file at a time.
    const maxWorkers = directory.includes('/nightly/')
        ? 1
        : Math.max(
              1,
              Math.trunc(
                  Number(
                      process.env.EVB_E2E_MAX_WORKERS ||
                          (process.env.CI && process.platform === 'linux' ? hostResourceBudget.electronE2EMaxWorkers : 1),
                  ),
              ) || 1,
          );
    return {
        resolve: vitestResolveConfig,
        test: {
            name,
            include: [`${directory}/*.e2e.test.ts`],
            globalSetup: ['tests/e2e/electron/globalSetup.ts'],
            setupFiles: ['tests/e2e/electron/helpers/workerXvfbSetup.ts', desktopWasmPinsSetup],
            globals: false,
            pool: 'forks',
            fileParallelism: maxWorkers > 1,
            maxWorkers,
            // Retry only session/fixture infrastructure failures, never an
            // assertion or user-flow failure.
            retry: process.env.CI
                ? {
                      condition: /\[INFRA\]/u,
                      count: 2,
                  }
                : 0,
            testTimeout: 300_000,
            hookTimeout: 300_000,
            expect: { poll: { timeout: 30_000 } },
            sequence: { concurrent: false },
        },
    } satisfies TestProjectConfiguration;
}

export const vitestProjects = [
    createUnitTestProject(
        vitestProjectNames.unitCore,
        [
            'tests/unit/contracts/**/*.test.ts',
            'tests/unit/helpers/**/*.test.ts',
            'tests/unit/i18n/**/*.test.ts',
            'tests/unit/packages/**/*.test.ts',
            'tests/unit/pdf/**/*.test.ts',
            'tests/unit/pdf-core/**/*.test.ts',
            'tests/unit/pdf-viewer/**/*.test.ts',
            'tests/unit/server/**/*.test.ts',
        ],
        // Most unit-core specs are pure and share workers via selective isolation,
        // while specs that mock modules or mutate globals run in isolated workers.
        { autoImport: true },
    ),
    createUnitTestProject(vitestProjectNames.integrationWasm, ['tests/integration/wasm/**/*.test.ts'], {
        // Default worker parallelism is safe alongside unit-electron and unit-scripts.
    }),
    // This lane also needs external PDF oracles and the desktop build. nativePdfSearch
    // uses dist-electron/pdf-text-worker.js; ocrRasterCutoverHiddenElectron also needs
    // resources/tesseract/tessdata from the separately staged OCR archive.
    createUnitTestProject(vitestProjectNames.nativeIntegration, ['tests/integration/native/**/*.test.ts'], {
        setupFiles:
            process.platform === 'linux' ? ['tests/e2e/electron/helpers/workerXvfbSetup.ts', ...unitTestSetupFiles] : unitTestSetupFiles,
        ...(process.platform === 'linux' ? { env: { EVB_E2E_PER_WORKER_XVFB: '1', EVB_E2E_SKIP_PAGE_OPS_TEST_LANE: '1' } } : {}),
        pool: 'forks',
        fileParallelism: hostResourceBudget.nativeIntegrationMaxWorkers > 1,
        maxWorkers: hostResourceBudget.nativeIntegrationMaxWorkers,
        groupOrder: 2,
    }),
    createUnitTestProject(vitestProjectNames.browserIntegration, browserIntegrationTestFiles, {
        // Nuxt builds the app served to browsers. Vitest only loads the Node-side specs.
        setupFiles: unitTestSetupFiles,
    }),
    createUnitTestProject(vitestProjectNames.unitApp, unitAppTestFiles, {
        autoImport: true,
        vueComponents: true,
        setupFiles: appUnitTestSetupFiles,
    }),
    createUnitTestProject(vitestProjectNames.unitElectron, ['tests/unit/e2e/**/*.test.ts', 'tests/unit/electron/**/*.test.ts']),
    createUnitTestProject(vitestProjectNames.unitScripts, ['tests/unit/scripts/**/*.test.ts'], { exclude: [...unitPolicyTestFiles] }),
    createUnitTestProject(vitestProjectNames.unitPolicy, unitPolicyTestFiles),
    createBundleIntegrityTestProject(),
    ...[...listRequiredElectronE2ELanes(), ...listNightlyElectronE2ELanes()].map(createElectronE2ETestProject),
] satisfies TestProjectConfiguration[];
