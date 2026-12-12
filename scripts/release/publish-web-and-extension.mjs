#!/usr/bin/env node
// Runs the post-release web deploys (Vercel + Yandex mirror) and Chrome
// extension build concurrently while preserving clean-worktree invariants:
// - Vercel and Yandex always run in parallel (Yandex builds from `git archive`
//   in an isolated scratch directory and never writes to the repo root).
// - The Chrome extension build (`nuxi generate` + `public/wasm` promotion)
//   starts once Yandex finishes on standard remote Vercel deploys (after
//   Vercel's initial clean-tree check), or waits for both deploys when
//   `SENTRY_BROWSER_DSN` forces a local prebuilt Vercel build in the repo root.

import {spawn} from 'node:child_process';
import path from 'node:path';
import {fileURLToPath} from 'node:url';
import {getCliErrorMessage} from '../lib/cli-error.mjs';

const defaultProjectRoot = path.resolve(import.meta.dirname, '../..');

/** @typedef {'vercel' | 'yandex' | 'extension'} TPublishTargetId */

/**
 * @typedef {object} IPublishTarget
 * @property {string[]} args
 * @property {string} command
 * @property {TPublishTargetId} id
 * @property {string} label
 */

/**
 * @typedef {object} ITargetOutcome
 * @property {number} durationMs
 * @property {Error | null} error
 * @property {number} exitCode
 * @property {TPublishTargetId} id
 * @property {string} label
 */

/**
 * @param {string[]} argv
 */
export function parsePublishWebAndExtensionArgs(argv) {
    const allowed = new Set(['--skip-vercel', '--skip-yandex', '--skip-extension']);
    for (const arg of argv) {
        if (!allowed.has(arg)) {
            throw new Error(`Unknown argument: ${arg}. Supported flags: ${[...allowed].join(', ')}`);
        }
    }
    return {
        runExtension: !argv.includes('--skip-extension'),
        runVercel: !argv.includes('--skip-vercel'),
        runYandex: !argv.includes('--skip-yandex'),
    };
}

/**
 * @param {NodeJS.ProcessEnv} env
 * @returns {boolean}
 */
export function vercelMutatesProjectRoot(env = process.env) {
    return Boolean(env.SENTRY_BROWSER_DSN?.trim());
}

/**
 * @param {string} nodeExecPath
 * @returns {Record<TPublishTargetId, IPublishTarget>}
 */
export function buildPublishTargets(nodeExecPath = process.execPath) {
    return {
        extension: {
            args: ['scripts/build-browser-extension.mjs'],
            command: nodeExecPath,
            id: 'extension',
            label: 'Chrome extension',
        },
        vercel: {
            args: ['scripts/deployVercelPrivate.mjs', '--prod', '--logs'],
            command: nodeExecPath,
            id: 'vercel',
            label: 'Vercel web deploy',
        },
        yandex: {
            args: ['--import', 'tsx', 'scripts/deployYandex.ts'],
            command: nodeExecPath,
            id: 'yandex',
            label: 'Yandex mirror deploy',
        },
    };
}

/**
 * Streams a child stream line-by-line with a target prefix so concurrent logs
 * remain legible without losing trailing partial lines.
 * @param {NodeJS.ReadableStream | null} stream
 * @param {string} prefix
 * @param {{write: (chunk: string) => unknown}} destination
 */
function forwardPrefixedLines(stream, prefix, destination) {
    if (!stream) {
        return;
    }
    let buffered = '';
    stream.setEncoding('utf8');
    stream.on('data', (chunk) => {
        buffered += chunk;
        let newlineIndex = buffered.indexOf('\n');
        while (newlineIndex !== -1) {
            const line = buffered.slice(0, newlineIndex + 1);
            buffered = buffered.slice(newlineIndex + 1);
            destination.write(`${prefix}${line}`);
            newlineIndex = buffered.indexOf('\n');
        }
    });
    stream.on('end', () => {
        if (buffered.length > 0) {
            destination.write(`${prefix}${buffered}\n`);
            buffered = '';
        }
    });
}

/**
 * @param {IPublishTarget} target
 * @param {{cwd: string, env: NodeJS.ProcessEnv, stderr: {write: (chunk: string) => unknown}, stdout: {write: (chunk: string) => unknown}}} options
 * @returns {Promise<ITargetOutcome>}
 */
