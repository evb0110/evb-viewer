#!/usr/bin/env node
import { spawnSync } from 'node:child_process';
import { fileURLToPath } from 'node:url';
import { resolveHostResourceBudget } from './lib/host-resource-budget.mjs';

const DEFAULT_MANIFEST_ARGS = ['--manifest-path', 'native/Cargo.toml'];
const NEXTEST_INCOMPATIBLE_FLAGS = new Set(['--doc', '--show-output', '--test-threads']);

/**
 * @typedef {{
 *   command: string;
 *   args: string[];
 * }} TRustTestCommand
 */

/**
 * @param {(command: string, args: string[], options?: object) => {status?: number | null}} [runCommand]
 * @returns {boolean}
 */
export function hasCargoNextest(runCommand = spawnSync) {
    const result = runCommand('cargo', ['nextest', '--version'], {
        encoding: 'utf8',
        stdio: 'ignore',
    });
    return result?.status === 0;
}

/**
 * @param {string[]} extraArgs
 * @returns {boolean}
 */
function hasIncompatibleNextestFlag(extraArgs) {
    return extraArgs.some((arg) => {
        if (NEXTEST_INCOMPATIBLE_FLAGS.has(arg)) {
            return true;
        }
        return arg.startsWith('--test-threads=');
    });
}

/**
 * @param {string[]} extraArgs
 * @returns {boolean}
 */
function hasPackageFilter(extraArgs) {
    return extraArgs.some((arg) => arg === '-p' || arg === '--package' || arg.startsWith('--package='));
}

/**
 * @param {string[]} extraArgs
 * @returns {boolean}
 */
function hasManifestPath(extraArgs) {
    return extraArgs.some((arg) => arg === '--manifest-path' || arg.startsWith('--manifest-path='));
}

/**
 * @param {string[]} extraArgs
 * @returns {boolean}
 */
function isHelpOrVersionRequest(extraArgs) {
    return extraArgs.some((arg) => arg === '--help' || arg === '-h' || arg === '--version' || arg === '-V');
}

/**
 * Rewrites nextest-only flags (`--cargo-profile <p>` / `--cargo-profile=<p>`)
 * into `cargo test` flags (`--profile <p>`) and strips `--no-doc`.
 * @param {string[]} args
 * @returns {string[]}
 */
function adaptArgsForCargoTest(args) {
    /** @type {string[]} */
    const adapted = [];
    for (let index = 0; index < args.length; index += 1) {
        const arg = args[index] ?? '';
        if (arg === '--no-doc') {
            continue;
        }
        if (arg === '--cargo-profile') {
            adapted.push('--profile');
            if (index + 1 < args.length) {
                adapted.push(args[index + 1] ?? '');
                index += 1;
            }
            continue;
        }
        if (arg.startsWith('--cargo-profile=')) {
            adapted.push(`--profile=${arg.slice('--cargo-profile='.length)}`);
            continue;
        }
        adapted.push(arg);
    }
    return adapted;
}

/**
 * Builds the Cargo command sequence for running Rust workspace tests.
 * Uses `cargo nextest run` + `cargo test --doc` when nextest is available and
 * compatible with the requested CLI arguments; otherwise falls back to
 * `cargo test`. Passing `--no-doc` skips the separate doctest pass.
 *
 * @param {{
 *   extraArgs?: string[];
 *   nextestAvailable: boolean;
 * }} options
 * @returns {TRustTestCommand[]}
 */
