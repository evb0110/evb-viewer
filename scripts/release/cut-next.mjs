#!/usr/bin/env node
// Next shares the protected Nightly environment, but has its own tags,
// release attempts and updater. Never consume an Android or Electron slot.
import { setTimeout as delay } from 'node:timers/promises';
import { pathToFileURL } from 'node:url';
import { assertNoReleaseInFlight, bumpReleaseVersion, readLatestStableTag, releaseVersionParts, run } from './cut-release.mjs';
import { requireAncestor, requireGreenPush, withdrawnTags } from './nightly-releases.mjs';
import { compareSemverTags, parseNightlyTag } from './releaseTag.mjs';
import { waitForExactShaCiGates } from './wait-for-exact-sha-ci.mjs';

/** @param {typeof run} execute @param {string} currentRun */
function inventory(execute, currentRun) {
    execute('git', ['fetch', '--tags', 'origin', 'main']);
    const { lastTag } = readLatestStableTag(execute);
    if (!lastTag) {
        throw new Error('No release version to base Next on');
    }
    const base = bumpReleaseVersion(releaseVersionParts(lastTag), 'patch');
    const tags = execute('git', ['tag', '--list', 'next-v*']).split('\n');
    // A draft may have no Git ref. Also reserve failed signing attempts, even if
    // no draft was created. Only the first dispatch can use a given version.
    const releases = execute('gh', [
        'api',
        '--paginate',
        'repos/{owner}/{repo}/releases?per_page=100',
        '--jq',
        '.[] | select(.tag_name | startswith("next-v")) | .tag_name',
    ]).split('\n');
    const attempts = execute('gh', [
        'api',
        '--paginate',
        'repos/{owner}/{repo}/actions/workflows/release.yml/runs?per_page=100',
        '--jq',
        '.workflow_runs[] | select(.event == "workflow_dispatch" and .head_branch == "main" and (.display_title | startswith("Next v"))) | [.id, .display_title[5:]] | @tsv',
    ]);
    const used = new Set([...tags, ...releases, ...withdrawnTags()]);
    for (const row of attempts.split('\n').filter(Boolean)) {
        const [id, tag] = row.split('\t');
        if (!id || !/^[1-9]\d*$/u.test(id) || !tag) {
            throw new Error('Malformed Next reservation');
        }
        if (!currentRun || BigInt(id) < BigInt(currentRun)) {
            used.add('next-' + tag);
        }
    }
    return { base, lastTag, tags, used };
}

/** @param {string} base @param {string} day @param {Iterable<string>} used */
export function nextVersion(base, day, used) {
    const prefix = 'v' + base + '-nightly.' + day + '.';
    let sequence = 1;
    for (const name of used) {
        if (!name.startsWith('next-v')) {
            continue;
        }
        const tag = name.slice('next-'.length);
        const prior = parseNightlyTag(tag);
        if (!prior) {
            continue;
        }
        if (tag.startsWith(prefix)) {
            sequence = Math.max(sequence, prior.sequence + 1);
        } else if (compareSemverTags(tag, prefix + '1') >= 0) {
            throw new Error('Next release must be newer than ' + name);
        }
    }
    const tag = prefix + sequence;
    if (!parseNightlyTag(tag) || base === '0.0.1') {
        throw new Error('Invalid or exhausted Next release date');
    }
    return tag.slice(1);
}

/** @param {{execute?: typeof run, date?: Date, candidate?: {sha: string, version: string, runId: string}}} [options] */
export function planNext({ execute = run, date = new Date(), candidate } = {}) {
    if (!candidate) {
        assertNoReleaseInFlight({ runCommand: execute });
    } else if (!/^[1-9]\d*$/u.test(candidate.runId) || !/^[a-f0-9]{40}$/u.test(candidate.sha)) {
        throw new Error('Expected a hosted Next candidate');
    }
    const { base, lastTag, tags, used } = inventory(execute, candidate?.runId ?? '');
    const sha = candidate?.sha ?? execute('git', ['rev-parse', 'origin/main']);
    // The gate additionally pins the exact workflow head. During packaging
    // other commits can land on main without invalidating these signed bytes.
    execute('git', ['merge-base', '--is-ancestor', sha, 'origin/main']);
    requireAncestor(lastTag, sha, execute);
    const previous = tags.filter((tag) => parseNightlyTag(tag.slice(5))).sort((a, b) => compareSemverTags(b.slice(5), a.slice(5)))[0];
    if (previous) {
        requireAncestor(previous, sha, execute);
    }
    const today = date.toISOString().slice(0, 10).replaceAll('-', '');
    const day = candidate ? parseNightlyTag('v' + candidate.version)?.date : today;
    if (!day || day > today) {
        throw new Error('Invalid Next release date');
    }
    const version = nextVersion(base, day, used);
    if (candidate && candidate.version !== version) {
        throw new Error('Unexpected or already reserved Next version. Expected ' + version);
    }
    const ci = requireGreenPush(sha, execute);
    return { sha, version, tag: 'next-v' + version, ci: ci.id };
}