function runTargetSubprocess(target, {cwd, env, stderr, stdout}) {
    const startedAt = Date.now();
    const prefix = `[${target.id}] `;
    return new Promise((resolve) => {
        const child = spawn(target.command, target.args, {
            cwd,
            env,
            stdio: ['ignore', 'pipe', 'pipe'],
        });
        forwardPrefixedLines(child.stdout, prefix, stdout);
        forwardPrefixedLines(child.stderr, prefix, stderr);
        child.once('error', (error) => {
            resolve({
                durationMs: Date.now() - startedAt,
                error,
                exitCode: 1,
                id: target.id,
                label: target.label,
            });
        });
        child.once('close', (code, signal) => {
            const exitCode = code ?? 1;
            const error =
                exitCode === 0
                    ? null
                    : new Error(`${target.label} exited with ${signal ? `signal ${signal}` : `code ${String(exitCode)}`}`);
            resolve({
                durationMs: Date.now() - startedAt,
                error,
                exitCode,
                id: target.id,
                label: target.label,
            });
        });
    });
}

/**
 * @param {{
 *   argv?: string[],
 *   cwd?: string,
 *   env?: NodeJS.ProcessEnv,
 *   nodeExecPath?: string,
 *   runTarget?: (target: IPublishTarget) => Promise<ITargetOutcome>,
 *   stderr?: {write: (chunk: string) => unknown},
 *   stdout?: {write: (chunk: string) => unknown},
 * }} [options]
 * @returns {Promise<ITargetOutcome[]>}
 */
export async function runPublishWebAndExtension({
    argv = process.argv.slice(2),
    cwd = defaultProjectRoot,
    env = process.env,
    nodeExecPath = process.execPath,
    runTarget,
    stderr = process.stderr,
    stdout = process.stdout,
} = {}) {
    const flags = parsePublishWebAndExtensionArgs(argv);
    const targets = buildPublishTargets(nodeExecPath);
    const execute = runTarget ?? ((target) => runTargetSubprocess(target, {cwd, env, stderr, stdout}));
    const serializeExtensionAfterVercel = flags.runVercel && vercelMutatesProjectRoot(env);

    /** @type {Promise<ITargetOutcome> | null} */
    const vercelPromise = flags.runVercel ? execute(targets.vercel) : null;
    /** @type {Promise<ITargetOutcome> | null} */
    const yandexPromise = flags.runYandex ? execute(targets.yandex) : null;
    /** @type {Promise<ITargetOutcome> | null} */
    let extensionPromise = null;

    if (flags.runExtension) {
        if (serializeExtensionAfterVercel) {
            const upstream = [vercelPromise, yandexPromise].filter((promise) => promise !== null);
            extensionPromise = Promise.all(upstream).then(() => execute(targets.extension));
        } else if (yandexPromise && vercelPromise) {
            // Start the Chrome extension build as soon as Yandex succeeds; by then
            // Vercel is well past its initial clean-tree check. If Yandex fails
            // early, wait for Vercel too so nuxi's temporary `dist` symlink cannot
            // race with Vercel's clean-tree check.
            extensionPromise = yandexPromise.then(async (yandexOutcome) => {
                if (yandexOutcome.exitCode !== 0) {
                    await vercelPromise;
                }
                return execute(targets.extension);
            });
        } else if (vercelPromise) {
            // Without Yandex running, wait for Vercel so the temporary `dist`
            // symlink cannot collide with Vercel's clean-tree check.
            extensionPromise = vercelPromise.then(() => execute(targets.extension));
        } else if (yandexPromise) {
            extensionPromise = yandexPromise.then(() => execute(targets.extension));
        } else {
            extensionPromise = execute(targets.extension);
        }
    }

    /** @type {Promise<ITargetOutcome>[]} */
    const orderedPromises = [];
    if (vercelPromise) {
        orderedPromises.push(vercelPromise);
    }
    if (yandexPromise) {
        orderedPromises.push(yandexPromise);
    }
    if (extensionPromise) {
        orderedPromises.push(extensionPromise);
    }
    const outcomes = await Promise.all(orderedPromises);

    stdout.write('\nPublish summary:\n');
    for (const outcome of outcomes) {
        const seconds = (outcome.durationMs / 1000).toFixed(1);
        const status = outcome.exitCode === 0 ? 'OK' : `FAILED (${outcome.error ? outcome.error.message : `exit ${outcome.exitCode}`})`;
        stdout.write(`- ${outcome.label}: ${status} (${seconds}s)\n`);
    }

    const failures = outcomes.filter((outcome) => outcome.exitCode !== 0);
    if (failures.length > 0) {
        const summary = failures.map((outcome) => `${outcome.label}: ${outcome.error?.message ?? `exit ${outcome.exitCode}`}`).join('; ');
        throw new Error(`Post-release publish failed: ${summary}`);
    }

    return outcomes;
}

const isDirectCliRun = process.argv[1] && path.resolve(process.argv[1]) === fileURLToPath(import.meta.url);

if (isDirectCliRun) {
    runPublishWebAndExtension().catch((error) => {
        console.error(getCliErrorMessage(error));
        process.exitCode = 1;
    });
}
