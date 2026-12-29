#!/usr/bin/env node

import { execFileSync, spawn } from 'node:child_process';
import { existsSync, readdirSync, statSync } from 'node:fs';
import path from 'node:path';
import process from 'node:process';
import { fileURLToPath } from 'node:url';
import { CHANCE_TEST_FILE_PATTERN } from './check-chance-tests.mjs';
import { getChangedFiles, selectLocalPrelandChecks } from './ci/classify-changed-areas.mjs';
import { resolveHostResourceBudget } from './lib/host-resource-budget.mjs';
import { resolveNuxtTypecheckRun } from './run-nuxt-typecheck.mjs';

const OXLINT_BASE_TARGETS = [
    'app',
    'electron',
    'packages',
    'scripts',
    'server',
    'tests',
    'landing',
    'vitest.config.ts',
    'vitest.shared.config.ts',
    'oxlint-plugin-invariants.mjs',
    '.dependency-cruiser.cjs',
    'nuxt.config.ts',
];
const OXLINT_FLAGS = ['--deny-warnings', '--report-unused-disable-directives'];
const OXLINT_ARGS = ['exec', 'oxlint', ...OXLINT_BASE_TARGETS, ...OXLINT_FLAGS];

const OXLINT_SCOPED_FILE_PATTERN =
    /^(?:(?:app|electron|packages|scripts|server|tests|landing)\/.*\.(?:js|cjs|mjs|jsx|ts|cts|mts|tsx|vue)|vitest\.config\.ts|vitest\.shared\.config\.ts|oxlint-plugin-invariants\.mjs|\.dependency-cruiser\.cjs|nuxt\.config\.ts)$/u;
const OXLINT_FULL_TRIGGER_PATTERN =
    /^(?:\.oxlintrc\.json|oxlint-plugin-invariants\.mjs|package\.json|nuxt\.config\.ts|vitest.*\.ts|\.dependency-cruiser\.cjs|tsconfig.*\.json)$/u;
const DOCS_FILE_PATTERN = /^(?:docs\/.*|.*\.md)$/u;
const NATIVE_RUST_FILE_PATTERN = /^(?:native\/.*|rust-toolchain\.toml)$/u;
const DESKTOP_RUST_FILE_PATTERN = /^desktop\/.*/u;
// The classifier answers these with every CI lane. Cargo reads none of them.
const JS_DEPENDENCY_FILE_PATTERN = /^(?:package\.json|pnpm-lock\.yaml|pnpm-workspace\.yaml|patches\/.*)$/u;
// Rust under native/ embeds only the data, Rust and generated files of packages/contracts.
const TS_CONTRACT_FILE_PATTERN = /^packages\/contracts\/(?!.*\.generated\.ts$).*\.(?:ts|mjs)$/u;
const TYPECHECK_TRIGGER_PATTERN =
    /^(?:(?:app|electron|packages|scripts|server|tests|landing|types)\/.*|.*tsconfig.*\.json|nuxt\.config\.ts|package\.json|pnpm-lock\.yaml|vitest.*\.ts)$/u;
const WASM_INPUT_FILE_PATTERN =
    /^(?:native\/.*|packages\/contracts\/annotationFontCoverage\.json|public\/fonts\/annotation\/.*|scripts\/.*wasm.*|scripts\/desktop-wasm-manifest\.json|rust-toolchain\.toml)$/u;
// The generated map is written only once every WASM file is staged, so a partial cache restore still builds the rest.
const WASM_STAGED_SENTINELS = [
    'public/wasm/evb-engine.wasm',
    'public/wasm/evb-engine-threads.wasm',
    'app/platform/browser/browserWasmAssets.generated.json',
];

const DEPCRUISE_EXT_PATTERN = /\.(?:ts|tsx|mts|cts|js|mjs|cjs|vue)$/u;
const STYLELINT_FILE_PATTERN = /^(?:app|landing\/app)\/.*\.(?:vue|css)$/u;
const PRETTIER_FILE_PATTERN = /\.(?:js|cjs|mjs|jsx|ts|cts|mts|tsx|vue|css|json|jsonc)$/u;
const UNIT_APP_FULL_TRIGGER_PATTERN = /^(?:vitest.*\.ts|tests\/setup.*\.ts|nuxt\.config\.ts|package\.json)$/u;
const LANDING_SCOPE_PREFIXES = [
    'landing/',
    'packages/contracts/',
    'packages/i18n-core/',
    'packages/release-selection/',
    'packages/usage-analytics/',
];