const VALIDATE_JOB_NAME = 'Validate release target and credentials';
const DEFAULT_WAIT_POLL_MS = 5_000;
const DEFAULT_GATE_TIMEOUT_MS = 10 * 60_000;

/**
 * Polls `release.yml` until the dispatched Next run's validation gate
 * (`Validate release target and credentials`) completes, so callers know
 * the exact moment main can be unfrozen without burning a Nightly slot.
 * @param {{
 *   runCommand?: typeof run | undefined,
 *   version: string,
 *   sha: string,
 *   pollIntervalMs?: number | undefined,
 *   timeoutMs?: number | undefined,
 *   nowFn?: (() => number) | undefined,
 *   sleepFn?: ((milliseconds: number) => Promise<unknown>) | undefined,
 *   stderr?: {write: (chunk: string) => unknown} | undefined,
 * }} options
 */
export async function waitForNextValidationGate({
    runCommand = run,
    version,
    sha,
    pollIntervalMs = DEFAULT_WAIT_POLL_MS,
    timeoutMs = DEFAULT_GATE_TIMEOUT_MS,
    nowFn = Date.now,
    sleepFn = (milliseconds) => delay(milliseconds),
    stderr = { write: (chunk) => process.stderr.write(chunk) },
}) {
    const expectedTitle = 'Next v' + version;
    const startedAt = nowFn();
    /** @type {{id: number, html_url?: string} | null} */
    let releaseRun = null;

    while (true) {
        if (!releaseRun) {
            const payload = runCommand('gh', [
                'api',
                '-H',
                'Accept: application/vnd.github+json',
                'repos/{owner}/{repo}/actions/workflows/release.yml/runs?event=workflow_dispatch&branch=main&per_page=20',
            ]);
            const runs = JSON.parse(payload)?.workflow_runs;
            if (!Array.isArray(runs)) {
                throw new Error('Unexpected GitHub API response while locating dispatched Next release run');
            }
            const match = runs
                .filter((item) => item.head_sha === sha && item.display_title === expectedTitle)
                .sort((left, right) => (left.id ?? 0) - (right.id ?? 0))
                .at(-1);
            if (match?.id) {
                releaseRun = { id: match.id, html_url: match.html_url ?? '' };
                stderr.write(`Dispatched Next release run ${releaseRun.id} (${releaseRun.html_url || expectedTitle}).\n`);
            }
        }

        if (releaseRun) {
            const jobsPayload = runCommand('gh', [
                'api',
                '-H',
                'Accept: application/vnd.github+json',
                `repos/{owner}/{repo}/actions/runs/${releaseRun.id}/jobs?per_page=100`,
            ]);
            const jobs = JSON.parse(jobsPayload)?.jobs;
            if (!Array.isArray(jobs)) {
                throw new Error('Unexpected GitHub API response while reading Next release jobs');
            }
            const gateJob = jobs.find((item) => item.name === VALIDATE_JOB_NAME);
            if (gateJob?.status === 'completed') {
                if (gateJob.conclusion !== 'success') {
                    throw new Error(`Next release run ${releaseRun.id} validation gate concluded '${gateJob.conclusion ?? 'unknown'}'.`);
                }
                return {
                    releaseRunId: releaseRun.id,
                    releaseUrl: releaseRun.html_url ?? '',
                    gateConclusion: 'success',
                };
            }
        }

        if (nowFn() - startedAt >= timeoutMs) {
            throw new Error(
                releaseRun
                    ? `Next release run ${releaseRun.id} validation gate did not complete within ${Math.round(timeoutMs / 60_000)}m.`
                    : `Dispatched Next release run for ${expectedTitle} (${sha}) did not appear within ${Math.round(timeoutMs / 60_000)}m.`,
            );
        }
        await sleepFn(pollIntervalMs);
    }
}

/**
 * Waits for `origin/main` (or an explicit pinned head SHA) to obtain a green
 * exact-SHA `ci.yml` `gates_ok` push verdict, verifies `origin/main` did not
 * move, runs `planNext()`, dispatches `release.yml` immediately, and waits
 * for the ~40s validation gate to pass so the freeze ends automatically.
 * Never weakens the exact-SHA or protected-main custody rules.
 * @param {{
 *   execute?: typeof run | undefined,
 *   date?: Date | undefined,
 *   targetSha?: string | undefined,
 *   pollIntervalMs?: number | undefined,
 *   waitGate?: boolean | undefined,
 *   gateTimeoutMs?: number | undefined,
 *   nowFn?: (() => number) | undefined,
 *   sleepFn?: ((milliseconds: number) => Promise<unknown>) | undefined,
 *   stderr?: {write: (chunk: string) => unknown} | undefined,
 * }} [options]
 */
