import { execFileSync } from 'node:child_process';
import { getCliErrorMessage } from '../lib/cli-error.mjs';

/**
 * Dependency-free process and timing primitives shared across release scripts,
 * including scripts executed inside `publication_policy`'s `scripts`-only
 * sparse checkout.
 */

/**
 * @param {string} command
 * @param {string[]} args
 * @param {import('node:child_process').ExecFileSyncOptions} [options]
 */
export function run(command, args, options = {}) {
    const output = execFileSync(command, args, {
        cwd: process.cwd(),
        encoding: 'utf8',
        stdio: ['ignore', 'pipe', 'pipe'],
        ...options,
    });

    if (output == null) {
        return '';
    }

    return String(output).trim();
}

/** @param {number} milliseconds */
export function sleep(milliseconds) {
    return new Promise((resolvePromise) => setTimeout(resolvePromise, milliseconds));
}

export const errorMessage = getCliErrorMessage;
