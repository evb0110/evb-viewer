#!/usr/bin/env node
import { spawnSync } from 'node:child_process';
import { fileURLToPath } from 'node:url';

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
 * Builds the Cargo command sequence for running Rust workspace tests.
 * Uses `cargo nextest run` + `cargo test --doc` when nextest is available and
 * compatible with the requested CLI arguments; otherwise falls back to
 * `cargo test`.
 *
 * @param {{
 *   extraArgs?: string[];
 *   nextestAvailable: boolean;
 * }} options
 * @returns {TRustTestCommand[]}
 */
export function selectRustTestCommands({ extraArgs = [], nextestAvailable }) {
    const manifestArgs = hasManifestPath(extraArgs) ? [] : DEFAULT_MANIFEST_ARGS;
    const scopeArgs = hasPackageFilter(extraArgs) ? [] : ['--workspace'];
    const baseArgs = [...manifestArgs, ...scopeArgs, '--locked'];

    if (!nextestAvailable || hasIncompatibleNextestFlag(extraArgs)) {
        return [
            {
                command: 'cargo',
                args: ['test', ...baseArgs, ...extraArgs],
            },
        ];
    }

    const nextestCommand = {
        command: 'cargo',
        args: ['nextest', 'run', ...baseArgs, ...extraArgs],
    };

    if (isHelpOrVersionRequest(extraArgs)) {
        return [nextestCommand];
    }

    return [
        nextestCommand,
        {
            command: 'cargo',
            args: ['test', '--doc', ...baseArgs, ...extraArgs],
        },
    ];
}

/**
 * @param {{
 *   extraArgs?: string[];
 *   runCommand?: typeof spawnSync;
 * }} [options]
 * @returns {number}
 */
export function runRustTests({ extraArgs = process.argv.slice(2), runCommand = spawnSync } = {}) {
    const nextestAvailable = hasCargoNextest(runCommand);
    const commands = selectRustTestCommands({
        extraArgs,
        nextestAvailable,
    });

    for (const { command, args } of commands) {
        const result = runCommand(command, args, {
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