/**
 * @typedef {{
 *   name: string,
 *   command: string,
 *   args: string[],
 *   env?: Record<string, string>,
 *   group?: string,
 * }} IVerifyStep
 */

/**
 * @typedef {{
 *   base: string | null,
 *   full: boolean,
 *   noTests: boolean,
 *   json: boolean,
 * }} IVerifyArgs
 */

/**
 * @typedef {{
 *   files: string[] | null,
 *   mergeBase: string | null,
 *   full: boolean,
 *   noTests: boolean,
 *   prerequisites: IVerifyStep[],
 *   checks: IVerifyStep[],
 *   ciGated: string[],
 *   requiredHostGates: Array<{host: string, gates: string[]}>,
 * }} IVerifyPlan
 */

/** @param {string[]} argv @returns {IVerifyArgs} */
export function parseVerifyArgs(argv = process.argv.slice(2)) {
    /** @type {string | null} */
    let base = null;
    let full = false;
    let noTests = false;
    let json = false;

    for (let index = 0; index < argv.length; index += 1) {
        const arg = argv[index] ?? '';
        if (arg === '--full') {
            full = true;
        } else if (arg === '--no-tests') {
            noTests = true;
        } else if (arg === '--json') {
            json = true;
        } else if (arg === '--base') {
            const next = argv[index + 1];
            if (!next || next.startsWith('-')) {
                throw new Error('Missing value for --base <rev>.');
            }
            base = next;
            index += 1;
        } else if (arg.startsWith('--base=')) {
            const value = arg.slice('--base='.length);
            if (!value) {
                throw new Error('Missing value for --base=<rev>.');
            }
            base = value;
        } else {
            throw new Error(`Unknown argument: ${arg}. Usage: pnpm verify [--base <rev>] [--full] [--no-tests] [--json]`);
        }
    }

    return { base, full, noTests, json };
}

