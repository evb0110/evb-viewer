#!/usr/bin/env node
/**
 * Fail-fast yield watcher for superseded, already-failed `push` runs on `main`.
 *
 * Keeps `cancel-in-progress: false` for all healthy `main` push runs (so rapid
 * merges never starve green heads or cache saves), while preventing an already-
 * doomed slow `main` run (for example a `ci.yml` full run whose fast job failed
 * at minute 6 while Android Build has 12 minutes left) from blocking a newer
 * `main` push queued behind it.
 *
 * Safety invariants:
 * - Only operates on `eventName === 'push'` and `ref === 'refs/heads/main'`.
 * - Only yields after at least one required job in the current run has reached
 *   `status === 'completed'` with `conclusion === 'failure' | 'timed_out'` (so
 *   the failing job's conclusion and full logs are already recorded) AND a newer
 *   `main` push run (`id > currentRunId`) is waiting in the concurrency queue.
 * - Never cancels the latest `main` run when nothing is queued behind it, so
 *   full diagnostics remain visible.
 * - Fails safe on API errors (never cancels when uncertain).
 */
import { execFileSync } from 'node:child_process';
import { setTimeout as delay } from 'node:timers/promises';
import path from 'node:path';
import process from 'node:process';
import { fileURLToPath } from 'node:url';

export const DEFAULT_SELF_JOB_NAME = 'Yield superseded failed main run';
export const DEFAULT_POLL_INTERVAL_MS = 15_000;
export const DEFAULT_MAX_WATCH_MS = 40 * 60_000;

const IGNORED_WATCH_JOB_NAMES = new Set(['gates_ok', 'Sync scheduled full-CI status issue']);
const TERMINAL_FAILURE_CONCLUSIONS = new Set(['failure', 'timed_out']);
const QUEUED_RUN_STATUSES = new Set(['queued', 'waiting', 'pending']);

/**
 * Pure decision function for whether the current `main` push run should stop
 * watching, keep waiting, or yield (cancel itself) to a newer queued `main` push.
 * @param {{
 *   eventName: string,
 *   ref: string,
 *   currentRunId: number,
 *   selfJobName?: string | undefined,
 *   jobs: readonly {name?: string, status?: string, conclusion?: string | null}[],
 *   mainPushRuns: readonly {id?: number, status?: string, event?: string, head_branch?: string}[],
 * }} input
 * @returns {
 *   | {action: 'stop', reason: string}
 *   | {action: 'wait', reason: string, failedJobs: string[]}
 *   | {action: 'yield', reason: 'failed_and_superseded', failedJobs: string[], supersededByRunId: number}
 * }
 */
export function evaluateSupersededMainYield({ eventName, ref, currentRunId, selfJobName = DEFAULT_SELF_JOB_NAME, jobs, mainPushRuns }) {
    if (eventName !== 'push' || ref !== 'refs/heads/main' || !Number.isSafeInteger(currentRunId) || currentRunId < 1) {
        return { action: 'stop', reason: 'not_main_push' };
    }

    const gatesJob = jobs.find((job) => job?.name === 'gates_ok');
    if (gatesJob?.status === 'completed') {
        return { action: 'stop', reason: 'gates_ok_completed' };
    }

    const watchedJobs = jobs.filter(
        (job) => typeof job?.name === 'string' && job.name !== selfJobName && !IGNORED_WATCH_JOB_NAMES.has(job.name),
    );
    const nonBootstrapJobs = watchedJobs.filter(
        (job) => job.name !== 'Publication Policy' && !(job.name ?? '').startsWith('Changed Area Detection'),
    );
    if (nonBootstrapJobs.length === 0) {
        return { action: 'wait', reason: 'waiting_for_selected_jobs', failedJobs: [] };
    }

    const activeJobs = watchedJobs.filter((job) => job.status !== 'completed');
    if (activeJobs.length === 0) {
        return { action: 'stop', reason: gatesJob ? 'all_jobs_completed_gates_started' : 'all_jobs_completed' };
    }

    const failedJobs = watchedJobs
        .filter(
            (job) => job.status === 'completed' && typeof job.conclusion === 'string' && TERMINAL_FAILURE_CONCLUSIONS.has(job.conclusion),
        )
        .map((job) => /** @type {string} */ (job.name))
        .sort();

    if (failedJobs.length === 0) {
        return { action: 'wait', reason: 'healthy_in_progress', failedJobs: [] };
    }

    const newerQueuedIds = mainPushRuns
        .filter(
            (run) =>
                typeof run?.id === 'number' &&
                Number.isSafeInteger(run.id) &&
                run.id > currentRunId &&
                (run.event === undefined || run.event === 'push') &&
                (run.head_branch === undefined || run.head_branch === 'main') &&
                typeof run.status === 'string' &&
                QUEUED_RUN_STATUSES.has(run.status),
        )
        .map((run) => /** @type {number} */ (run.id));

    if (newerQueuedIds.length > 0) {
        return {
            action: 'yield',
            reason: 'failed_and_superseded',
            failedJobs,
            supersededByRunId: Math.max(...newerQueuedIds),
        };
    }

    return { action: 'wait', reason: 'failed_but_latest_main', failedJobs };
}

/** @param {string} endpoint */
function defaultGhApiJson(endpoint) {
    const raw = execFileSync('gh', ['api', '-H', 'Accept: application/vnd.github+json', endpoint], {
        encoding: 'utf8',
        maxBuffer: 16 * 1024 * 1024,
        stdio: ['ignore', 'pipe', 'pipe'],
    });
    return JSON.parse(raw);
}

