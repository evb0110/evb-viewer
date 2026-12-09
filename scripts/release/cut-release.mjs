#!/usr/bin/env node

import {execFileSync} from 'node:child_process';
import {fileURLToPath} from 'node:url';
import path from 'node:path';
import {listWorkflowRuns} from './github-workflow-run.mjs';
import {
    findLatestMatchingRun,
    listSuccessfulMainPushRuns,
    readGatesOkConclusion,
    waitForExactShaCiGates,
} from './wait-for-exact-sha-ci.mjs';

/** @type {Set<'patch'|'minor'|'major'>} */
const LEVELS = new Set(['patch', 'minor', 'major']);
const ACTIVE_RELEASE_RUN_STATUSES = new Set(['queued', 'in_progress', 'waiting', 'requested', 'pending']);
const DEFAULT_MAX_WAIT_ATTEMPTS = 5;
const KNOWN_FLAGS = new Set(['--preflight', '--wait', '--plan-json']);

/** @param {string} command @param {string[]} args */
export function run(command, args) {
    return String(
        execFileSync(command, args, {
            encoding: 'utf8',
            stdio: ['ignore', 'pipe', 'pipe'],
        }),
    ).trim();
}

/** @param {string} tag @returns {number[]} */
export function releaseVersionParts(tag) {
    const match = /^v(\d+)\.(\d+)\.(\d+)$/u.exec(tag);
    if (!match) {
        throw new Error(`Invalid stable release tag: ${tag}`);
    }
    return [Number(match[1]), Number(match[2]), Number(match[3])];
}

/** @param {number[]} version @param {'patch'|'minor'|'major'} level */
export function bumpReleaseVersion(version, level) {
    const [major, minor, patch] = version;
    if (major === undefined || minor === undefined || patch === undefined || !LEVELS.has(level)) {
        throw new Error(`Invalid release level: ${level}`);
    }
    return level === 'major' ? `${major + 1}.0.0` : level === 'minor' ? `${major}.${minor + 1}.0` : `${major}.${minor}.${patch + 1}`;
}

/** @typedef {{runCommand?: typeof run, listRuns?: typeof listSuccessfulMainPushRuns, findRun?: typeof findLatestMatchingRun, gates?: typeof readGatesOkConclusion}} ICandidateOptions */
/** @typedef {{runCommand?: typeof run, listWorkflowRunsFn?: typeof listWorkflowRuns, waitForCiFn?: typeof waitForExactShaCiGates, maxWaitAttempts?: number, stderr?: {write: (chunk: string) => unknown}}} IWaitPlanOptions */

/** @param {typeof run} runCommand */
function readLatestStableTag(runCommand) {
    const tags = runCommand('git', ['tag', '--list', 'v[0-9]*'])
        .split('\n')
        .filter(Boolean)
        .filter((tag) => /^v\d+\.\d+\.\d+$/u.test(tag))
        .sort((a, b) => {
            const x = releaseVersionParts(a);
            const y = releaseVersionParts(b);
            return (x[0] ?? 0) - (y[0] ?? 0) || (x[1] ?? 0) - (y[1] ?? 0) || (x[2] ?? 0) - (y[2] ?? 0);
        });
    const lastTag = tags.at(-1) ?? null;
    const lastTagSha = lastTag ? runCommand('git', ['rev-parse', `${lastTag}^{commit}`]) : null;
    return {
        lastTag,
        lastTagSha,
    };
}

/**
 * Prevents pushing a new release tag while release.yml already has a queued or
 * running execution: release.yml's single concurrency group keeps at most one
 * pending run and cancels superseded pending runs.
 * @param {{runCommand?: typeof run, listWorkflowRunsFn?: typeof listWorkflowRuns}} [options]
 */
export function assertNoReleaseInFlight({runCommand = run, listWorkflowRunsFn = listWorkflowRuns} = {}) {
    const runs = listWorkflowRunsFn('release.yml', {runCommand});
    const activeRun = runs.find((runInfo) => ACTIVE_RELEASE_RUN_STATUSES.has(String(runInfo.status ?? '')));
    if (activeRun) {
        const label = activeRun.displayTitle || `run ${activeRun.databaseId ?? 'unknown'}`;
        throw new Error(
            `Release workflow already has an active run (${label}, status: ${activeRun.status}, ${activeRun.url}). ` +
                'Wait for it to finish before cutting another release.',
        );
    }
}

