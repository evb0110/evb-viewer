#!/usr/bin/env node
// Runs the post-release web deploys (Vercel + Yandex mirror) and Chrome
// extension build concurrently while preserving clean-worktree invariants:
// - Vercel and Yandex always run in parallel (Yandex builds from `git archive`
//   in an isolated scratch directory and never writes to the repo root).
// - The Chrome extension build (`nuxi generate` + `public/wasm` promotion)
//   starts once Yandex finishes on standard remote Vercel deploys (avoiding two
//   concurrent local Nuxt builds), or waits for both deploys when
//   `SENTRY_BROWSER_DSN` forces a local prebuilt Vercel build in the repo root.
// - Sentry build env vars are stripped from the extension subprocess so hidden
//   client source maps never leak into the Chrome Web Store package.
// - SIGINT/SIGTERM are forwarded to all active subprocess trees so cancelling
//   this orchestrator does not leave background production deploys running.

import { spawn } from 'node:child_process';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { getCliErrorMessage } from '../lib/cli-error.mjs';

const defaultProjectRoot = path.resolve(import.meta.dirname, '../..');

const EXTENSION_STRIPPED_ENV_KEYS = [
    'EVB_SENTRY_SOURCEMAPS_STAGE_DIR',
    'SENTRY_AUTH_TOKEN',
    'SENTRY_BROWSER_DSN',
    'SENTRY_DSN',
    'SENTRY_ORG',
    'SENTRY_PROJECT',
    'SENTRY_SOURCEMAPS_STAGE_DIR',
];

/** @typedef {'vercel' | 'yandex' | 'extension'} TPublishTargetId */

/** @type {readonly TPublishTargetId[]} */
export const TARGET_IDS = ['vercel', 'yandex', 'extension'];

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
 * The command that publishes only `targets` again. With a release tag it goes
 * through `pnpm release`, which prepares the checkout of that tag. A second
 * `pnpm release -- minor` would make a new release instead.
 * @param {readonly TPublishTargetId[]} targets
 * @param {string} [tag]
 */
export function resumeCommand(targets, tag) {
    const skipped = TARGET_IDS.filter((id) => !targets.includes(id)).map((id) => `--skip-${id}`);
    const command = tag ? ['pnpm release --', '--resume-web', tag] : ['node scripts/release/publish-web-and-extension.mjs'];
    return [...command, ...skipped].join(' ');
}

/**
 * @param {NodeJS.ProcessEnv} env
 * @returns {boolean}
 */
export function vercelMutatesProjectRoot(env = process.env) {
    return Boolean(env.SENTRY_BROWSER_DSN?.trim());
}

/**
 * Returns the environment for a specific publish target. The Chrome extension
 * build omits Sentry build variables so `nuxt generate` does not emit hidden
 * client `.map` files into the packaged extension ZIP.
 * @param {TPublishTargetId} targetId
 * @param {NodeJS.ProcessEnv} env
 * @returns {NodeJS.ProcessEnv}
 */