/** @param {string} repo @param {number} runId */
function defaultCancelRun(repo, runId) {
    execFileSync(
        'gh',
        ['api', '--method', 'POST', '-H', 'Accept: application/vnd.github+json', `repos/${repo}/actions/runs/${runId}/cancel`],
        {
            encoding: 'utf8',
            stdio: ['ignore', 'pipe', 'pipe'],
        },
    );
}

/**
 * Watches the current `main` push run and yields (cancels) it only once a
 * required job has recorded a failure and a newer `main` push run is queued.
 * @param {{
 *   repo: string,
 *   workflowFile?: string | undefined,
 *   eventName: string,
 *   ref: string,
 *   currentRunId: number,
 *   selfJobName?: string | undefined,
 *   pollIntervalMs?: number | undefined,
 *   maxWatchMs?: number | undefined,
 *   apiJson?: ((endpoint: string) => unknown) | undefined,
 *   cancelRun?: ((repo: string, runId: number) => void) | undefined,
 *   nowFn?: (() => number) | undefined,
 *   sleepFn?: ((ms: number) => Promise<unknown>) | undefined,
 *   stderr?: {write: (chunk: string) => unknown} | undefined,
 * }} options
 */
export async function watchAndYieldSupersededMain({
    repo,
    workflowFile = 'ci.yml',
    eventName,
    ref,
    currentRunId,
    selfJobName = DEFAULT_SELF_JOB_NAME,
    pollIntervalMs = DEFAULT_POLL_INTERVAL_MS,
    maxWatchMs = DEFAULT_MAX_WATCH_MS,
    apiJson = defaultGhApiJson,
    cancelRun = defaultCancelRun,
    nowFn = Date.now,
    sleepFn = (ms) => delay(ms),
    stderr = { write: (chunk) => process.stderr.write(chunk) },
}) {
    if (eventName !== 'push' || ref !== 'refs/heads/main' || !Number.isSafeInteger(currentRunId) || currentRunId < 1) {
        return { yielded: false, reason: 'not_main_push' };
    }

    const startedAt = nowFn();
    let consecutiveAllDoneWithoutGates = 0;
    while (nowFn() - startedAt < maxWatchMs) {
        try {
            const jobsPayload = /** @type {{jobs?: {name?: string, status?: string, conclusion?: string | null}[]}} */ (
                apiJson(`repos/${repo}/actions/runs/${currentRunId}/jobs?per_page=100`)
            );
            const runsPayload = /** @type {{workflow_runs?: {id?: number, status?: string, event?: string, head_branch?: string}[]}} */ (
                apiJson(`repos/${repo}/actions/workflows/${workflowFile}/runs?branch=main&event=push&per_page=10`)
            );
            const jobs = Array.isArray(jobsPayload?.jobs) ? jobsPayload.jobs : [];
            const mainPushRuns = Array.isArray(runsPayload?.workflow_runs) ? runsPayload.workflow_runs : [];
            const decision = evaluateSupersededMainYield({
                eventName,
                ref,
                currentRunId,
                selfJobName,
                jobs,
                mainPushRuns,
            });
            if (decision.action === 'stop') {
                // Guard against a brief gap between Wave 1 completing and Wave 2 queueing:
                // stop immediately once gates_ok exists, otherwise require two consecutive idle polls.
                if (decision.reason === 'all_jobs_completed') {
                    consecutiveAllDoneWithoutGates += 1;
                    if (consecutiveAllDoneWithoutGates < 2) {
                        await sleepFn(pollIntervalMs);
                        continue;
                    }
                }
                return { yielded: false, reason: decision.reason };
            }
            consecutiveAllDoneWithoutGates = 0;
            if (decision.action === 'yield') {
                stderr.write(
                    `Yielding doomed main push run ${currentRunId} (recorded failure in: ${decision.failedJobs.join(', ')}) ` +
                        `so queued main push run ${decision.supersededByRunId} can start immediately.\n`,
                );
                cancelRun(repo, currentRunId);
                return {
                    yielded: true,
                    reason: decision.reason,
                    failedJobs: decision.failedJobs,
                    supersededByRunId: decision.supersededByRunId,
                };
            }
        } catch (error) {
            const message = error instanceof Error ? error.message : String(error);
            stderr.write(`yield-superseded-main: transient API error (continuing without cancelling): ${message}\n`);
        }
        await sleepFn(pollIntervalMs);
    }

    return { yielded: false, reason: 'watch_budget_reached' };
}

const isDirectRun = process.argv[1] !== undefined && path.resolve(process.argv[1]) === fileURLToPath(import.meta.url);
if (isDirectRun) {
    const repo = process.env.GITHUB_REPOSITORY ?? '';
    const eventName = process.env.EVENT_NAME ?? process.env.GITHUB_EVENT_NAME ?? '';
    const ref = process.env.PUSH_REF ?? process.env.GITHUB_REF ?? '';
    const currentRunId = Number(process.env.RUN_ID ?? process.env.GITHUB_RUN_ID ?? '0');
    const result = await watchAndYieldSupersededMain({
        repo,
        eventName,
        ref,
        currentRunId,
    });
    process.stdout.write(`${JSON.stringify(result)}\n`);
}