/** @param {ICandidateOptions} [options] */
export function selectReleaseCandidate({
    runCommand = run,
    listRuns = listSuccessfulMainPushRuns,
    findRun = findLatestMatchingRun,
    gates = readGatesOkConclusion,
} = {}) {
    const main = runCommand('git', ['rev-parse', 'origin/main']);
    const {lastTag, lastTagSha} = readLatestStableTag(runCommand);
    // The branch-wide run list trails a just-finished run by up to a minute,
    // while the exact-SHA lookup ci-wait uses already reports it, so the tip
    // of main is checked first.
    const tipRun = findRun(main, runCommand);
    const candidateRuns = tipRun?.conclusion === 'success' ? [tipRun, ...listRuns(runCommand)] : listRuns(runCommand);
    for (const runInfo of candidateRuns) {
        const sha = runInfo.head_sha;
        if (!sha || gates(runInfo.id, runCommand) !== 'success') {
            continue;
        }
        try {
            runCommand('git', ['merge-base', '--is-ancestor', sha, main]);
            if (lastTagSha) {
                runCommand('git', ['merge-base', '--is-ancestor', lastTagSha, sha]);
            }
        } catch {
            continue;
        }
        if (lastTagSha && sha === lastTagSha) {
            continue;
        }
        return {
            sha,
            run: runInfo,
            lastTag,
        };
    }
    throw new Error(`No newer commit on origin/main has a green exact-SHA ci.yml gates_ok verdict${lastTag ? ` after ${lastTag}` : ''}.`);
}

/** @param {'patch'|'minor'|'major'} level @param {ICandidateOptions} [options] */
export function planRelease(level, {runCommand = run, ...candidateOptions} = {}) {
    if (!LEVELS.has(level)) {
        throw new Error('Expected release level: patch, minor, or major');
    }
    runCommand('git', ['fetch', '--tags', 'origin', 'main']);
    const {
        sha,
        run: ciRun,
        lastTag,
    } = selectReleaseCandidate({
        runCommand,
        ...candidateOptions,
    });
    if (!lastTag) {
        throw new Error('No stable release tag exists to derive the next version from.');
    }
    const current = releaseVersionParts(lastTag);
    const nextVersion = bumpReleaseVersion(current, level);
    return {
        candidateCiRunId: ciRun.id,
        candidateCiRunUrl: ciRun.html_url ?? '',
        candidateSha: sha,
        currentVersion: current.join('.'),
        nextVersion,
        tag: `v${nextVersion}`,
    };
}

/**
 * Pins origin/main, waits for its exact-SHA ci.yml push run to reach a green
 * gates_ok verdict (re-resolving origin/main if a newer push superseded and
 * cancelled the previous run), and refreshes tags before deriving the next tag.
 * Fails closed on red CI, missing runs, or already-released tips.
 * @param {'patch'|'minor'|'major'} level
 * @param {IWaitPlanOptions} [options]
 */
export async function planReleaseWithWait(
    level,
    {
        runCommand = run,
        listWorkflowRunsFn = listWorkflowRuns,
        waitForCiFn = waitForExactShaCiGates,
        maxWaitAttempts = DEFAULT_MAX_WAIT_ATTEMPTS,
        stderr = process.stderr,
    } = {},
) {
    if (!LEVELS.has(level)) {
        throw new Error('Expected release level: patch, minor, or major');
    }
    assertNoReleaseInFlight({
        runCommand,
        listWorkflowRunsFn,
    });

    for (let attempt = 1; attempt <= maxWaitAttempts; attempt += 1) {
        runCommand('git', ['fetch', '--tags', 'origin', 'main']);
        const mainSha = runCommand('git', ['rev-parse', 'origin/main']);
        const {lastTag, lastTagSha} = readLatestStableTag(runCommand);
        if (!lastTag || !lastTagSha) {
            throw new Error('No stable release tag exists to derive the next version from.');
        }
        if (mainSha === lastTagSha) {
            throw new Error(`origin/main (${mainSha}) is already tagged as ${lastTag}; nothing newer to release.`);
        }
        try {
            runCommand('git', ['merge-base', '--is-ancestor', lastTagSha, mainSha]);
        } catch {
            throw new Error(`Last release tag ${lastTag} (${lastTagSha}) is not an ancestor of origin/main (${mainSha}).`);
        }

        let verdict;
        try {
            verdict = await waitForCiFn(mainSha, {
                runCommand,
                stderr,
            });
        } catch (error) {
            const message = error instanceof Error ? error.message : String(error);
            if (/was cancelled/iu.test(message) && attempt < maxWaitAttempts) {
                runCommand('git', ['fetch', '--tags', 'origin', 'main']);
                const latestMainSha = runCommand('git', ['rev-parse', 'origin/main']);
                if (latestMainSha !== mainSha) {
                    stderr.write(
                        `ci.yml for ${mainSha} was cancelled because origin/main advanced to ${latestMainSha}; ` +
                            `waiting on the new tip (attempt ${attempt + 1}/${maxWaitAttempts}).\n`,
                    );
                    continue;
                }
            }
            throw error;
        }

        // Refresh tags after waiting so a concurrent release cannot cause a
        // duplicate or conflicting version bump.
        runCommand('git', ['fetch', '--tags', 'origin', 'main']);
        const {lastTag: freshLastTag, lastTagSha: freshLastTagSha} = readLatestStableTag(runCommand);
        if (!freshLastTag || !freshLastTagSha) {
            throw new Error('No stable release tag exists to derive the next version from.');
        }
        if (freshLastTagSha === mainSha) {
            throw new Error(`Commit ${mainSha} was already released as ${freshLastTag} while waiting for CI.`);
        }
        try {
            runCommand('git', ['merge-base', '--is-ancestor', freshLastTagSha, mainSha]);
        } catch {
            throw new Error(`Release tag ${freshLastTag} (${freshLastTagSha}) landed on a different commit while waiting for CI.`);
        }
        assertNoReleaseInFlight({
            runCommand,
            listWorkflowRunsFn,
        });

        const current = releaseVersionParts(freshLastTag);
        const nextVersion = bumpReleaseVersion(current, level);
        return {
            candidateCiRunId: verdict.id,
            candidateCiRunUrl: verdict.url ?? '',
            candidateSha: mainSha,
            currentVersion: current.join('.'),
            nextVersion,
            tag: `v${nextVersion}`,
        };
    }

    throw new Error(
        `origin/main kept advancing and cancelling CI across ${maxWaitAttempts} attempts; re-run release:cut once main settles.`,
    );
}