export function buildTargetEnv(targetId, env = process.env) {
    if (targetId !== 'extension') {
        return env;
    }
    /** @type {NodeJS.ProcessEnv} */
    const sanitized = { ...env };
    for (const key of EXTENSION_STRIPPED_ENV_KEYS) {
        Reflect.deleteProperty(sanitized, key);
    }
    return sanitized;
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
 * Sends a termination signal to a child process group on POSIX (falling back to
 * the direct child PID) or directly to the child on Windows.
 * @param {import('node:child_process').ChildProcess} child
 * @param {NodeJS.Signals} signal
 */
function signalChildTree(child, signal) {
    if (child.exitCode !== null || child.signalCode !== null) {
        return;
    }
    if (process.platform !== 'win32' && typeof child.pid === 'number') {
        try {
            process.kill(-child.pid, signal);
            return;
        } catch (error) {
            const code = error && typeof error === 'object' && 'code' in error ? String(error.code) : '';
            if (code === 'ESRCH') {
                return;
            }
        }
    }
    try {
        child.kill(signal);
    } catch {
        // Child already exited.
    }
}

/**
 * @param {IPublishTarget} target
 * @param {{
 *   activeChildren: Set<import('node:child_process').ChildProcess>,
 *   cwd: string,
 *   env: NodeJS.ProcessEnv,
 *   stderr: {write: (chunk: string) => unknown},
 *   stdout: {write: (chunk: string) => unknown},
 * }} options
 * @returns {Promise<ITargetOutcome>}
 */
function runTargetSubprocess(target, { activeChildren, cwd, env, stderr, stdout }) {
    const startedAt = Date.now();
    const prefix = `[${target.id}] `;
    const targetEnv = buildTargetEnv(target.id, env);
    return new Promise((resolve) => {
        const child = spawn(target.command, target.args, {
            cwd,
            detached: process.platform !== 'win32',
            env: targetEnv,
            stdio: ['ignore', 'pipe', 'pipe'],
        });
        activeChildren.add(child);
        forwardPrefixedLines(child.stdout, prefix, stdout);
        forwardPrefixedLines(child.stderr, prefix, stderr);
        child.once('error', (error) => {
            activeChildren.delete(child);
            resolve({
                durationMs: Date.now() - startedAt,
                error,
                exitCode: 1,
                id: target.id,
                label: target.label,
            });
        });
        child.once('close', (code, signal) => {
            activeChildren.delete(child);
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
 *   runTarget?: (target: IPublishTarget, options: {env: NodeJS.ProcessEnv, signal: AbortSignal}) => Promise<ITargetOutcome>,
 *   signalTarget?: {off: (signal: NodeJS.Signals, handler: () => void) => unknown, on: (signal: NodeJS.Signals, handler: () => void) => unknown},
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
    signalTarget = process,
    stderr = process.stderr,
    stdout = process.stdout,
} = {}) {
    const flags = parsePublishWebAndExtensionArgs(argv);
    const targets = buildPublishTargets(nodeExecPath);
    const activeChildren = new Set();
    const abortController = new AbortController();
    /** @type {NodeJS.Signals | null} */
    let receivedSignal = null;

    /** @param {NodeJS.Signals} signal */
    const handleSignal = (signal) => {
        if (receivedSignal === null) {
            receivedSignal = signal;
            stderr.write(`\nReceived ${signal}; cancelling active publish targets...\n`);
            abortController.abort(new Error(`Cancelled by ${signal}`));
            for (const child of activeChildren) {
                signalChildTree(child, signal);
            }
            return;
        }
        // Second termination signal escalates to SIGKILL on active subprocess trees.
        for (const child of activeChildren) {
            signalChildTree(child, 'SIGKILL');
        }
    };

    const onSigInt = () => handleSignal('SIGINT');
    const onSigTerm = () => handleSignal('SIGTERM');
    signalTarget.on('SIGINT', onSigInt);
    signalTarget.on('SIGTERM', onSigTerm);

    /** @param {IPublishTarget} target */
    const execute = (target) => {
        const targetEnv = buildTargetEnv(target.id, env);
        if (runTarget) {
            return runTarget(target, { env: targetEnv, signal: abortController.signal });
        }
        return runTargetSubprocess(target, { activeChildren, cwd, env, stderr, stdout });
    };

    try {
        const serializeExtensionAfterVercel = flags.runVercel && vercelMutatesProjectRoot(env);

        /** @type {Promise<ITargetOutcome> | null} */
        const vercelPromise = flags.runVercel ? execute(targets.vercel) : null;
        /** @type {Promise<ITargetOutcome> | null} */
        const yandexPromise = flags.runYandex ? execute(targets.yandex) : null;
        /** @type {Promise<ITargetOutcome | null> | null} */
        let extensionPromise = null;

        const runExtensionIfNotCancelled = () => (abortController.signal.aborted ? Promise.resolve(null) : execute(targets.extension));

        if (flags.runExtension) {
            if (serializeExtensionAfterVercel) {
                const upstream = [vercelPromise, yandexPromise].filter((promise) => promise !== null);
                extensionPromise = Promise.all(upstream).then(() => runExtensionIfNotCancelled());
            } else if (yandexPromise && vercelPromise) {
                // Start the Chrome extension build as soon as Yandex succeeds to
                // keep peak local Nuxt builds at one while hiding extension build
                // time under Vercel's remote build. If Yandex fails early, wait for
                // Vercel too before building the extension.
                extensionPromise = yandexPromise.then(async (yandexOutcome) => {
                    if (yandexOutcome.exitCode !== 0 && !abortController.signal.aborted) {
                        await vercelPromise;
                    }
                    return runExtensionIfNotCancelled();
                });
            } else if (vercelPromise) {
                extensionPromise = vercelPromise.then(() => runExtensionIfNotCancelled());
            } else if (yandexPromise) {
                extensionPromise = yandexPromise.then(() => runExtensionIfNotCancelled());
            } else {
                extensionPromise = runExtensionIfNotCancelled();
            }
        }

        /** @type {Promise<ITargetOutcome | null>[]} */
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
        const rawOutcomes = await Promise.all(orderedPromises);
        const outcomes = rawOutcomes.filter((outcome) => outcome !== null);

        stdout.write('\nPublish summary:\n');
        for (const outcome of outcomes) {
            const seconds = (outcome.durationMs / 1000).toFixed(1);
            const status = outcome.exitCode === 0 ? 'OK' : `FAILED (${outcome.error ? outcome.error.message : `exit ${outcome.exitCode}`})`;
            stdout.write(`- ${outcome.label}: ${status} (${seconds}s)\n`);
        }

        const published = new Set(outcomes.filter((outcome) => outcome.exitCode === 0).map((outcome) => outcome.id));
        const selected = { extension: flags.runExtension, vercel: flags.runVercel, yandex: flags.runYandex };
        const unfinished = TARGET_IDS.filter((id) => selected[id] && !published.has(id));
        if (unfinished.length > 0) {
            stderr.write(`\nResume only what is not published yet:\n  ${resumeCommand(unfinished, env.EVB_RELEASE_TAG)}\n`);
        }

        if (receivedSignal !== null) {
            throw new Error(`Post-release publish cancelled by ${receivedSignal}`);
        }

        const failures = outcomes.filter((outcome) => outcome.exitCode !== 0);
        if (failures.length > 0) {
            const summary = failures
                .map((outcome) => `${outcome.label}: ${outcome.error?.message ?? `exit ${outcome.exitCode}`}`)
                .join('; ');
            throw new Error(`Post-release publish failed: ${summary}`);
        }

        return outcomes;
    } finally {
        signalTarget.off('SIGINT', onSigInt);
        signalTarget.off('SIGTERM', onSigTerm);
    }
}

const isDirectCliRun = process.argv[1] && path.resolve(process.argv[1]) === fileURLToPath(import.meta.url);

if (isDirectCliRun) {
    runPublishWebAndExtension().catch((error) => {
        console.error(getCliErrorMessage(error));
        process.exitCode = 1;
    });
}
