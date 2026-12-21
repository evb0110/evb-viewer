#!/usr/bin/env node
// Next shares the protected Nightly environment, but has its own tags,
// release attempts and updater. Never consume an Android or Electron slot.
import { setTimeout as delay } from 'node:timers/promises';
import { pathToFileURL } from 'node:url';
import {
    ACTIVE_RELEASE_RUN_STATUSES,
    assertNoReleaseInFlight,
    bumpReleaseVersion,
    readLatestStableTag,
    releaseVersionParts,
    run,
} from './cut-release.mjs';
import { isTransientGitHubCliError, listWorkflowRuns } from './github-workflow-run.mjs';
import { requireAncestor, requireGreenPush, withdrawnTags } from './nightly-releases.mjs';
import { compareSemverTags, parseNightlyTag } from './releaseTag.mjs';
import { resolvePolicyModeAtCommit, waitForExactShaCiGates } from './wait-for-exact-sha-ci.mjs';
import { selectReleaseGateRequirements } from '../ci/lanes.ts';

/**
 * @param {typeof run} execute
 * @param {string} currentRun
 * @param {string} [ignoredTag]
 */
function inventory(execute, currentRun, ignoredTag = '') {
    execute('git', ['fetch', '--tags', 'origin', 'main']);
    const { lastTag } = readLatestStableTag(execute);
    if (!lastTag) {
        throw new Error('No release version to base Next on');
    }
    const base = bumpReleaseVersion(releaseVersionParts(lastTag), 'patch');
    const allTags = execute('git', ['tag', '--list', 'next-v*']).split('\n').filter(Boolean);
    const tags = ignoredTag ? allTags.filter((tag) => tag !== ignoredTag) : allTags;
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
    return { base, lastTag, allTags, tags, used };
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

/**
 * @param {{
 *   execute?: typeof run,
 *   date?: Date,
 *   candidate?: {sha: string, version: string, runId: string},
 *   allowReservedTag?: boolean,
 * }} [options]
 */
export function planNext({ execute = run, date = new Date(), candidate, allowReservedTag = false } = {}) {
    if (!candidate) {
        assertNoReleaseInFlight({ runCommand: execute });
    } else if (!/^[1-9]\d*$/u.test(candidate.runId) || !/^[a-f0-9]{40}$/u.test(candidate.sha)) {
        throw new Error('Expected a hosted Next candidate');
    }
    const candidateTag = candidate && allowReservedTag ? 'next-v' + candidate.version : '';
    const { base, lastTag, allTags, tags, used } = inventory(execute, candidate?.runId ?? '', candidateTag);
    const sha = candidate?.sha ?? execute('git', ['rev-parse', 'origin/main']);
    if (candidateTag && allTags.includes(candidateTag)) {
        const taggedSha = execute('git', ['rev-parse', '--verify', candidateTag + '^{commit}']);
        if (taggedSha !== sha) {
            throw new Error(`Existing Next tag ${candidateTag} points to ${taggedSha}, expected ${sha}`);
        }
    }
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
const RESERVE_TAG_JOB_NAME = 'Reserve EVB Viewer Next tag';
const FINALIZE_NEXT_JOB_NAME = 'Verify and publish EVB Viewer Next';
const BREAKPOINT_WORKFLOW = 'platform-breakpoint.yml';
const BREAKPOINT_GATE_JOB_NAME = 'breakpoint_ok';
const DEFAULT_WAIT_POLL_MS = 5_000;
const DEFAULT_GATE_TIMEOUT_MS = 10 * 60_000;
const DEFAULT_PUBLISH_TIMEOUT_MS = 90 * 60_000;
const DEFAULT_BREAKPOINT_TIMEOUT_MS = 25 * 60_000;

/**
 * Lists open PRs targeting `main` that touch `.github/` and have auto-merge
 * enabled, so `cut-next.mjs --wait-and-dispatch` can warn the operator before
 * dispatch (already-green PRs will not re-run the `Publication Policy` guard).
 * Never mutates PR state.
 * @param {{ runCommand?: typeof run | undefined }} [options]
 * @returns {Array<{number: number, url: string}>}
 */
export function findOpenGithubAutoMergePrs({ runCommand = run } = {}) {
    const payload = runCommand('gh', [
        'pr',
        'list',
        '--state',
        'open',
        '--base',
        'main',
        '--limit',
        '100',
        '--json',
        'number,url,autoMergeRequest,files',
    ]);
    const prs = JSON.parse(payload);
    if (!Array.isArray(prs)) {
        return [];
    }
    return prs
        .filter(
            (pr) =>
                pr &&
                pr.autoMergeRequest != null &&
                Array.isArray(pr.files) &&
                pr.files.some((/** @type {{path?: unknown}} */ file) => typeof file?.path === 'string' && file.path.startsWith('.github/')),
        )
        .map((pr) => ({ number: Number(pr.number), url: String(pr.url ?? '') }));
}

/**
 * Checks whether any live (non-drill) `release.yml` run (Stable `Release v*`,
 * Electron `Nightly v*`, or `Next v*`) is currently active. Reuses
 * `ACTIVE_RELEASE_RUN_STATUSES` and `listWorkflowRuns` from `cut-release.mjs`
 * so PR CI blocks `.github/` merges during live release packaging/publication
 * (GitHub rejects workflow-token `POST git/refs` and `POST /releases` with 403
 * when `.github/` diverges from the candidate commit). Ignores dry-run/drill
 * runs (`* drill *`) and completed runs.
 * @param {{
 *   runCommand?: typeof run | undefined,
 *   listWorkflowRunsFn?: typeof listWorkflowRuns | undefined,
 * }} [options]
 */
export function assertNoLiveReleaseInFlight({ runCommand = run, listWorkflowRunsFn = listWorkflowRuns } = {}) {
    let runs;
    try {
        runs = listWorkflowRunsFn('release.yml', { runCommand, limit: 100 });
    } catch (error) {
        if (!isTransientGitHubCliError(error)) {
            throw error;
        }
        runs = listWorkflowRunsFn('release.yml', { runCommand, limit: 100 });
    }
    const activeLiveRun = runs.find((runInfo) => {
        if (!ACTIVE_RELEASE_RUN_STATUSES.has(String(runInfo.status ?? ''))) {
            return false;
        }
        const title = String(runInfo.displayTitle ?? '');
        if (/\bdrill\b/iu.test(title)) {
            return false;
        }
        // Live releases run either on main (`workflow_dispatch` for Next/Nightly/Stable)
        // or on a Stable release tag (`push` on `v*`).
        return (
            (runInfo.event === 'workflow_dispatch' && runInfo.headBranch === 'main') ||
            (runInfo.event === 'push' && /^v\d+\.\d+\.\d+$/u.test(String(runInfo.headBranch ?? ''))) ||
            /^(?:Next|Nightly|Release)\s+v/u.test(title)
        );
    });
    if (activeLiveRun) {
        const label = activeLiveRun.displayTitle || `run ${activeLiveRun.databaseId ?? 'unknown'}`;
        throw new Error(
            `Active live release in flight (${label}, status: ${activeLiveRun.status}, ${activeLiveRun.url}). ` +
                '.github/ changes stay frozen until publish because GitHub rejects workflow-token POST git/refs and POST /releases with 403 when .github/ diverges from the release commit. ' +
                'Re-run Publication Policy after the release publishes.',
        );
    }
}

/**
 * Finds the latest `platform-breakpoint.yml` run on `main` for exact `sha`.
 * @param {string} sha
 * @param {typeof run} runCommand
 * @returns {{id: number, status?: string, conclusion?: string | null, html_url?: string, run_number?: number} | null}
 */
function findLatestBreakpointRun(sha, runCommand) {
    const payload = runCommand('gh', [
        'api',
        '-H',
        'Accept: application/vnd.github+json',
        `repos/{owner}/{repo}/actions/workflows/${BREAKPOINT_WORKFLOW}/runs?head_sha=${sha}&branch=main&per_page=20`,
    ]);
    const runs = JSON.parse(payload)?.workflow_runs;
    if (!Array.isArray(runs)) {
        throw new Error('Unexpected GitHub API response while listing platform-breakpoint runs');
    }
    return (
        runs
            .filter((item) => item && item.head_branch === 'main' && item.head_sha === sha)
            .sort((left, right) => (left.run_number ?? left.id ?? 0) - (right.run_number ?? right.id ?? 0))
            .at(-1) ?? null
    );
}

/**
 * Reads `breakpoint_ok` conclusion for a completed `platform-breakpoint.yml` run.
 * @param {number} runId
 * @param {typeof run} runCommand
 */
function readBreakpointOkConclusion(runId, runCommand) {
    const payload = runCommand('gh', [
        'api',
        '-H',
        'Accept: application/vnd.github+json',
        `repos/{owner}/{repo}/actions/runs/${runId}/jobs?per_page=100`,
    ]);
    const jobs = JSON.parse(payload)?.jobs;
    if (!Array.isArray(jobs)) {
        throw new Error('Unexpected GitHub API response while reading platform-breakpoint jobs');
    }
    const gate = jobs.find((item) => item?.name === BREAKPOINT_GATE_JOB_NAME);
    return gate?.status === 'completed' ? (gate.conclusion ?? null) : null;
}

/**
 * Ensures `platform-breakpoint.yml` is green on exact candidate `sha` on `main`
 * before dispatching a Next Nightly release. Reuses an already-green exact-SHA
 * breakpoint run (for example from the 2-hourly schedule) or dispatches one on
 * `main` and waits for `breakpoint_ok` to succeed.
 * @param {{
 *   runCommand?: typeof run | undefined,
 *   sha: string,
 *   pollIntervalMs?: number | undefined,
 *   timeoutMs?: number | undefined,
 *   nowFn?: (() => number) | undefined,
 *   sleepFn?: ((milliseconds: number) => Promise<unknown>) | undefined,
 *   stderr?: {write: (chunk: string) => unknown} | undefined,
 * }} options
 */
export async function ensurePlatformBreakpointGreen({
    runCommand = run,
    sha,
    pollIntervalMs = DEFAULT_WAIT_POLL_MS,
    timeoutMs = DEFAULT_BREAKPOINT_TIMEOUT_MS,
    nowFn = Date.now,
    sleepFn = (milliseconds) => delay(milliseconds),
    stderr = { write: (chunk) => process.stderr.write(chunk) },
}) {
    const startedAt = nowFn();
    const existing = findLatestBreakpointRun(sha, runCommand);
    if (existing?.status === 'completed' && existing.conclusion === 'success') {
        const verdict = readBreakpointOkConclusion(existing.id, runCommand);
        if (verdict === 'success') {
            stderr.write(`Reusing green platform-breakpoint run ${existing.id} for ${sha}.\n`);
            return { breakpointRunId: existing.id, breakpointUrl: existing.html_url ?? '', reusedBreakpoint: true };
        }
    }

    let dispatched = false;
    if (!existing || existing.status === 'completed') {
        stderr.write(`Dispatching ${BREAKPOINT_WORKFLOW} on main for candidate ${sha}...\n`);
        runCommand('gh', ['workflow', 'run', BREAKPOINT_WORKFLOW, '--ref', 'main']);
        dispatched = true;
    } else {
        stderr.write(`Waiting for in-progress platform-breakpoint run ${existing.id} on ${sha}...\n`);
    }

    const minId = dispatched && existing ? existing.id : 0;
    while (true) {
        const latest = findLatestBreakpointRun(sha, runCommand);
        if (latest && latest.id > minId && latest.status === 'completed') {
            if (latest.conclusion !== 'success') {
                throw new Error(
                    `Platform breakpoint run ${latest.id} (${latest.html_url || BREAKPOINT_WORKFLOW}) for ${sha} concluded '${latest.conclusion ?? 'unknown'}'.`,
                );
            }
            const verdict = readBreakpointOkConclusion(latest.id, runCommand);
            if (verdict !== 'success') {
                throw new Error(
                    `Platform breakpoint run ${latest.id} for ${sha} did not produce a green ${BREAKPOINT_GATE_JOB_NAME} job (saw '${verdict ?? 'missing'}').`,
                );
            }
            stderr.write(`Platform breakpoint run ${latest.id} passed for ${sha}.\n`);
            return { breakpointRunId: latest.id, breakpointUrl: latest.html_url ?? '', reusedBreakpoint: false };
        }

        if (nowFn() - startedAt >= timeoutMs) {
            throw new Error(`Platform breakpoint for ${sha} did not complete within ${Math.round(timeoutMs / 60_000)}m.`);
        }
        await sleepFn(pollIntervalMs);
    }
}

/**
 * Polls `release.yml` until both the dispatched Next run's validation gate
 * (`Validate release target and credentials`) and tag reservation job
 * (`Reserve EVB Viewer Next tag`) succeed, so callers know the exact moment
 * main can be unfrozen (including workflow merges) without risking a 403 on
 * `POST git/refs` at publish time.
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
            if (gateJob?.status === 'completed' && gateJob.conclusion !== 'success') {
                throw new Error(`Next release run ${releaseRun.id} validation gate concluded '${gateJob.conclusion ?? 'unknown'}'.`);
            }
            const reserveJob = jobs.find((item) => item.name === RESERVE_TAG_JOB_NAME);
            if (gateJob?.status === 'completed' && gateJob.conclusion === 'success' && reserveJob?.status === 'completed') {
                if (reserveJob.conclusion !== 'success') {
                    throw new Error(
                        `Next release run ${releaseRun.id} tag reservation job concluded '${reserveJob.conclusion ?? 'unknown'}'.`,
                    );
                }
                return {
                    releaseRunId: releaseRun.id,
                    releaseUrl: releaseRun.html_url ?? '',
                    gateConclusion: 'success',
                    tagReserved: true,
                };
            }
        }

        if (nowFn() - startedAt >= timeoutMs) {
            throw new Error(
                releaseRun
                    ? `Next release run ${releaseRun.id} validation/tag-reservation gate did not complete within ${Math.round(timeoutMs / 60_000)}m.`
                    : `Dispatched Next release run for ${expectedTitle} (${sha}) did not appear within ${Math.round(timeoutMs / 60_000)}m.`,
            );
        }
        await sleepFn(pollIntervalMs);
    }
}

/**
 * Polls `release.yml` until `Verify and publish EVB Viewer Next` (`finalize_next`)
 * succeeds, failing fast if any required job fails/cancels or if the workflow
 * run finishes without a green publish job. Used as Phase 2 of the two-phase
 * Next freeze so `.github/` changes stay frozen until publication completes.
 * @param {{
 *   runCommand?: typeof run | undefined,
 *   releaseRunId: number,
 *   releaseUrl?: string | undefined,
 *   pollIntervalMs?: number | undefined,
 *   timeoutMs?: number | undefined,
 *   nowFn?: (() => number) | undefined,
 *   sleepFn?: ((milliseconds: number) => Promise<unknown>) | undefined,
 *   stderr?: {write: (chunk: string) => unknown} | undefined,
 * }} options
 */
export async function waitForNextPublish({
    runCommand = run,
    releaseRunId,
    releaseUrl = '',
    pollIntervalMs = DEFAULT_WAIT_POLL_MS,
    timeoutMs = DEFAULT_PUBLISH_TIMEOUT_MS,
    nowFn = Date.now,
    sleepFn = (milliseconds) => delay(milliseconds),
    stderr = { write: (chunk) => process.stderr.write(chunk) },
}) {
    const startedAt = nowFn();
    const runLabel = releaseUrl ? `Next release run ${releaseRunId} (${releaseUrl})` : `Next release run ${releaseRunId}`;

    while (true) {
        /** @type {Array<{name?: string, status?: string, conclusion?: string | null}>} */
        let jobs = [];
        let pollFailed = false;
        try {
            const jobsPayload = runCommand('gh', [
                'api',
                '-H',
                'Accept: application/vnd.github+json',
                `repos/{owner}/{repo}/actions/runs/${releaseRunId}/jobs?per_page=100`,
            ]);
            const parsedJobs = JSON.parse(jobsPayload)?.jobs;
            if (!Array.isArray(parsedJobs)) {
                throw new Error('Unexpected GitHub API response while reading Next release jobs');
            }
            jobs = parsedJobs;
        } catch (error) {
            if (!isTransientGitHubCliError(error)) {
                throw error;
            }
            pollFailed = true;
            stderr.write(`Transient GitHub API error polling ${runLabel}; retrying...\n`);
        }

        if (!pollFailed) {
            const finalizeJob = jobs.find((item) => item?.name === FINALIZE_NEXT_JOB_NAME);
            if (finalizeJob?.status === 'completed') {
                if (finalizeJob.conclusion === 'success') {
                    return {
                        publishConclusion: 'success',
                        published: true,
                    };
                }
                throw new Error(`${runLabel} publish job (${FINALIZE_NEXT_JOB_NAME}) concluded '${finalizeJob.conclusion ?? 'unknown'}'.`);
            }

            const failedJob = jobs.find(
                (item) =>
                    item?.status === 'completed' &&
                    item.conclusion != null &&
                    item.conclusion !== 'success' &&
                    item.conclusion !== 'skipped',
            );
            if (failedJob) {
                throw new Error(
                    `${runLabel} job '${failedJob.name ?? 'unknown'}' concluded '${failedJob.conclusion ?? 'unknown'}' before publish.`,
                );
            }

            if (jobs.length > 0 && !finalizeJob && jobs.every((item) => item?.status === 'completed')) {
                try {
                    const runPayload = runCommand('gh', [
                        'api',
                        '-H',
                        'Accept: application/vnd.github+json',
                        `repos/{owner}/{repo}/actions/runs/${releaseRunId}`,
                    ]);
                    const runInfo = JSON.parse(runPayload);
                    if (runInfo?.status === 'completed') {
                        throw new Error(
                            `${runLabel} completed with conclusion '${runInfo.conclusion ?? 'unknown'}' without running ${FINALIZE_NEXT_JOB_NAME}.`,
                        );
                    }
                } catch (error) {
                    if (!isTransientGitHubCliError(error)) {
                        throw error;
                    }
                }
            }
        }

        if (nowFn() - startedAt >= timeoutMs) {
            throw new Error(
                `${runLabel} publish job (${FINALIZE_NEXT_JOB_NAME}) did not complete within ${Math.round(timeoutMs / 60_000)}m.`,
            );
        }
        await sleepFn(pollIntervalMs);
    }
}

/**
 * Waits for `origin/main` (or an explicit pinned head SHA) to obtain a green
 * exact-SHA `ci.yml` `gates_ok` push verdict, verifies `origin/main` did not
 * move, runs `planNext()`, dispatches `release.yml` immediately, and enforces
 * the two-phase Next freeze:
 * - Phase 1: once `Validate release target and credentials` and `Reserve EVB Viewer Next tag`
 *   succeed, prints `APP MERGES OK: ... .github/ changes stay frozen until publish.`
 * - Phase 2: keeps waiting until `Verify and publish EVB Viewer Next` (`finalize_next`)
 *   succeeds, then prints `FREEZE OVER` (or throws non-zero on failure).
 * Never weakens the exact-SHA or protected-main custody rules.
 * @param {{
 *   execute?: typeof run | undefined,
 *   date?: Date | undefined,
 *   targetSha?: string | undefined,
 *   pollIntervalMs?: number | undefined,
 *   waitGate?: boolean | undefined,
 *   gateTimeoutMs?: number | undefined,
 *   publishTimeoutMs?: number | undefined,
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
    publishTimeoutMs = DEFAULT_PUBLISH_TIMEOUT_MS,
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
    let currentHead = execute('git', ['rev-parse', 'origin/main']);
    if (currentHead !== sha) {
        throw new Error(`origin/main moved from ${sha} to ${currentHead} while waiting for CI; aborting before dispatch.`);
    }

    /** @type {{breakpointRunId?: number, breakpointUrl?: string, reusedBreakpoint?: boolean}} */
    let breakpointInfo = {};
    let mode = /** @type {'desktop-focus' | 'full'} */ ('full');
    try {
        mode = resolvePolicyModeAtCommit(sha, execute);
    } catch {
        mode = 'full';
    }
    const releaseRequirements = selectReleaseGateRequirements('nightly-next', mode);
    if (releaseRequirements.requirePlatformBreakpoint) {
        breakpointInfo = await ensurePlatformBreakpointGreen({
            runCommand: execute,
            sha,
            pollIntervalMs,
            nowFn,
            sleepFn,
            stderr,
        });
        execute('git', ['fetch', '--no-tags', 'origin', 'main']);
        currentHead = execute('git', ['rev-parse', 'origin/main']);
        if (currentHead !== sha) {
            throw new Error(
                `origin/main moved from ${sha} to ${currentHead} while waiting for platform-breakpoint; aborting before dispatch.`,
            );
        }
    }

    const plan = planNext({ execute, date });
    if (plan.sha !== sha) {
        throw new Error(`origin/main moved from ${sha} to ${plan.sha} during planning; aborting before dispatch.`);
    }

    /** @type {Array<{number: number, url: string}>} */
    let githubAutoMergePrs = [];
    try {
        githubAutoMergePrs = findOpenGithubAutoMergePrs({ runCommand: execute });
    } catch {
        // Advisory warning only; never block dispatch on a PR-listing hiccup.
    }
    if (githubAutoMergePrs.length > 0) {
        const list = githubAutoMergePrs.map((pr) => (pr.url ? `#${pr.number} (${pr.url})` : `#${pr.number}`)).join(', ');
        stderr.write(
            `WARNING: Open PR(s) touching .github/ have auto-merge enabled (pause auto-merge so they cannot merge before publish): ${list}\n`,
        );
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
        return { ...plan, ...breakpointInfo, dispatched: true, appMergesOk: false, freezeOver: false };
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
    stderr.write(
        `APP MERGES OK: ${plan.tag} validated and reserved on ${plan.sha} (release run ${gate.releaseRunId}); .github/ changes stay frozen until publish.\n`,
    );

    const publish = await waitForNextPublish({
        runCommand: execute,
        releaseRunId: gate.releaseRunId,
        releaseUrl: gate.releaseUrl,
        pollIntervalMs,
        timeoutMs: publishTimeoutMs,
        nowFn,
        sleepFn,
        stderr,
    });
    stderr.write(`FREEZE OVER: ${plan.tag} published on ${plan.sha} (release run ${gate.releaseRunId}).\n`);
    return { ...plan, ...breakpointInfo, dispatched: true, appMergesOk: true, freezeOver: true, ...gate, ...publish };
}

if (process.argv[1] && import.meta.url === pathToFileURL(process.argv[1]).href) {
    const argv = process.argv.slice(2);
    const [mode, sha, version] = argv;
    if (mode === '--plan' && argv.length === 1) {
        console.log(JSON.stringify(planNext()));
    } else if (mode === '--assert-no-live-release-in-flight' && argv.length === 1) {
        assertNoLiveReleaseInFlight();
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
                    'Usage: node scripts/release/cut-next.mjs --plan | --assert-no-live-release-in-flight | --assert-candidate <sha> <version> | --wait-and-dispatch [--sha <sha>] [--no-wait-gate] [--poll-ms <ms>]',
                );
            }
        }
        const result = await waitAndDispatchNext({ targetSha, waitGate, pollIntervalMs });
        console.log(JSON.stringify(result));
    } else {
        throw new Error(
            'Usage: node scripts/release/cut-next.mjs --plan | --assert-no-live-release-in-flight | --assert-candidate <sha> <version> | --wait-and-dispatch [--sha <sha>] [--no-wait-gate] [--poll-ms <ms>]',
        );
    }
}
