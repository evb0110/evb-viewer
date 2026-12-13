#!/usr/bin/env node

/**
 * On-demand capped mutation runner for EVB Viewer (#2106, PR-G).
 *
 * TypeScript (Vitest `unit-core` via pinned `pnpm dlx` StrykerJS):
 *   node scripts/mutation/run.mjs --ts <file> [--test <testFile>] [--max-mutants 50] [--timeout-sec 300] [--seed 2106] [--dry-run]
 *
 * Rust (`cargo-mutants` with explicit `--config scripts/mutation/mutants.toml`):
 *   node scripts/mutation/run.mjs --rust <package> --file <path> [--in-diff <base>] [--max-mutants 30] [--timeout-sec 900] [--dry-run]
 *
 * Advisory report only: never exits non-zero solely on survivor percentage.
 */

import { spawnSync } from 'node:child_process';
import { existsSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import path from 'node:path';
import process from 'node:process';
import { fileURLToPath } from 'node:url';

export const MUTANTS_CONFIG_PATH = 'scripts/mutation/mutants.toml';
export const STRYKER_CONFIG_PATH = 'scripts/mutation/stryker.config.mjs';
export const CARGO_MANIFEST_PATH = 'native/Cargo.toml';

export const PINNED_TOOL_VERSIONS = Object.freeze({
    strykerCore: '@stryker-mutator/core@10.1.1',
    strykerVitestRunner: '@stryker-mutator/vitest-runner@10.1.1',
    cargoMutants: '27.1.0',
});

export const DEFAULT_CAPS = Object.freeze({
    ts: Object.freeze({
        maxMutants: 50,
        timeoutSec: 300,
        seed: 2106,
    }),
    rust: Object.freeze({
        maxMutants: 30,
        timeoutSec: 900,
        seed: 2106,
    }),
});

export const HARD_CAPS = Object.freeze({
    ts: Object.freeze({
        maxMutants: 50,
        timeoutSec: 300,
    }),
    rust: Object.freeze({
        maxMutants: 30,
        timeoutSec: 900,
    }),
});

export const REPORT_BUCKETS = Object.freeze([
    'killed',
    'survived',
    'equivalent',
    'uncompilable',
    'uncovered',
    'timeout',
    'toolError',
    'unexaminedTail',
]);

const GLOB_CHARACTER_PATTERN = /[*?[\]{},]/u;
const TS_SOURCE_EXTENSION_PATTERN = /\.(?:ts|tsx|mts|js|mjs)$/u;
const TEST_FILE_PATTERN = /\.(?:test|spec)\.(?:ts|tsx|mts|js|mjs)$/u;
const RUST_PACKAGE_PATTERN = /^[a-zA-Z0-9][a-zA-Z0-9_-]*$/u;
const GIT_REF_PATTERN = /^[a-zA-Z0-9._/@^~-]+$/u;

/**
 * @typedef {'killed' | 'survived' | 'equivalent' | 'uncompilable' | 'uncovered' | 'timeout' | 'toolError'} TMutantBucket
 * @typedef {{
 *   mode: 'ts' | 'rust',
 *   targetFile: string,
 *   testFile: string | null,
 *   rustPackage: string | null,
 *   inDiff: string | null,
 *   maxMutants: number,
 *   timeoutSec: number,
 *   seed: number,
 *   dryRun: boolean,
 *   jsonOut: string | null,
 * }} IMutationCliOptions
 * @typedef {{
 *   bucket: TMutantBucket,
 *   id?: string | undefined,
 *   file?: string | undefined,
 *   line?: number | undefined,
 *   mutator?: string | undefined,
 *   replacement?: string | undefined,
 *   status?: string | undefined,
 * }} IMutantEntry
 * @typedef {{
 *   setupMs: number,
 *   baselineMs: number,
 *   executionMs: number,
 * }} IMutationTimings
 */

/**
 * @param {string} rawPath
 * @returns {string}
 */
function normalizeRelativePath(rawPath) {
    return rawPath.trim().replace(/\\/gu, '/').replace(/^\.\//u, '');
}

/**
 * Validates that a target path is a single concrete relative file path (no globs,
 * no directory wildcards, no path traversal).
 * @param {string} rawPath
 * @param {'ts-source' | 'ts-test' | 'rust-source'} kind
 * @returns {string}
 */
export function validateTargetPath(rawPath, kind) {
    if (typeof rawPath !== 'string' || rawPath.trim().length === 0) {
        throw new Error(`Expected a non-empty file path for ${kind}.`);
    }
    const normalized = normalizeRelativePath(rawPath);
    if (path.isAbsolute(rawPath) || normalized.startsWith('/')) {
        throw new Error(`Target path must be repository-relative, got "${rawPath}".`);
    }
    if (normalized.endsWith('/')) {
        throw new Error(`Target path must name a single file, not a directory: "${rawPath}".`);
    }
    if (GLOB_CHARACTER_PATTERN.test(normalized)) {
        throw new Error(`Broad or globbed paths are not allowed (single-file scope only): "${rawPath}".`);
    }
    const segments = normalized.split('/');
    if (segments.some((segment) => segment === '..' || segment === '' || segment === '.')) {
        throw new Error(`Invalid path segment in target "${rawPath}".`);
    }
    if (kind === 'ts-source') {
        if (!TS_SOURCE_EXTENSION_PATTERN.test(normalized)) {
            throw new Error(`TypeScript target must be a .ts/.tsx/.mts/.js/.mjs file, got "${rawPath}".`);
        }
        if (TEST_FILE_PATTERN.test(normalized)) {
            throw new Error(`TypeScript target must be a source file, not a test file: "${rawPath}".`);
        }
    } else if (kind === 'ts-test') {
        if (!TEST_FILE_PATTERN.test(normalized)) {
            throw new Error(`--test must name a single test file (*.test.* or *.spec.*), got "${rawPath}".`);
        }
    } else if (kind === 'rust-source') {
        if (!normalized.endsWith('.rs')) {
            throw new Error(`Rust --file target must be a single .rs source file, got "${rawPath}".`);
        }
    }
    return normalized;
}

/**
 * @param {string} rawValue
 * @param {string} flagName
 * @param {number} maxAllowed
 * @returns {number}
 */
function parseBoundedPositiveInt(rawValue, flagName, maxAllowed) {
    if (!/^[0-9]+$/u.test(rawValue)) {
        throw new Error(`${flagName} must be a positive integer, got "${rawValue}".`);
    }
    const parsed = Number.parseInt(rawValue, 10);
    if (!Number.isSafeInteger(parsed) || parsed <= 0) {
        throw new Error(`${flagName} must be greater than 0, got "${rawValue}".`);
    }
    if (parsed > maxAllowed) {
        throw new Error(`${flagName}=${parsed} exceeds hard cap of ${maxAllowed}.`);
    }
    return parsed;
}

/**
 * Parses and validates CLI arguments with default and hard cap enforcement.
 * @param {readonly string[]} argv
 * @returns {IMutationCliOptions}
 */
export function parseMutationCliArgs(argv) {
    /** @type {string | null} */
    let tsTarget = null;
    /** @type {string | null} */
    let testFile = null;
    /** @type {string | null} */
    let rustPackage = null;
    /** @type {string | null} */
    let rustFile = null;
    /** @type {string | null} */
    let inDiff = null;
    /** @type {string | null} */
    let rawMaxMutants = null;
    /** @type {string | null} */
    let rawTimeoutSec = null;
    /** @type {string | null} */
    let rawSeed = null;
    /** @type {string | null} */
    let jsonOut = null;
    let dryRun = false;

    /**
     * @param {number} index
     * @param {string} flag
     * @returns {string}
     */
    const readValue = (index, flag) => {
        const value = argv[index + 1];
        if (value === undefined || value.startsWith('--')) {
            throw new Error(`Missing value for ${flag}.`);
        }
        return value;
    };

    for (let index = 0; index < argv.length; index += 1) {
        const token = argv[index];
        if (token === '--dry-run') {
            dryRun = true;
            continue;
        }
        if (token === '--ts') {
            tsTarget = readValue(index, '--ts');
            index += 1;
            continue;
        }
        if (token === '--test') {
            testFile = readValue(index, '--test');
            index += 1;
            continue;
        }
        if (token === '--rust') {
            rustPackage = readValue(index, '--rust');
            index += 1;
            continue;
        }
        if (token === '--file') {
            rustFile = readValue(index, '--file');
            index += 1;
            continue;
        }
        if (token === '--in-diff') {
            inDiff = readValue(index, '--in-diff');
            index += 1;
            continue;
        }
        if (token === '--max-mutants') {
            rawMaxMutants = readValue(index, '--max-mutants');
            index += 1;
            continue;
        }
        if (token === '--timeout-sec') {
            rawTimeoutSec = readValue(index, '--timeout-sec');
            index += 1;
            continue;
        }
        if (token === '--seed') {
            rawSeed = readValue(index, '--seed');
            index += 1;
            continue;
        }
        if (token === '--json-out') {
            jsonOut = readValue(index, '--json-out');
            index += 1;
            continue;
        }
        throw new Error(`Unknown argument "${token}". Pass --help for usage.`);
    }

    if (tsTarget !== null && rustPackage !== null) {
        throw new Error('Specify either --ts <file> or --rust <package>, not both.');
    }
    if (tsTarget === null && rustPackage === null) {
        throw new Error('Specify either --ts <file> or --rust <package> --file <path>.');
    }

    if (tsTarget !== null) {
        if (rustFile !== null || inDiff !== null) {
            throw new Error('--file and --in-diff are only valid with --rust.');
        }
        const validatedTarget = validateTargetPath(tsTarget, 'ts-source');
        const validatedTest = testFile !== null ? validateTargetPath(testFile, 'ts-test') : null;
        const maxMutants =
            rawMaxMutants !== null
                ? parseBoundedPositiveInt(rawMaxMutants, '--max-mutants', HARD_CAPS.ts.maxMutants)
                : DEFAULT_CAPS.ts.maxMutants;
        const timeoutSec =
            rawTimeoutSec !== null
                ? parseBoundedPositiveInt(rawTimeoutSec, '--timeout-sec', HARD_CAPS.ts.timeoutSec)
                : DEFAULT_CAPS.ts.timeoutSec;
        const seed = rawSeed !== null ? parseBoundedPositiveInt(rawSeed, '--seed', Number.MAX_SAFE_INTEGER) : DEFAULT_CAPS.ts.seed;

        return {
            mode: 'ts',
            targetFile: validatedTarget,
            testFile: validatedTest,
            rustPackage: null,
            inDiff: null,
            maxMutants,
            timeoutSec,
            seed,
            dryRun,
            jsonOut,
        };
    }

    if (testFile !== null) {
        throw new Error('--test is only valid with --ts.');
    }
    if (!rustPackage || !RUST_PACKAGE_PATTERN.test(rustPackage)) {
        throw new Error(`--rust must name a single Cargo package, got "${rustPackage ?? ''}".`);
    }
    if (rustFile === null) {
        throw new Error('--rust requires --file <path> to enforce single-file scope.');
    }
    const validatedRustFile = validateTargetPath(rustFile, 'rust-source');
    if (inDiff !== null && !GIT_REF_PATTERN.test(inDiff)) {
        throw new Error(`Invalid git ref for --in-diff: "${inDiff}".`);
    }
    const maxMutants =
        rawMaxMutants !== null
            ? parseBoundedPositiveInt(rawMaxMutants, '--max-mutants', HARD_CAPS.rust.maxMutants)
            : DEFAULT_CAPS.rust.maxMutants;
    const timeoutSec =
        rawTimeoutSec !== null
            ? parseBoundedPositiveInt(rawTimeoutSec, '--timeout-sec', HARD_CAPS.rust.timeoutSec)
            : DEFAULT_CAPS.rust.timeoutSec;
    const seed = rawSeed !== null ? parseBoundedPositiveInt(rawSeed, '--seed', Number.MAX_SAFE_INTEGER) : DEFAULT_CAPS.rust.seed;

    return {
        mode: 'rust',
        targetFile: validatedRustFile,
        testFile: null,
        rustPackage,
        inDiff,
        maxMutants,
        timeoutSec,
        seed,
        dryRun,
        jsonOut,
    };
}

/**
 * Deterministic PRNG (mulberry32) used for reproducible mutant sampling when a file
 * has more mutants than `--max-mutants`.
 * @param {number} seed
 * @returns {() => number}
 */
export function createSeededRandom(seed) {
    let state = seed >>> 0;
    return () => {
        state = (state + 0x6d2b79f5) | 0;
        let t = Math.imul(state ^ (state >>> 15), 1 | state);
        t = (t + Math.imul(t ^ (t >>> 7), 61 | t)) ^ t;
        return ((t ^ (t >>> 14)) >>> 0) / 4294967296;
    };
}

/**
 * Deterministically selects up to `maxMutants` items and returns the unexamined tail count.
 * @template T
 * @param {readonly T[]} items
 * @param {number} maxMutants
 * @param {number} seed
 * @returns {{selected: T[], unexaminedTail: number}}
 */
export function sampleWithCap(items, maxMutants, seed) {
    if (items.length <= maxMutants) {
        return { selected: [...items], unexaminedTail: 0 };
    }
    const pool = [...items];
    const nextRandom = createSeededRandom(seed);
    for (let index = pool.length - 1; index > 0; index -= 1) {
        const swapIndex = Math.floor(nextRandom() * (index + 1));
        const current = pool[index];
        const swapped = pool[swapIndex];
        if (current !== undefined && swapped !== undefined) {
            pool[index] = swapped;
            pool[swapIndex] = current;
        }
    }
    return {
        selected: pool.slice(0, maxMutants),
        unexaminedTail: items.length - maxMutants,
    };
}

/**
 * Builds the pinned `pnpm dlx` Stryker command plan.
 * @param {IMutationCliOptions} options
 * @param {string} scratchDir
 * @param {{mutateSpec?: string, dryRunOnly?: boolean}} [extra]
 * @returns {{
 *   command: string,
 *   args: string[],
 *   env: Record<string, string>,
 *   vitestConfigPath: string,
 *   reportJsonPath: string,
 *   tempDirName: string,
 * }}
 */
export function buildTsCommandPlan(options, scratchDir, extra = {}) {
    const vitestConfigPath = path.join(scratchDir, 'vitest.mutation.config.mjs');
    const reportJsonPath = path.join(scratchDir, 'stryker-report.json');
    const tempDirName = path.join(scratchDir, 'stryker-tmp');
    const mutateSpec = extra.mutateSpec ?? options.targetFile;

    const args = [
        'dlx',
        `--package=${PINNED_TOOL_VERSIONS.strykerCore}`,
        `--package=${PINNED_TOOL_VERSIONS.strykerVitestRunner}`,
        'stryker',
        'run',
        STRYKER_CONFIG_PATH,
        '--mutate',
        mutateSpec,
    ];
    if (extra.dryRunOnly) {
        args.push('--dryRunOnly');
    }

    const env = {
        EVB_MUTATION_MUTATE: mutateSpec,
        EVB_MUTATION_VITEST_CONFIG: vitestConfigPath,
        EVB_MUTATION_REPORT_JSON: reportJsonPath,
        EVB_MUTATION_TEMP_DIR: tempDirName,
        ...(options.testFile ? { EVB_MUTATION_TEST_FILE: options.testFile } : {}),
    };

    return {
        command: 'pnpm',
        args,
        env,
        vitestConfigPath,
        reportJsonPath,
        tempDirName,
    };
}

/**
 * Builds the `cargo mutants` command plan using `--config scripts/mutation/mutants.toml`.
 * Never uses `.cargo/` (G6).
 * @param {IMutationCliOptions} options
 * @param {string} scratchDir
 * @param {{diffFilePath?: string | null, listOnly?: boolean, shard?: string | null}} [extra]
 * @returns {{
 *   command: string,
 *   args: string[],
 *   outputDir: string,
 * }}
 */
export function buildRustCommandPlan(options, scratchDir, extra = {}) {
    const outputDir = path.join(scratchDir, 'cargo-mutants-out');
    const workspaceRelativeFile = options.targetFile.replace(/^native\//u, '');
    const args = [
        'mutants',
        '--manifest-path',
        CARGO_MANIFEST_PATH,
        '--config',
        MUTANTS_CONFIG_PATH,
        '--package',
        options.rustPackage ?? '',
        '--file',
        workspaceRelativeFile,
        '--output',
        outputDir,
        '--no-shuffle',
    ];
    if (!extra.listOnly) {
        args.push('--timeout', '60', '--build-timeout', '300');
    }
    if (extra.diffFilePath) {
        args.push('--in-diff', extra.diffFilePath);
    }
    if (extra.shard) {
        args.push('--shard', extra.shard);
    }
    if (extra.listOnly) {
        args.push('--list', '--json');
    }

    return {
        command: 'cargo',
        args,
        outputDir,
    };
}

/**
 * Maps a StrykerJS mutant status string into a canonical report bucket.
 * @param {string} status
 * @returns {TMutantBucket}
 */
export function classifyStrykerMutantStatus(status) {
    switch (status) {
        case 'Killed':
            return 'killed';
        case 'Survived':
            return 'survived';
        case 'Ignored':
        case 'Equivalent':
            return 'equivalent';
        case 'CompileError':
            return 'uncompilable';
        case 'NoCoverage':
            return 'uncovered';
        case 'Timeout':
            return 'timeout';
        case 'RuntimeError':
        case 'Pending':
        default:
            return 'toolError';
    }
}

/**
 * Maps a cargo-mutants outcome summary string into a canonical report bucket.
 * @param {string} outcome
 * @returns {TMutantBucket}
 */
export function classifyCargoMutantsOutcome(outcome) {
    switch (outcome) {
        case 'CaughtMutant':
            return 'killed';
        case 'MissedMutant':
            return 'survived';
        case 'Equivalent':
        case 'Skipped':
            return 'equivalent';
        case 'Unviable':
            return 'uncompilable';
        case 'Uncovered':
            return 'uncovered';
        case 'Timeout':
            return 'timeout';
        default:
            return 'toolError';
    }
}

/**
 * Summarizes classified mutant entries into the structured advisory report.
 * Never enforces a minimum score threshold.
 * @param {{
 *   mode: 'ts' | 'rust',
 *   targetFile: string,
 *   testFile?: string | null,
 *   rustPackage?: string | null,
 *   caps: {maxMutants: number, timeoutSec: number, seed: number},
 *   dryRun: boolean,
 *   entries: readonly IMutantEntry[],
 *   unexaminedTail: number,
 *   timings: IMutationTimings,
 *   toolErrorMessage?: string | null,
 *   commandPlan?: {command: string, args: string[]} | null,
 * }} input
 */
export function summarizeMutationReport(input) {
    const counts = {
        killed: 0,
        survived: 0,
        equivalent: 0,
        uncompilable: 0,
        uncovered: 0,
        timeout: 0,
        toolError: 0,
        unexaminedTail: Math.max(0, Math.trunc(input.unexaminedTail)),
    };

    /** @type {Array<{id?: string, file?: string, line?: number, mutator?: string, replacement?: string}>} */
    const survivors = [];

    for (const entry of input.entries) {
        switch (entry.bucket) {
            case 'killed':
                counts.killed += 1;
                break;
            case 'survived':
                counts.survived += 1;
                survivors.push({
                    ...(entry.id !== undefined ? { id: entry.id } : {}),
                    ...(entry.file !== undefined ? { file: entry.file } : {}),
                    ...(entry.line !== undefined ? { line: entry.line } : {}),
                    ...(entry.mutator !== undefined ? { mutator: entry.mutator } : {}),
                    ...(entry.replacement !== undefined ? { replacement: entry.replacement } : {}),
                });
                break;
            case 'equivalent':
                counts.equivalent += 1;
                break;
            case 'uncompilable':
                counts.uncompilable += 1;
                break;
            case 'uncovered':
                counts.uncovered += 1;
                break;
            case 'timeout':
                counts.timeout += 1;
                break;
            case 'toolError':
            default:
                counts.toolError += 1;
                break;
        }
    }

    const examinedTotal =
        counts.killed + counts.survived + counts.equivalent + counts.uncompilable + counts.uncovered + counts.timeout + counts.toolError;

    return {
        schemaVersion: 1,
        advisoryOnly: true,
        thresholdEnforced: false,
        mode: input.mode,
        dryRun: input.dryRun,
        target: {
            file: input.targetFile,
            ...(input.testFile ? { testFile: input.testFile } : {}),
            ...(input.rustPackage ? { package: input.rustPackage } : {}),
        },
        caps: input.caps,
        toolVersions:
            input.mode === 'ts'
                ? {
                      core: PINNED_TOOL_VERSIONS.strykerCore,
                      vitestRunner: PINNED_TOOL_VERSIONS.strykerVitestRunner,
                  }
                : {
                      cargoMutants: PINNED_TOOL_VERSIONS.cargoMutants,
                      config: MUTANTS_CONFIG_PATH,
                  },
        counts,
        examinedTotal,
        discoveredTotal: examinedTotal + counts.unexaminedTail,
        timings: {
            setupMs: Math.max(0, Math.round(input.timings.setupMs)),
            baselineMs: Math.max(0, Math.round(input.timings.baselineMs)),
            executionMs: Math.max(0, Math.round(input.timings.executionMs)),
        },
        survivors,
        ...(input.toolErrorMessage ? { toolErrorMessage: input.toolErrorMessage } : {}),
        ...(input.commandPlan ? { commandPlan: input.commandPlan } : {}),
    };
}

/**
 * Formats a concise human-readable summary of a mutation report.
 * @param {ReturnType<typeof summarizeMutationReport>} report
 * @returns {string}
 */
export function formatHumanSummary(report) {
    const lines = [
        `Mutation report (${report.mode}${report.dryRun ? ', dry-run' : ''}, advisory only)`,
        `  Target: ${report.target.file}${report.target.package ? ` (package: ${report.target.package})` : ''}${report.target.testFile ? ` (test: ${report.target.testFile})` : ''}`,
        `  Caps: maxMutants=${report.caps.maxMutants}, timeoutSec=${report.caps.timeoutSec}, seed=${report.caps.seed}`,
        `  Buckets: killed=${report.counts.killed} survived=${report.counts.survived} equivalent=${report.counts.equivalent} uncompilable=${report.counts.uncompilable} uncovered=${report.counts.uncovered} timeout=${report.counts.timeout} toolError=${report.counts.toolError} unexaminedTail=${report.counts.unexaminedTail}`,
        `  Timings: setupMs=${report.timings.setupMs} baselineMs=${report.timings.baselineMs} executionMs=${report.timings.executionMs}`,
    ];
    if (report.commandPlan) {
        lines.push(`  Command: ${report.commandPlan.command} ${report.commandPlan.args.join(' ')}`);
    }
    if (report.toolErrorMessage) {
        lines.push(`  Tool error: ${report.toolErrorMessage}`);
    }
    if (report.survivors.length > 0) {
        lines.push(`  Survivors (${report.survivors.length}):`);
        for (const survivor of report.survivors.slice(0, 20)) {
            lines.push(
                `    - ${survivor.file ?? report.target.file}:${survivor.line ?? '?'} [${survivor.mutator ?? 'mutant'}] -> ${survivor.replacement ?? ''}`,
            );
        }
    }
    return lines.join('\n');
}

/**
 * Generates a scratch Vitest config scoped strictly to the `unit-core` project
 * (preserving `isolate: false` and optional single `--test` file narrowing).
 * Resolves `vitest.shared.config.ts` from `process.cwd()` so Stryker's sandbox
 * aliases point to instrumented sandbox sources rather than the live repo tree.
 * @param {string | null} testFile
 * @returns {string}
 */
export function renderUnitCoreVitestConfig(testFile) {
    const includeLiteral = JSON.stringify(
        testFile
            ? [testFile]
            : [
                  'tests/unit/contracts/**/*.test.ts',
                  'tests/unit/helpers/**/*.test.ts',
                  'tests/unit/i18n/**/*.test.ts',
                  'tests/unit/packages/**/*.test.ts',
                  'tests/unit/pdf/**/*.test.ts',
                  'tests/unit/pdf-core/**/*.test.ts',
                  'tests/unit/pdf-viewer/**/*.test.ts',
                  'tests/unit/server/**/*.test.ts',
              ],
    );
    return [
        "import path from 'node:path';",
        "import {defineConfig} from 'vitest/config';",
        '',
        'const projectRoot = process.cwd();',
        'const r = (rel) => path.resolve(projectRoot, rel);',
        '',
        'export default defineConfig({',
        '    resolve: {',
        '        alias: {',
        "            '#build': r('.nuxt'),",
        "            '@app': r('app'),",
        "            '@electron': r('electron'),",
        "            '@electron-worker-bundles': r('packages/electron-worker-bundles'),",
        "            '@contracts': r('packages/contracts'),",
        "            '@document-store': r('packages/document-store'),",
        "            '@node-runtime': r('packages/node-runtime'),",
        "            '@pdf-core': r('packages/pdf-core'),",
        "            '@djvu-core': r('packages/djvu-core'),",
        "            '@ocr-core': r('packages/ocr-core'),",
        "            '@wasm-runtime': r('packages/wasm-runtime'),",
        "            '@evb/scan-cleanup': r('packages/scan-cleanup'),",
        "            '@evb/scan-cleanup/core': r('packages/scan-cleanup/core'),",
        "            '@evb/scan-cleanup/adapters': r('packages/scan-cleanup/adapters'),",
        "            '@i18n-core': r('packages/i18n-core'),",
        "            '@i18n-app': r('packages/i18n-app'),",
        "            '@releaseSelection': r('packages/release-selection'),",
        "            '@usageAnalytics': r('packages/usage-analytics'),",
        "            '@scripts': r('scripts'),",
        "            '@server': r('server'),",
        "            '@landing': r('landing'),",
        "            '~/i18n': r('landing/app/i18n'),",
        "            '~/types/i18nComposer': r('landing/app/types/i18nComposer.ts'),",
        "            '@tests': r('tests'),",
        "            '@root-package': r('package.json'),",
        "            electron: r('tests/mocks/electron.ts'),",
        '        },',
        '    },',
        '    test: {',
        "        name: 'unit-core',",
        `        include: ${includeLiteral},`,
        "        exclude: ['tests/unit/electron/bundleIntegrity.test.ts'],",
        '        globals: false,',
        '        isolate: false,',
        "        pool: 'threads',",
        '        testTimeout: 30_000,',
        '        hookTimeout: 60_000,',
        "        setupFiles: ['tests/setup.ts', 'tests/setupDesktopWasmPins.ts'],",
        '    },',
        '});',
        '',
    ].join('\n');
}

/**
 * Parses a StrykerJS JSON report into canonical mutant entries.
 * @param {unknown} rawReport
 * @returns {IMutantEntry[]}
 */
export function parseStrykerJsonReport(rawReport) {
    if (!rawReport || typeof rawReport !== 'object') {
        return [];
    }
    const files = /** @type {{files?: Record<string, {mutants?: Array<Record<string, unknown>>}>}} */ (rawReport).files;
    if (!files || typeof files !== 'object') {
        return [];
    }
    /** @type {IMutantEntry[]} */
    const entries = [];
    for (const [fileName, fileRecord] of Object.entries(files)) {
        const mutants = Array.isArray(fileRecord?.mutants) ? fileRecord.mutants : [];
        for (const mutant of mutants) {
            const status = typeof mutant.status === 'string' ? mutant.status : 'RuntimeError';
            const location = /** @type {{start?: {line?: number}} | undefined} */ (mutant.location);
            entries.push({
                bucket: classifyStrykerMutantStatus(status),
                id: typeof mutant.id === 'string' ? mutant.id : undefined,
                file: fileName,
                line: typeof location?.start?.line === 'number' ? location.start.line : undefined,
                mutator: typeof mutant.mutatorName === 'string' ? mutant.mutatorName : undefined,
                replacement: typeof mutant.replacement === 'string' ? mutant.replacement : undefined,
                status,
            });
        }
    }
    return entries;
}

/**
 * Parses a cargo-mutants `outcomes.json` payload into canonical mutant entries
 * and extracts baseline duration if present.
 * @param {unknown} rawOutcomes
 * @returns {{entries: IMutantEntry[], baselineMs: number}}
 */
export function parseCargoMutantsOutcomes(rawOutcomes) {
    if (!rawOutcomes || typeof rawOutcomes !== 'object') {
        return { entries: [], baselineMs: 0 };
    }
    const outcomes = /** @type {{outcomes?: Array<Record<string, unknown>>}} */ (rawOutcomes).outcomes;
    if (!Array.isArray(outcomes)) {
        return { entries: [], baselineMs: 0 };
    }
    /** @type {IMutantEntry[]} */
    const entries = [];
    let baselineMs = 0;

    for (const outcome of outcomes) {
        const scenario = outcome.scenario;
        if (scenario === 'Baseline') {
            const phaseResults = Array.isArray(outcome.phase_results) ? outcome.phase_results : [];
            for (const phase of phaseResults) {
                const duration = typeof phase?.duration === 'number' ? phase.duration : 0;
                baselineMs += duration * 1000;
            }
            continue;
        }
        const summary = typeof outcome.summary === 'string' ? outcome.summary : 'Failure';
        const mutantInfo =
            scenario && typeof scenario === 'object' && 'Mutant' in scenario
                ? /** @type {Record<string, unknown>} */ (scenario.Mutant)
                : null;
        const span = /** @type {{start?: {line?: number}} | undefined} */ (mutantInfo?.span);
        entries.push({
            bucket: classifyCargoMutantsOutcome(summary),
            file: typeof mutantInfo?.file === 'string' ? mutantInfo.file : undefined,
            line: typeof span?.start?.line === 'number' ? span.start.line : undefined,
            mutator: typeof mutantInfo?.function === 'object' ? JSON.stringify(mutantInfo.function) : undefined,
            replacement: typeof mutantInfo?.replacement === 'string' ? mutantInfo.replacement : undefined,
            status: summary,
        });
    }

    return { entries, baselineMs };
}

/**
 * @param {string} repoRoot
 * @returns {string}
 */
function createScratchDir(repoRoot) {
    // Keep scratch inside the repository so generated Vitest configs resolve
    // `vitest/config` from `repoRoot/node_modules` even when TMPDIR is `/var/folders/...`.
    const baseDir = path.join(repoRoot, '.devkit', 'tmp');
    mkdirSync(baseDir, { recursive: true });
    return mkdtempSync(path.join(baseDir, 'evb-mutation-'));
}

/**
 * Parses total instrumented mutant count from Stryker stdout/stderr output.
 * @param {string} output
 * @returns {number}
 */
export function parseStrykerInstrumentedCount(output) {
    const match = /Instrumented\s+\d+\s+source file\(s\)\s+with\s+(\d+)\s+mutant\(s\)/u.exec(output);
    return match?.[1] ? Number.parseInt(match[1], 10) : 0;
}

/**
 * Extracts 1-based line numbers of likely executable code lines (excluding blank
 * lines, comments, and pure imports) for deterministic line-range capping.
 * @param {string} sourceText
 * @returns {number[]}
 */
function extractMutableCandidateLines(sourceText) {
    const lines = sourceText.split(/\r?\n/u);
    /** @type {number[]} */
    const candidates = [];
    for (let index = 0; index < lines.length; index += 1) {
        const trimmed = (lines[index] ?? '').trim();
        if (
            !trimmed ||
            trimmed.startsWith('//') ||
            trimmed.startsWith('/*') ||
            trimmed.startsWith('*') ||
            trimmed.startsWith('import ') ||
            trimmed.startsWith('export type ') ||
            trimmed === '{' ||
            trimmed === '}' ||
            trimmed === '};'
        ) {
            continue;
        }
        candidates.push(index + 1);
    }
    return candidates;
}

/**
 * Builds line-ranged `--mutate` specs from discovered mutant lines so Stryker
 * never exceeds `maxMutants` when exact line counts are available.
 * @param {string} targetFile
 * @param {string} repoRoot
 * @param {number} discoveredTotal
 * @param {number} maxMutants
 * @param {number} seed
 * @param {readonly IMutantEntry[]} [dryEntries]
 * @returns {string}
 */
export function buildCappedStrykerMutateSpec(targetFile, repoRoot, discoveredTotal, maxMutants, seed, dryEntries = []) {
    if (discoveredTotal <= maxMutants) {
        return targetFile;
    }
    if (dryEntries.length > 0) {
        /** @type {Map<number, number>} */
        const countsByLine = new Map();
        for (const entry of dryEntries) {
            if (typeof entry.line === 'number' && entry.line > 0) {
                countsByLine.set(entry.line, (countsByLine.get(entry.line) ?? 0) + 1);
            }
        }
        const eligibleLines = [...countsByLine.keys()].sort((a, b) => a - b);
        const { selected: shuffledLines } = sampleWithCap(eligibleLines, eligibleLines.length, seed);
        /** @type {number[]} */
        const chosenLines = [];
        let totalSelected = 0;
        for (const line of shuffledLines) {
            const count = countsByLine.get(line) ?? 0;
            if (count > 0 && totalSelected + count <= maxMutants) {
                chosenLines.push(line);
                totalSelected += count;
                if (totalSelected === maxMutants) {
                    break;
                }
            }
        }
        if (chosenLines.length > 0) {
            chosenLines.sort((a, b) => a - b);
            return chosenLines.map((line) => `${targetFile}:${line}-${line}`).join(',');
        }
    }
    const sourcePath = path.resolve(repoRoot, targetFile);
    if (!existsSync(sourcePath)) {
        return targetFile;
    }
    const candidateLines = extractMutableCandidateLines(readFileSync(sourcePath, 'utf8'));
    if (candidateLines.length === 0) {
        return targetFile;
    }
    const avgMutantsPerLine = Math.max(1, discoveredTotal / candidateLines.length);
    const lineBudget = Math.max(1, Math.floor(maxMutants / avgMutantsPerLine));
    const { selected: chosenLines } = sampleWithCap(candidateLines, lineBudget, seed);
    chosenLines.sort((a, b) => a - b);
    return chosenLines.map((line) => `${targetFile}:${line}-${line}`).join(',');
}

/**
 * Executes a TypeScript mutation run via pinned `pnpm dlx` StrykerJS.
 * @param {IMutationCliOptions} options
 * @param {string} repoRoot
 * @param {string} scratchDir
 */
function executeTsMutationRun(options, repoRoot, scratchDir) {
    const setupStart = performance.now();
    const dryPlan = buildTsCommandPlan(options, scratchDir, { dryRunOnly: true });
    writeFileSync(dryPlan.vitestConfigPath, renderUnitCoreVitestConfig(options.testFile), 'utf8');
    const setupMs = performance.now() - setupStart;

    if (options.dryRun) {
        const fullPlan = buildTsCommandPlan(options, scratchDir);
        return {
            exitCode: 0,
            report: summarizeMutationReport({
                mode: 'ts',
                targetFile: options.targetFile,
                testFile: options.testFile,
                caps: { maxMutants: options.maxMutants, timeoutSec: options.timeoutSec, seed: options.seed },
                dryRun: true,
                entries: [],
                unexaminedTail: 0,
                timings: { setupMs, baselineMs: 0, executionMs: 0 },
                commandPlan: { command: fullPlan.command, args: fullPlan.args },
            }),
        };
    }

    const deadlineMs = Date.now() + options.timeoutSec * 1000;
    const baselineStart = performance.now();
    const baselineResult = spawnSync(dryPlan.command, dryPlan.args, {
        cwd: repoRoot,
        env: { ...process.env, ...dryPlan.env },
        encoding: 'utf8',
        timeout: Math.max(1000, deadlineMs - Date.now()),
    });
    const baselineMs = performance.now() - baselineStart;

    if (baselineResult.error || baselineResult.status !== 0) {
        const message =
            baselineResult.error?.message ??
            `Stryker baseline dry-run failed (exit ${baselineResult.status}): ${(baselineResult.stderr || baselineResult.stdout || '').trim().slice(-600)}`;
        return {
            exitCode: 2,
            report: summarizeMutationReport({
                mode: 'ts',
                targetFile: options.targetFile,
                testFile: options.testFile,
                caps: { maxMutants: options.maxMutants, timeoutSec: options.timeoutSec, seed: options.seed },
                dryRun: false,
                entries: [{ bucket: 'toolError', file: options.targetFile, status: 'BaselineFailed' }],
                unexaminedTail: 0,
                timings: { setupMs, baselineMs, executionMs: 0 },
                toolErrorMessage: message,
                commandPlan: { command: dryPlan.command, args: dryPlan.args },
            }),
        };
    }

    let discoveredTotal = parseStrykerInstrumentedCount(`${baselineResult.stdout ?? ''}\n${baselineResult.stderr ?? ''}`);
    let dryEntries = /** @type {IMutantEntry[]} */ ([]);
    if (existsSync(dryPlan.reportJsonPath)) {
        dryEntries = parseStrykerJsonReport(JSON.parse(readFileSync(dryPlan.reportJsonPath, 'utf8')));
        discoveredTotal = Math.max(discoveredTotal, dryEntries.length);
        rmSync(dryPlan.reportJsonPath, { force: true });
    }

    const mutateSpec = buildCappedStrykerMutateSpec(
        options.targetFile,
        repoRoot,
        discoveredTotal,
        options.maxMutants,
        options.seed,
        dryEntries,
    );

    const remainingMs = deadlineMs - Date.now();
    if (remainingMs <= 1000) {
        return {
            exitCode: 2,
            report: summarizeMutationReport({
                mode: 'ts',
                targetFile: options.targetFile,
                testFile: options.testFile,
                caps: { maxMutants: options.maxMutants, timeoutSec: options.timeoutSec, seed: options.seed },
                dryRun: false,
                entries: [{ bucket: 'timeout', file: options.targetFile, status: 'WallClockCap' }],
                unexaminedTail: discoveredTotal,
                timings: { setupMs, baselineMs, executionMs: 0 },
                toolErrorMessage: `Wall-clock timeout cap (${options.timeoutSec}s) exhausted during baseline.`,
            }),
        };
    }

    const execPlan = buildTsCommandPlan(options, scratchDir, { mutateSpec });
    const execStart = performance.now();
    const execResult = spawnSync(execPlan.command, execPlan.args, {
        cwd: repoRoot,
        env: { ...process.env, ...execPlan.env },
        encoding: 'utf8',
        timeout: remainingMs,
    });
    const executionMs = performance.now() - execStart;

    let entries = /** @type {IMutantEntry[]} */ ([]);
    if (existsSync(execPlan.reportJsonPath)) {
        entries = parseStrykerJsonReport(JSON.parse(readFileSync(execPlan.reportJsonPath, 'utf8')));
    }

    let toolErrorMessage = /** @type {string | null} */ (null);
    let exitCode = 0;
    if (execResult.error) {
        toolErrorMessage = execResult.error.message;
        entries.push({ bucket: 'toolError', file: options.targetFile, status: 'RunnerError' });
        exitCode = 2;
    } else if (execResult.status !== 0 && entries.length === 0) {
        toolErrorMessage = `Stryker exited with status ${execResult.status}: ${(execResult.stderr || execResult.stdout || '').trim().slice(-600)}`;
        entries.push({ bucket: 'toolError', file: options.targetFile, status: 'RunnerError' });
        exitCode = 2;
    }

    const unexaminedTail = Math.max(0, discoveredTotal - entries.length);

    return {
        exitCode,
        report: summarizeMutationReport({
            mode: 'ts',
            targetFile: options.targetFile,
            testFile: options.testFile,
            caps: { maxMutants: options.maxMutants, timeoutSec: options.timeoutSec, seed: options.seed },
            dryRun: false,
            entries,
            unexaminedTail,
            timings: { setupMs, baselineMs, executionMs },
            toolErrorMessage,
            commandPlan: { command: execPlan.command, args: execPlan.args },
        }),
    };
}

/**
 * Executes a Rust mutation run via `cargo mutants --config scripts/mutation/mutants.toml`.
 * @param {IMutationCliOptions} options
 * @param {string} repoRoot
 * @param {string} scratchDir
 */
function executeRustMutationRun(options, repoRoot, scratchDir) {
    const setupStart = performance.now();
    let diffFilePath = /** @type {string | null} */ (null);
    if (options.inDiff && !options.dryRun) {
        const diffOutput = spawnSync('git', ['diff', '--relative=native', options.inDiff, '--', options.targetFile], {
            cwd: repoRoot,
            encoding: 'utf8',
        });
        if (diffOutput.status !== 0) {
            const setupMs = performance.now() - setupStart;
            return {
                exitCode: 2,
                report: summarizeMutationReport({
                    mode: 'rust',
                    targetFile: options.targetFile,
                    rustPackage: options.rustPackage,
                    caps: { maxMutants: options.maxMutants, timeoutSec: options.timeoutSec, seed: options.seed },
                    dryRun: false,
                    entries: [{ bucket: 'toolError', file: options.targetFile, status: 'GitDiffFailed' }],
                    unexaminedTail: 0,
                    timings: { setupMs, baselineMs: 0, executionMs: 0 },
                    toolErrorMessage: `git diff ${options.inDiff} -- ${options.targetFile} failed: ${(diffOutput.stderr || '').trim()}`,
                }),
            };
        }
        diffFilePath = path.join(scratchDir, 'in-diff.patch');
        writeFileSync(diffFilePath, diffOutput.stdout, 'utf8');
    }

    const plan = buildRustCommandPlan(options, scratchDir, {
        diffFilePath: options.inDiff ? (diffFilePath ?? path.join(scratchDir, 'in-diff.patch')) : null,
    });
    const setupMs = performance.now() - setupStart;

    if (options.dryRun) {
        return {
            exitCode: 0,
            report: summarizeMutationReport({
                mode: 'rust',
                targetFile: options.targetFile,
                rustPackage: options.rustPackage,
                caps: { maxMutants: options.maxMutants, timeoutSec: options.timeoutSec, seed: options.seed },
                dryRun: true,
                entries: [],
                unexaminedTail: 0,
                timings: { setupMs, baselineMs: 0, executionMs: 0 },
                commandPlan: { command: plan.command, args: plan.args },
            }),
        };
    }

    const versionCheck = spawnSync('cargo', ['mutants', '--version'], {
        cwd: repoRoot,
        encoding: 'utf8',
    });
    if (versionCheck.error || versionCheck.status !== 0) {
        return {
            exitCode: 2,
            report: summarizeMutationReport({
                mode: 'rust',
                targetFile: options.targetFile,
                rustPackage: options.rustPackage,
                caps: { maxMutants: options.maxMutants, timeoutSec: options.timeoutSec, seed: options.seed },
                dryRun: false,
                entries: [{ bucket: 'toolError', file: options.targetFile, status: 'ToolMissing' }],
                unexaminedTail: 0,
                timings: { setupMs, baselineMs: 0, executionMs: 0 },
                toolErrorMessage: `cargo-mutants is not installed. Install pinned version with: cargo install --locked cargo-mutants --version ${PINNED_TOOL_VERSIONS.cargoMutants}`,
                commandPlan: { command: plan.command, args: plan.args },
            }),
        };
    }

    const deadlineMs = Date.now() + options.timeoutSec * 1000;
    const listPlan = buildRustCommandPlan(options, scratchDir, { diffFilePath, listOnly: true });
    const listResult = spawnSync(listPlan.command, listPlan.args, {
        cwd: repoRoot,
        encoding: 'utf8',
        timeout: Math.max(1000, deadlineMs - Date.now()),
    });
    let parsedList = /** @type {unknown[] | null} */ (null);
    if (!listResult.error && listResult.status === 0 && listResult.stdout.trim()) {
        try {
            const parsed = JSON.parse(listResult.stdout);
            if (Array.isArray(parsed)) {
                parsedList = parsed;
            }
        } catch {
            parsedList = null;
        }
    }
    if (parsedList === null) {
        const message =
            listResult.error?.message ??
            `cargo-mutants discovery failed (exit ${listResult.status}): ${(listResult.stderr || listResult.stdout || '').trim().slice(-600)}`;
        return {
            exitCode: 2,
            report: summarizeMutationReport({
                mode: 'rust',
                targetFile: options.targetFile,
                rustPackage: options.rustPackage,
                caps: { maxMutants: options.maxMutants, timeoutSec: options.timeoutSec, seed: options.seed },
                dryRun: false,
                entries: [{ bucket: 'toolError', file: options.targetFile, status: 'DiscoveryFailed' }],
                unexaminedTail: 0,
                timings: { setupMs, baselineMs: 0, executionMs: 0 },
                toolErrorMessage: message,
                commandPlan: { command: listPlan.command, args: listPlan.args },
            }),
        };
    }
    const totalListed = parsedList.length;

    const remainingMs = deadlineMs - Date.now();
    if (remainingMs <= 1000) {
        return {
            exitCode: 2,
            report: summarizeMutationReport({
                mode: 'rust',
                targetFile: options.targetFile,
                rustPackage: options.rustPackage,
                caps: { maxMutants: options.maxMutants, timeoutSec: options.timeoutSec, seed: options.seed },
                dryRun: false,
                entries: [{ bucket: 'timeout', file: options.targetFile, status: 'WallClockCap' }],
                unexaminedTail: totalListed,
                timings: { setupMs, baselineMs: 0, executionMs: 0 },
                toolErrorMessage: `Wall-clock timeout cap (${options.timeoutSec}s) exhausted during Rust discovery.`,
                commandPlan: { command: listPlan.command, args: listPlan.args },
            }),
        };
    }

    const shardCount = totalListed > options.maxMutants ? Math.ceil(totalListed / options.maxMutants) : 1;
    const shardArg = shardCount > 1 ? `1/${shardCount}` : null;
    const execPlan = buildRustCommandPlan(options, scratchDir, { diffFilePath, shard: shardArg });

    const execStart = performance.now();
    const execResult = spawnSync(execPlan.command, execPlan.args, {
        cwd: repoRoot,
        encoding: 'utf8',
        timeout: remainingMs,
    });
    const totalExecMs = performance.now() - execStart;

    const outcomesPath = path.join(execPlan.outputDir, 'mutants.out', 'outcomes.json');
    let parsedOutcomes = { entries: /** @type {IMutantEntry[]} */ ([]), baselineMs: 0 };
    if (existsSync(outcomesPath)) {
        parsedOutcomes = parseCargoMutantsOutcomes(JSON.parse(readFileSync(outcomesPath, 'utf8')));
    }

    const unexaminedTail = Math.max(0, totalListed - parsedOutcomes.entries.length);
    const executionMs = Math.max(0, totalExecMs - parsedOutcomes.baselineMs);

    // cargo-mutants exits 2 when mutants survive and 3 when mutants time out;
    // advisory mode treats both as exit 0 when outcomes were recorded.
    let exitCode = 0;
    let toolErrorMessage = /** @type {string | null} */ (null);
    const advisoryStatus = execResult.status === 0 || execResult.status === 2 || execResult.status === 3;
    if (execResult.error) {
        exitCode = 2;
        toolErrorMessage = execResult.error.message;
        parsedOutcomes.entries.push({ bucket: 'toolError', file: options.targetFile, status: 'RunnerError' });
    } else if (!advisoryStatus) {
        exitCode = 2;
        toolErrorMessage = `cargo-mutants exited with status ${execResult.status}: ${(execResult.stderr || execResult.stdout || '').trim().slice(-600)}`;
        parsedOutcomes.entries.push({ bucket: 'toolError', file: options.targetFile, status: 'RunnerError' });
    }

    return {
        exitCode,
        report: summarizeMutationReport({
            mode: 'rust',
            targetFile: options.targetFile,
            rustPackage: options.rustPackage,
            caps: { maxMutants: options.maxMutants, timeoutSec: options.timeoutSec, seed: options.seed },
            dryRun: false,
            entries: parsedOutcomes.entries,
            unexaminedTail,
            timings: {
                setupMs,
                baselineMs: parsedOutcomes.baselineMs,
                executionMs,
            },
            toolErrorMessage,
            commandPlan: { command: execPlan.command, args: execPlan.args },
        }),
    };
}

function printUsage() {
    process.stdout.write(
        [
            'Usage:',
            '  node scripts/mutation/run.mjs --ts <file> [--test <testFile>] [--max-mutants 50] [--timeout-sec 300] [--seed 2106] [--dry-run] [--json-out <path>]',
            '  node scripts/mutation/run.mjs --rust <package> --file <path> [--in-diff <base>] [--max-mutants 30] [--timeout-sec 900] [--dry-run] [--json-out <path>]',
            '',
            'Hard caps:',
            `  TS:   maxMutants <= ${HARD_CAPS.ts.maxMutants}, timeoutSec <= ${HARD_CAPS.ts.timeoutSec}, single file scope`,
            `  Rust: maxMutants <= ${HARD_CAPS.rust.maxMutants}, timeoutSec <= ${HARD_CAPS.rust.timeoutSec}, single package + single file scope`,
            '',
        ].join('\n'),
    );
}

/**
 * @param {readonly string[]} argv
 * @param {string} [repoRoot]
 * @returns {number}
 */
export function main(argv = process.argv.slice(2), repoRoot = process.cwd()) {
    if (argv.includes('--help') || argv.includes('-h')) {
        printUsage();
        return 0;
    }

    /** @type {IMutationCliOptions} */
    let options;
    try {
        options = parseMutationCliArgs(argv);
    } catch (error) {
        process.stderr.write(`Error: ${error instanceof Error ? error.message : String(error)}\n`);
        return 1;
    }

    if (!options.dryRun && !existsSync(path.resolve(repoRoot, options.targetFile))) {
        process.stderr.write(`Error: Target file does not exist: ${options.targetFile}\n`);
        return 1;
    }
    if (!options.dryRun && options.testFile && !existsSync(path.resolve(repoRoot, options.testFile))) {
        process.stderr.write(`Error: Test file does not exist: ${options.testFile}\n`);
        return 1;
    }

    const scratchDir = createScratchDir(repoRoot);
    try {
        const result =
            options.mode === 'ts'
                ? executeTsMutationRun(options, repoRoot, scratchDir)
                : executeRustMutationRun(options, repoRoot, scratchDir);

        const jsonText = `${JSON.stringify(result.report, null, 2)}\n`;
        if (options.jsonOut) {
            const outPath = path.resolve(repoRoot, options.jsonOut);
            mkdirSync(path.dirname(outPath), { recursive: true });
            writeFileSync(outPath, jsonText, 'utf8');
        }
        process.stdout.write(`${formatHumanSummary(result.report)}\n\n${jsonText}`);
        return result.exitCode;
    } finally {
        rmSync(scratchDir, { recursive: true, force: true });
    }
}

const isDirectExecution = process.argv[1] !== undefined && path.resolve(process.argv[1]) === fileURLToPath(import.meta.url);
if (isDirectExecution) {
    process.exitCode = main();
}