export function selectRustTestCommands({ extraArgs = [], nextestAvailable }) {
    const skipDocTests = extraArgs.includes('--no-doc');
    const nextestArgs = extraArgs.filter((arg) => arg !== '--no-doc');
    const cargoTestArgs = adaptArgsForCargoTest(extraArgs);
    const manifestArgs = hasManifestPath(nextestArgs) ? [] : DEFAULT_MANIFEST_ARGS;
    const scopeArgs = hasPackageFilter(nextestArgs) ? [] : ['--workspace'];
    const baseArgs = [...manifestArgs, ...scopeArgs, '--locked'];

    if (!nextestAvailable || hasIncompatibleNextestFlag(nextestArgs)) {
        return [
            {
                command: 'cargo',
                args: ['test', ...baseArgs, ...cargoTestArgs],
            },
        ];
    }

    const nextestCommand = {
        command: 'cargo',
        args: ['nextest', 'run', ...baseArgs, ...nextestArgs],
    };

    if (isHelpOrVersionRequest(nextestArgs) || skipDocTests) {
        return [nextestCommand];
    }

    return [
        nextestCommand,
        {
            command: 'cargo',
            args: ['test', '--doc', ...baseArgs, ...cargoTestArgs],
        },
    ];
}

/**
 * @param {string[]} extraArgs
 * @returns {boolean}
 */
function hasExplicitJobsFlag(extraArgs) {
    return extraArgs.some((arg) => arg === '-j' || arg === '--jobs' || arg.startsWith('--jobs=') || /^-j\d+$/u.test(arg));
}

/**
 * @param {string[]} extraArgs
 * @returns {boolean}
 */
function hasExplicitTestThreadsFlag(extraArgs) {
    return extraArgs.some((arg) => arg === '--test-threads' || arg.startsWith('--test-threads='));
}

/**
 * Builds the child environment for Rust compilation and test execution, capping
 * Cargo build jobs and test thread counts on memory-constrained hosts/containers
 * unless explicitly overridden by the caller.
 *
 * @param {{
 *   budget?: import('./lib/host-resource-budget.mjs').IHostResourceBudget;
 *   env?: NodeJS.ProcessEnv;
 *   extraArgs?: string[];
 * }} [options]
 * @returns {NodeJS.ProcessEnv}
 */
export function buildRustTestEnv({ env = process.env, extraArgs = [], budget = resolveHostResourceBudget({ env }) } = {}) {
    /** @type {NodeJS.ProcessEnv} */
    const childEnv = { ...env };
    if (budget.cargoBuildJobs !== null && !childEnv.CARGO_BUILD_JOBS && !hasExplicitJobsFlag(extraArgs)) {
        childEnv.CARGO_BUILD_JOBS = String(budget.cargoBuildJobs);
    }
    if (budget.rustTestThreads !== null && !hasExplicitTestThreadsFlag(extraArgs)) {
        if (!childEnv.NEXTEST_TEST_THREADS) {
            childEnv.NEXTEST_TEST_THREADS = String(budget.rustTestThreads);
        }
        if (!childEnv.RUST_TEST_THREADS) {
            childEnv.RUST_TEST_THREADS = String(budget.rustTestThreads);
        }
    }
    return childEnv;
}

/**
 * @param {{
 *   env?: NodeJS.ProcessEnv;
 *   extraArgs?: string[];
 *   runCommand?: typeof spawnSync;
 * }} [options]
 * @returns {number}
 */
export function runRustTests({ env = process.env, extraArgs = process.argv.slice(2), runCommand = spawnSync } = {}) {
    const nextestAvailable = hasCargoNextest(runCommand);
    const commands = selectRustTestCommands({
        extraArgs,
        nextestAvailable,
    });
    const childEnv = buildRustTestEnv({ env, extraArgs });

    for (const { command, args } of commands) {
        const result = runCommand(command, args, {
            env: childEnv,
            stdio: 'inherit',
        });
        if (result.error) {
            console.error(result.error);
            return 1;
        }
        if (result.signal) {
            process.kill(process.pid, result.signal);
            return 1;
        }
        if ((result.status ?? 1) !== 0) {
            return result.status ?? 1;
        }
    }

    return 0;
}

if (process.argv[1] === fileURLToPath(import.meta.url)) {
    process.exit(runRustTests());
}