export async function waitAndDispatchNext({
    execute = run,
    date = new Date(),
    targetSha,
    pollIntervalMs = DEFAULT_WAIT_POLL_MS,
    waitGate = true,
    gateTimeoutMs = DEFAULT_GATE_TIMEOUT_MS,
    nowFn = Date.now,
    sleepFn = (milliseconds) => delay(milliseconds),
    stderr = { write: (chunk) => process.stderr.write(chunk) },
} = {}) {
    assertNoReleaseInFlight({ runCommand: execute });
    execute('git', ['fetch', '--tags', 'origin', 'main']);
    const headSha = execute('git', ['rev-parse', 'origin/main']);
    const sha = targetSha ?? headSha;
    if (!/^[a-f0-9]{40}$/u.test(sha)) {
        throw new Error('Expected a 40-character lowercase hex SHA for --sha');
    }
    if (sha !== headSha) {
        throw new Error(`origin/main is at ${headSha}, not requested candidate ${sha}; freeze main before cutting Next.`);
    }

    await waitForExactShaCiGates(sha, {
        pollIntervalMs,
        runCommand: execute,
        nowFn,
        sleepFn,
        stderr,
    });

    execute('git', ['fetch', '--no-tags', 'origin', 'main']);
    const currentHead = execute('git', ['rev-parse', 'origin/main']);
    if (currentHead !== sha) {
        throw new Error(`origin/main moved from ${sha} to ${currentHead} while waiting for CI; aborting before dispatch.`);
    }

    const plan = planNext({ execute, date });
    if (plan.sha !== sha) {
        throw new Error(`origin/main moved from ${sha} to ${plan.sha} during planning; aborting before dispatch.`);
    }

    execute('gh', [
        'workflow',
        'run',
        'release.yml',
        '--ref',
        'main',
        '-f',
        'channel=nightly',
        '-f',
        'publish_next=true',
        '-f',
        'candidate_sha=' + plan.sha,
        '-f',
        'version=' + plan.version,
    ]);

    if (!waitGate) {
        return { ...plan, dispatched: true, freezeOver: false };
    }

    const gate = await waitForNextValidationGate({
        runCommand: execute,
        version: plan.version,
        sha: plan.sha,
        pollIntervalMs,
        timeoutMs: gateTimeoutMs,
        nowFn,
        sleepFn,
        stderr,
    });
    stderr.write(`FREEZE OVER: ${plan.tag} validated on ${plan.sha} (release run ${gate.releaseRunId}).\n`);
    return { ...plan, dispatched: true, freezeOver: true, ...gate };
}

if (process.argv[1] && import.meta.url === pathToFileURL(process.argv[1]).href) {
    const argv = process.argv.slice(2);
    const [mode, sha, version] = argv;
    if (mode === '--plan' && argv.length === 1) {
        console.log(JSON.stringify(planNext()));
    } else if (mode === '--assert-candidate' && sha && version && argv.length === 3) {
        console.log(JSON.stringify(planNext({ candidate: { sha, version, runId: process.env.GITHUB_RUN_ID ?? '' } })));
    } else if (mode === '--wait-and-dispatch') {
        /** @type {string | undefined} */
        let targetSha;
        let waitGate = true;
        let pollIntervalMs = DEFAULT_WAIT_POLL_MS;
        for (let i = 1; i < argv.length; i++) {
            const flag = argv[i];
            if (flag === '--no-wait-gate') {
                waitGate = false;
            } else if (flag === '--sha' && argv[i + 1]) {
                targetSha = argv[++i];
            } else if (flag === '--poll-ms' && argv[i + 1]) {
                const parsed = Number(argv[++i]);
                if (!Number.isFinite(parsed) || parsed < 1_000) {
                    throw new Error('--poll-ms must be >= 1000');
                }
                pollIntervalMs = parsed;
            } else {
                throw new Error(
                    'Usage: node scripts/release/cut-next.mjs --plan | --assert-candidate <sha> <version> | --wait-and-dispatch [--sha <sha>] [--no-wait-gate] [--poll-ms <ms>]',
                );
            }
        }
        const result = await waitAndDispatchNext({ targetSha, waitGate, pollIntervalMs });
        console.log(JSON.stringify(result));
    } else {
        throw new Error(
            'Usage: node scripts/release/cut-next.mjs --plan | --assert-candidate <sha> <version> | --wait-and-dispatch [--sha <sha>] [--no-wait-gate] [--poll-ms <ms>]',
        );
    }
}