/** @param {string} filePath @returns {string} */
function normalizePath(filePath) {
    return filePath.split(path.sep).join('/').replace(/^\.\//u, '');
}

/** @param {string} dir @returns {number} */
function newestMtimeInTree(dir) {
    if (!existsSync(dir)) {
        return 0;
    }
    let newest = 0;
    const entries = readdirSync(dir, { withFileTypes: true });
    for (const entry of entries) {
        if (entry.name === 'node_modules' || entry.name === '.nuxt' || entry.name === 'dist') {
            continue;
        }
        const fullPath = path.join(dir, entry.name);
        if (entry.isDirectory()) {
            const sub = newestMtimeInTree(fullPath);
            if (sub > newest) {
                newest = sub;
            }
        } else if (entry.isFile()) {
            const mtime = statSync(fullPath).mtimeMs;
            if (mtime > newest) {
                newest = mtime;
            }
        }
    }
    return newest;
}

const REQUIRED_ELECTRON_BUILD_FILES = [
    'dist-electron/main.js',
    'dist-electron/preload.cjs',
    'dist-electron/package.json',
    'dist-electron/ephemeral-session-entry.mjs',
];

/** @param {string} cwd @returns {boolean} */
export function isElectronBuildStale(cwd) {
    let oldestOutputMtime = Number.POSITIVE_INFINITY;
    for (const relativeFile of REQUIRED_ELECTRON_BUILD_FILES) {
        const fullPath = path.join(cwd, relativeFile);
        if (!existsSync(fullPath)) {
            return true;
        }
        const mtime = statSync(fullPath).mtimeMs;
        if (mtime < oldestOutputMtime) {
            oldestOutputMtime = mtime;
        }
    }
    for (const referenceFile of [path.join(cwd, 'scripts', 'build-electron.mjs')]) {
        if (existsSync(referenceFile) && statSync(referenceFile).mtimeMs > oldestOutputMtime) {
            return true;
        }
    }
    const newestSource = Math.max(newestMtimeInTree(path.join(cwd, 'electron')), newestMtimeInTree(path.join(cwd, 'packages')));
    return newestSource > oldestOutputMtime;
}

/**
 * @param {{
 *   files: string[] | null,
 *   mergeBase: string | null,
 *   full?: boolean,
 *   noTests?: boolean,
 *   cwd?: string,
 *   fileExists?: (relativePath: string) => boolean,
 *   electronBuildStale?: boolean,
 *   memoryBudgetMb?: number,
 *   nuxtPrepareNeeded?: boolean,
 *   readCargoWorkspace?: () => import('./ci/classify-changed-areas.mjs').ICargoWorkspacePackage[],
 *   env?: NodeJS.ProcessEnv,
 * }} options
 * @returns {IVerifyPlan}
 */
export function buildVerifyPlan({
    files,
    mergeBase,
    full = false,
    noTests = false,
    cwd = process.cwd(),
    fileExists = (relativePath) => existsSync(path.join(cwd, relativePath)),
    electronBuildStale = undefined,
    memoryBudgetMb = undefined,
    nuxtPrepareNeeded = undefined,
    readCargoWorkspace,
    env = process.env,
}) {
    const resourceBudget = resolveHostResourceBudget({
        env,
        ...(memoryBudgetMb !== undefined ? { memoryBudgetMb } : {}),
    });
    const heavyGroup = resourceBudget.verifySerializeHeavyChecks ? 'heavy' : undefined;
    const vitestGroup = heavyGroup ?? 'vitest';
    const rustGroup = heavyGroup ?? 'rust';
    const normalizedFiles = files === null ? null : files.map(normalizePath).filter(Boolean);
    const options = readCargoWorkspace ? { readCargoWorkspace } : {};
    const plan = selectLocalPrelandChecks(full ? null : normalizedFiles, options);
    const changedFiles = normalizedFiles ?? [];
    const isIncremental = !full && normalizedFiles !== null;
    /** @type {typeof plan | null} */
    let rustPlan = plan;
    if (isIncremental) {
        const rustFiles = changedFiles.filter((file) => !JS_DEPENDENCY_FILE_PATTERN.test(file) && !TS_CONTRACT_FILE_PATTERN.test(file));
        if (rustFiles.length === 0) {
            rustPlan = null;
        } else if (rustFiles.length !== changedFiles.length) {
            rustPlan = selectLocalPrelandChecks(rustFiles, options);
        }
    }
    const hasNonRustNonDocsFiles =
        !isIncremental ||
        changedFiles.some(
            (file) => !DOCS_FILE_PATTERN.test(file) && !NATIVE_RUST_FILE_PATTERN.test(file) && !DESKTOP_RUST_FILE_PATTERN.test(file),
        );
    const deferWasmRebuild = isIncremental && plan.needs_rust;
    const effectiveUnitProjects = !hasNonRustNonDocsFiles
        ? []
        : deferWasmRebuild
          ? plan.unit_projects.filter((project) => project !== 'integration-wasm')
          : plan.unit_projects;
    const deferredUnitProjects = plan.unit_projects.filter((project) => !effectiveUnitProjects.includes(project));
    const needsTypecheck = !isIncremental || (hasNonRustNonDocsFiles && changedFiles.some((file) => TYPECHECK_TRIGGER_PATTERN.test(file)));
    const landingChanged =
        full || normalizedFiles === null || changedFiles.some((file) => LANDING_SCOPE_PREFIXES.some((prefix) => file.startsWith(prefix)));
    const typecheckArgs = full
        ? ['scripts/run-nuxt-typecheck.mjs', '--all']
        : ['scripts/run-nuxt-typecheck.mjs', '--all', '--scoped', ...(landingChanged ? ['--include-landing'] : [])];

    /** @type {IVerifyStep[]} */
    const prerequisites = [];
    /** @type {string[]} */
    const deferredCiGated = [];

    // Prepare `.nuxt/` before parallel checks start so `depcruise` (which reads
    // `tsconfig.json` -> `.nuxt/tsconfig.json`) and Vitest never race with
    // `nuxi prepare` inside the parallel `typecheck` step.
    const needsNuxtPrepare =
        needsTypecheck &&
        (nuxtPrepareNeeded ??
            (() => {
                const resolved = resolveNuxtTypecheckRun({ argv: typecheckArgs.slice(1), cwd, env });
                const hasLandingWorkspace = resolved.runLanding && fileExists('landing/tsconfig.json');
                return !resolved.skipPrepare || (hasLandingWorkspace && !resolved.skipLandingPrepare);
            })());
    if (needsNuxtPrepare) {
        prerequisites.push({
            name: 'nuxt-prepare',
            command: 'node',
            args: [...typecheckArgs, '--prepare-only'],
        });
    }
    const hasStagedWasm = WASM_STAGED_SENTINELS.every((sentinel) => fileExists(sentinel));
    const touchesWasmInputs = !isIncremental || changedFiles.some((file) => WASM_INPUT_FILE_PATTERN.test(file));
    const needsTestFixtures = !noTests && effectiveUnitProjects.some((project) => project !== 'unit-policy');
    const needsLocalWasmForUnitTests = needsTestFixtures && !hasStagedWasm;
    if (plan.needs_wasm) {
        if (
            !hasNonRustNonDocsFiles ||
            (deferWasmRebuild && !needsLocalWasmForUnitTests) ||
            (isIncremental && !touchesWasmInputs && (hasStagedWasm || noTests))
        ) {
            deferredCiGated.push('wasm');
        } else {
            prerequisites.push({
                name: 'wasm',
                command: 'node',
                args: ['scripts/ensure-wasm-artifacts.mjs'],
            });
        }
    }
    if (needsTestFixtures) {
        prerequisites.push({
            name: 'fixture-codec',
            command: 'pnpm',
            args: ['run', 'build:fixture-codec'],
        });
    }
    if (!noTests && effectiveUnitProjects.includes('integration-wasm')) {
        prerequisites.push({
            name: 'simd-oracle',
            command: 'node',
            args: ['scripts/build-scan-primitives-simd-oracle.mjs'],
        });
    }
    if (!noTests && effectiveUnitProjects.includes('unit-electron')) {
        // Without the native process supervisor, its unit tests are skipped or fail.
        prerequisites.push({
            name: 'native-supervisor',
            command: 'node',
            args: ['scripts/build-native-tool.mjs', 'windows-job-launcher'],
        });
        const needsElectronBuild = electronBuildStale ?? isElectronBuildStale(cwd);
        if (needsElectronBuild) {
            prerequisites.push({
                name: 'build:electron',
                command: 'pnpm',
                args: ['run', 'build:electron'],
            });
        }
    }

    /** @type {IVerifyStep[]} */
    const checks = [];
    if (
        !isIncremental ||
        changedFiles.some((file) =>
            /^(?:desktop\/|packages\/i18n-(?:app|core)\/|desktop-shell-inputs\.ts$|scripts\/check(?:Desktop)?Locales\.ts$|scripts\/verify\.mjs$|package\.json$)/u.test(
                file,
            ),
        )
    ) {
        checks.push({ name: 'check:locales', command: 'pnpm', args: ['run', 'check:locales'] });
    }

    // Reads lines added since the merge base (when available) and enforces the
    // whole-tree Rust fixed-sleep allow-list.
    const chanceTrigger =
        !isIncremental ||
        changedFiles.some(
            (file) =>
                CHANCE_TEST_FILE_PATTERN.test(file) ||
                file === 'scripts/check-chance-tests.mjs' ||
                file === 'scripts/rust-test-sleep-allowlist.json',
        );
    if (mergeBase && chanceTrigger) {
        checks.push({ name: 'chance-tests', command: 'node', args: ['scripts/check-chance-tests.mjs', mergeBase] });
    } else if (
        !mergeBase &&
        (!isIncremental ||
            changedFiles.some(
                (file) =>
                    /^(?:desktop|native)\/.*\.rs$/u.test(file) ||
                    file === 'scripts/check-chance-tests.mjs' ||
                    file === 'scripts/rust-test-sleep-allowlist.json',
            ))
    ) {
        checks.push({ name: 'chance-tests', command: 'node', args: ['scripts/check-chance-tests.mjs', '--rust-sleeps'] });
    }

    // 1. oxlint (scoped to changed JS/TS/Vue files in incremental mode unless lint/build config changed)
    if (!isIncremental || changedFiles.some((file) => OXLINT_FULL_TRIGGER_PATTERN.test(file))) {
        checks.push({
            name: 'oxlint',
            command: 'pnpm',
            args: OXLINT_ARGS,
        });
    } else if (hasNonRustNonDocsFiles) {
        const oxlintFiles = changedFiles.filter((file) => OXLINT_SCOPED_FILE_PATTERN.test(file) && fileExists(file));
        if (oxlintFiles.length > 0) {
            checks.push({
                name: 'oxlint',
                command: 'pnpm',
                args: ['exec', 'oxlint', ...oxlintFiles, ...OXLINT_FLAGS],
            });
        }
    }

    // 2. depcruise
    const needsDepcruise = !isIncremental || (hasNonRustNonDocsFiles && changedFiles.some((file) => DEPCRUISE_EXT_PATTERN.test(file)));
    if (needsDepcruise) {
        checks.push({
            name: 'depcruise',
            command: 'pnpm',
            args: ['run', 'check:architecture'],
            ...(heavyGroup ? { group: heavyGroup } : {}),
        });
    }

    // 3. stylelint
    if (!isIncremental) {
        checks.push({
            name: 'stylelint',
            command: 'pnpm',
            args: [
                'exec',
                'stylelint',
                'app/**/*.{vue,css}',
                'landing/app/**/*.{vue,css}',
                '--cache',
                '--cache-location',
                '.devkit/cache/stylelint',
                '--cache-strategy',
                'content',
            ],
        });
    } else if (hasNonRustNonDocsFiles) {
        const stylelintFiles = changedFiles.filter((file) => STYLELINT_FILE_PATTERN.test(file) && fileExists(file));
        if (stylelintFiles.length > 0) {
            checks.push({
                name: 'stylelint',
                command: 'pnpm',
                args: [
                    'exec',
                    'stylelint',
                    '--cache',
                    '--cache-location',
                    '.devkit/cache/stylelint',
                    '--cache-strategy',
                    'content',
                    ...stylelintFiles,
                ],
            });
        }
    }

    // 4. prettier
    if (!isIncremental) {
        checks.push({
            name: 'prettier',
            command: 'pnpm',
            args: ['run', 'format:check'],
        });
    } else {
        const prettierFiles = changedFiles.filter((file) => PRETTIER_FILE_PATTERN.test(file) && fileExists(file));
        if (prettierFiles.length > 0) {
            checks.push({
                name: 'prettier',
                command: 'pnpm',
                args: ['exec', 'prettier', '--check', '--ignore-unknown', ...prettierFiles],
            });
        }
    }

    // 5. typecheck
    const vitestWillRun = !noTests && effectiveUnitProjects.length > 0;
    if (needsTypecheck) {
        /** @type {Record<string, string> | undefined} */
        const typecheckEnv =
            vitestWillRun && !resourceBudget.verifySerializeHeavyChecks && !env.EVB_TYPECHECK_WORKERS
                ? {
                      EVB_TYPECHECK_WORKERS: String(Math.min(3, resourceBudget.ts7Workers)),
                  }
                : undefined;
        checks.push({
            name: 'typecheck',
            command: 'node',
            args: typecheckArgs,
            ...(typecheckEnv ? { env: typecheckEnv } : {}),
            ...(heavyGroup ? { group: heavyGroup } : {}),
        });
    }

    // 6. vitest (never run two Vitest invocations concurrently; share one lane)
    if (!noTests && effectiveUnitProjects.length > 0) {
        const fullUnitApp =
            full || normalizedFiles === null || !mergeBase || changedFiles.some((file) => UNIT_APP_FULL_TRIGGER_PATTERN.test(file));
        const useChangedForUnitApp = effectiveUnitProjects.includes('unit-app') && !fullUnitApp;

        if (useChangedForUnitApp && mergeBase) {
            checks.push({
                name: 'vitest:unit-app',
                command: 'pnpm',
                args: ['exec', 'vitest', 'run', '--project', 'unit-app', '--changed', mergeBase],
                group: vitestGroup,
            });
            const otherProjects = effectiveUnitProjects.filter((project) => project !== 'unit-app');
            if (otherProjects.length > 0) {
                checks.push({
                    name: 'vitest',
                    command: 'pnpm',
                    args: ['exec', 'vitest', 'run', ...otherProjects.flatMap((project) => ['--project', project])],
                    group: vitestGroup,
                });
            }
        } else {
            checks.push({
                name: 'vitest',
                command: 'pnpm',
                args: ['exec', 'vitest', 'run', ...effectiveUnitProjects.flatMap((project) => ['--project', project])],
                group: vitestGroup,
            });
        }
    }
    if (!noTests && deferredUnitProjects.length > 0) {
        deferredCiGated.push(`vitest (${deferredUnitProjects.join(', ')})`);
    }

    // 7. Rust checks (serialized in one lane so clippy and nextest do not contend on Cargo's target lock)
    if (plan.needs_rust && !rustPlan?.needs_rust) {
        deferredCiGated.push('rust');
    }
    if (rustPlan?.needs_rust) {
        const rustLintEnv =
            resourceBudget.cargoBuildJobs !== null && !env.CARGO_BUILD_JOBS
                ? {
                      CARGO_BUILD_JOBS: String(resourceBudget.cargoBuildJobs),
                  }
                : undefined;
        const crateFilters = !full && rustPlan.rust_crates.length > 0 ? rustPlan.rust_crates.flatMap((crate) => ['-p', crate]) : [];
        if (isIncremental) {
            checks.push({
                name: 'rust:fmt',
                command: 'cargo',
                args: ['fmt', '--manifest-path', 'native/Cargo.toml', '--all', '--check'],
                group: rustGroup,
            });
            const clippyScope = crateFilters.length > 0 ? crateFilters : ['--workspace'];
            checks.push({
                name: 'lint:rust',
                command: 'cargo',
                args: [
                    'clippy',
                    '--manifest-path',
                    'native/Cargo.toml',
                    '--locked',
                    ...clippyScope,
                    '--all-targets',
                    '--',
                    '-D',
                    'warnings',
                ],
                ...(rustLintEnv ? { env: rustLintEnv } : {}),
                group: rustGroup,
            });
            deferredCiGated.push('lint:rust (wasm32)');
            if (!noTests) {
                checks.push({
                    name: 'test:rust',
                    command: 'node',
                    args: ['scripts/test-rust.mjs', '--cargo-profile', 'test-fast', '--no-doc', ...crateFilters],
                    group: rustGroup,
                });
                deferredCiGated.push('test:rust (--doc)');
            }
        } else {
            checks.push({
                name: 'lint:rust',
                command: 'pnpm',
                args: ['run', 'lint:rust'],
                ...(rustLintEnv ? { env: rustLintEnv } : {}),
                group: rustGroup,
            });
            if (!noTests) {
                checks.push({
                    name: 'test:rust',
                    command: 'node',
                    args: ['scripts/test-rust.mjs', '--cargo-profile', 'test-fast', ...crateFilters],
                    group: rustGroup,
                });
            }
        }
    }

    /** @type {string[]} */
    const ciGated = [...deferredCiGated];
    if (plan.browser_specs.length > 0) {
        ciGated.push(`browser-integration (${plan.browser_specs.length} spec${plan.browser_specs.length === 1 ? '' : 's'})`);
    }
    if (plan.electron_lanes.length > 0) {
        ciGated.push(`electron-e2e (${plan.electron_lanes.join(', ')})`);
    }
    if (plan.needs_desktop_build) {
        ciGated.push('build:desktop');
    }
    if (plan.needs_desktop_native) {
        ciGated.push('desktop-native (cd desktop && cargo fmt --check && cargo clippy --all-targets && cargo test)');
    }
    if (plan.needs_native_integration) {
        ciGated.push('native-integration');
    }
    if (plan.needs_scan_cleanup_oracles) {
        ciGated.push('scan-cleanup-oracles');
    }

    return {
        files: normalizedFiles,
        mergeBase,
        full,
        noTests,
        prerequisites,
        checks,
        ciGated,
        requiredHostGates: plan.required_host_gates,
    };
}

/** @param {string | null} requestedBase @returns {string | null} */
function resolveMergeBase(requestedBase) {
    const candidates = requestedBase ? [requestedBase] : ['origin/main', 'main'];
    for (const candidate of candidates) {
        try {
            return execFileSync('git', ['merge-base', candidate, 'HEAD'], {
                encoding: 'utf8',
                stdio: ['ignore', 'pipe', 'ignore'],
            }).trim();
        } catch {
            // Try next candidate
        }
    }
    return requestedBase;
}

/**
 * @param {IVerifyStep} step
 * @param {{cwd: string, capture: boolean}} options
 * @returns {Promise<{name: string, durationMs: number, ok: boolean, exitCode: number, output: string}>}
 */
function runStep(step, { cwd, capture }) {
    const startMs = Date.now();
    return new Promise((resolve) => {
        const child = spawn(step.command, step.args, {
            cwd,
            env: step.env ? { ...process.env, ...step.env } : process.env,
            stdio: capture ? ['ignore', 'pipe', 'pipe'] : ['ignore', 'pipe', 'pipe'],
        });
        /** @type {string[]} */
        const chunks = [];
        const prefix = `[${step.name}] `;
        const handleData = (/** @type {Buffer} */ chunk) => {
            const text = chunk.toString('utf8');
            chunks.push(text);
            if (!capture) {
                const lines = text.split('\n');
                for (let index = 0; index < lines.length; index += 1) {
                    const line = lines[index] ?? '';
                    if (index === lines.length - 1 && line === '') {
                        continue;
                    }
                    process.stdout.write(`${prefix}${line}\n`);
                }
            }
        };
        child.stdout?.on('data', handleData);
        child.stderr?.on('data', handleData);
        child.once('error', (error) => {
            const durationMs = Date.now() - startMs;
            const message = error instanceof Error ? error.message : String(error);
            if (!capture) {
                process.stderr.write(`${prefix}${message}\n`);
            }
            resolve({
                name: step.name,
                durationMs,
                ok: false,
                exitCode: 1,
                output: `${chunks.join('')}\n${message}`.trim(),
            });
        });
        child.once('close', (code) => {
            const durationMs = Date.now() - startMs;
            const exitCode = code ?? 1;
            resolve({
                name: step.name,
                durationMs,
                ok: exitCode === 0,
                exitCode,
                output: chunks.join(''),
            });
        });
    });
}

/**
 * Runs ungrouped checks in parallel and steps sharing a `group` sequentially
 * within one parallel lane (preventing Cargo target-lock contention between
 * `lint:rust` and `test:rust`), preserving original step order in the output.
 * @template T
 * @param {IVerifyStep[]} steps
 * @param {(step: IVerifyStep) => Promise<T>} executor
 * @returns {Promise<T[]>}
 */
export async function runChecksWithGroups(steps, executor) {
    /** @type {Array<Array<{index: number, step: IVerifyStep}>>} */
    const lanes = [];
    /** @type {Map<string, Array<{index: number, step: IVerifyStep}>>} */
    const groupedLanes = new Map();
    for (let index = 0; index < steps.length; index += 1) {
        const step = steps[index];
        if (!step) {
            continue;
        }
        if (step.group) {
            let lane = groupedLanes.get(step.group);
            if (!lane) {
                lane = [];
                groupedLanes.set(step.group, lane);
                lanes.push(lane);
            }
            lane.push({ index, step });
        } else {
            lanes.push([{ index, step }]);
        }
    }

    /** @type {T[]} */
    const orderedResults = new Array(steps.length);
    await Promise.all(
        lanes.map(async (lane) => {
            for (const { index, step } of lane) {
                orderedResults[index] = await executor(step);
            }
        }),
    );
    return orderedResults;
}

/** @param {number} durationMs @returns {string} */
function formatDuration(durationMs) {
    return `${(durationMs / 1000).toFixed(1)}s`;
}

/** @returns {Promise<number>} */
async function main() {
    const parsed = parseVerifyArgs();
    const cwd = process.cwd();
    const mergeBase = resolveMergeBase(parsed.base);
    const files = mergeBase ? getChangedFiles({ base: mergeBase, head: 'HEAD', includeWorktree: true }) : null;
    const plan = buildVerifyPlan({
        files,
        mergeBase,
        full: parsed.full,
        noTests: parsed.noTests,
        cwd,
    });

    /** @type {Array<{name: string, durationMs: number, ok: boolean, exitCode: number, output: string}>} */
    const prereqResults = [];
    const runPrerequisite = async (/** @type {IVerifyStep} */ step) => {
        const result = await runStep(step, { cwd, capture: parsed.json });
        prereqResults.push(result);
        if (!result.ok) {
            if (parsed.json) {
                process.stdout.write(
                    `${JSON.stringify(
                        {
                            ok: false,
                            plan,
                            prerequisites: prereqResults.map(({ output: _output, ...rest }) => rest),
                            checks: [],
                        },
                        null,
                        2,
                    )}\n`,
                );
            } else {
                process.stderr.write(`\nPrerequisite "${step.name}" failed (exit ${result.exitCode}).\n`);
            }
            return result.exitCode || 1;
        }
        return 0;
    };
    for (const step of plan.prerequisites) {
        const failureCode = await runPrerequisite(step);
        if (failureCode !== 0) {
            return failureCode;
        }
    }
    // If `wasm` refreshed staged WASM binaries, `dist-electron` now embeds stale
    // WASM digests even if it looked current before prerequisites ran.
    const runsUnitElectron = !parsed.noTests && plan.checks.some((step) => step.name === 'vitest' && step.args.includes('unit-electron'));
    const alreadyBuiltElectron = plan.prerequisites.some((step) => step.name === 'build:electron');
    if (runsUnitElectron && !alreadyBuiltElectron && isElectronBuildStale(cwd)) {
        const failureCode = await runPrerequisite({
            name: 'build:electron',
            command: 'pnpm',
            args: ['run', 'build:electron'],
        });
        if (failureCode !== 0) {
            return failureCode;
        }
    }

    const checkResults = await runChecksWithGroups(plan.checks, (step) => runStep(step, { cwd, capture: parsed.json }));
    const allResults = [...prereqResults, ...checkResults];
    const ok = allResults.every((result) => result.ok);

    if (parsed.json) {
        process.stdout.write(
            `${JSON.stringify(
                {
                    ok,
                    plan,
                    prerequisites: prereqResults.map(({ output: _output, ...rest }) => rest),
                    checks: checkResults.map(({ output: _output, ...rest }) => rest),
                },
                null,
                2,
            )}\n`,
        );
        return ok ? 0 : 1;
    }

    const nameWidth = Math.max(12, ...allResults.map((result) => result.name.length));
    process.stdout.write('\n');
    process.stdout.write(`${'Step'.padEnd(nameWidth)}  ${'Duration'.padStart(8)}  Status\n`);
    process.stdout.write(`${'-'.repeat(nameWidth + 18)}\n`);
    for (const result of allResults) {
        const status = result.ok ? 'PASS' : `FAIL (${result.exitCode})`;
        process.stdout.write(`${result.name.padEnd(nameWidth)}  ${formatDuration(result.durationMs).padStart(8)}  ${status}\n`);
    }

    if (plan.ciGated.length > 0) {
        process.stdout.write(`\nCI gates these (not run locally): ${plan.ciGated.join(', ')}\n`);
    }
    if (plan.requiredHostGates.length > 0) {
        const formatted = plan.requiredHostGates.map(({ host, gates }) => `${host}: ${gates.join(', ')}`).join('; ');
        process.stdout.write(`Required local host gates (to-do): ${formatted}\n`);
    }

    return ok ? 0 : 1;
}

const isDirectRun = process.argv[1] !== undefined && path.resolve(process.argv[1]) === path.resolve(fileURLToPath(import.meta.url));

if (isDirectRun) {
    process.exitCode = await main();
}