/** @param {string[]} argv @returns {{level: 'patch'|'minor'|'major', preflight: boolean, wait: boolean, planJson: boolean}} */
export function parseCutReleaseArgs(argv) {
    const args = argv[0] === '--' ? argv.slice(1) : argv;
    /** @type {string[]} */
    const positional = [];
    for (const argument of args) {
        if (argument.startsWith('--')) {
            if (!KNOWN_FLAGS.has(argument)) {
                throw new Error('Usage: pnpm run release:cut -- <patch|minor|major> [--preflight] [--wait] [--plan-json]');
            }
            continue;
        }
        positional.push(argument);
    }
    const level = positional[0];
    if (positional.length !== 1 || !LEVELS.has(/** @type {'patch'|'minor'|'major'} */ (level))) {
        throw new Error('Usage: pnpm run release:cut -- <patch|minor|major> [--preflight] [--wait] [--plan-json]');
    }
    return {
        level: /** @type {'patch'|'minor'|'major'} */ (level),
        preflight: args.includes('--preflight'),
        wait: args.includes('--wait'),
        planJson: args.includes('--plan-json'),
    };
}

/** @param {string[]} argv */
export async function main(
    argv = process.argv.slice(2),
    {
        runCommand = run,
        planReleaseFn = planRelease,
        planReleaseWithWaitFn = planReleaseWithWait,
        assertNoReleaseInFlightFn = assertNoReleaseInFlight,
    } = {},
) {
    const {level, preflight, wait, planJson} = parseCutReleaseArgs(argv);
    if (!preflight && !wait) {
        assertNoReleaseInFlightFn({runCommand});
    }
    const plan = wait ? await planReleaseWithWaitFn(level, {runCommand}) : planReleaseFn(level, {runCommand});
    if (planJson) {
        if (preflight) {
            assertNoReleaseInFlightFn({runCommand});
        }
        process.stdout.write(`${JSON.stringify(plan)}\n`);
        return;
    }
    if (preflight) {
        process.stdout.write(
            `Release preflight passed: ${plan.candidateSha} (ci.yml run ${plan.candidateCiRunId}) ${plan.currentVersion} -> ${plan.nextVersion}.\n`,
        );
        return;
    }
    runCommand('git', ['push', 'origin', `${plan.candidateSha}:refs/tags/${plan.tag}`]);
    const repo = runCommand('gh', ['repo', 'view', '--json', 'nameWithOwner', '--jq', '.nameWithOwner']);
    const runUrl = `https://github.com/${repo}/actions/workflows/release.yml`;
    process.stdout.write(`Tagged ${plan.candidateSha} as ${plan.tag}. Release workflow: ${runUrl}\nCI: ${plan.candidateCiRunUrl}\n`);
}

if (process.argv[1] && path.resolve(process.argv[1]) === path.resolve(fileURLToPath(import.meta.url))) {
    try {
        await main();
    } catch (error) {
        process.stderr.write(`${error instanceof Error ? error.message : String(error)}\n`);
        process.exitCode = 1;
    }
}
