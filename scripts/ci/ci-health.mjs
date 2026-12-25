#!/usr/bin/env node
// Reports what main-branch CI has been doing lately: how many push runs
// failed, how many were cancelled without a verdict, which jobs and steps
// fail most, which runs flipped from red to green on a rerun (the flake
// signal), which jobs take longest, and which commit first made a failing job
// red. The report also names that first red commit for each currently failing
// job. Read it before adding a retry, a sleep, or a timeout, and read it again
// after removing a check.
//
// Usage: node scripts/ci/ci-health.mjs [--days 7] [--limit 300] [--jobs 40]
//        [--workflow ci.yml] [--branch main] [--json]
//
// The second mode answers one commit's question instead of the trend:
//
//        node scripts/ci/ci-health.mjs --sha <rev> [--json]
//        node scripts/ci/ci-health.mjs --attribute        (rev: origin/main)
//
// The third mode measures the verdict itself, which is the metric the tier
// split is judged by:
//
//        node scripts/ci/ci-health.mjs --verdict-times [--days 7] [--json]
//
// Landing telemetry covers both events and each workflow attempt:
//
//        node scripts/ci/ci-health.mjs --landing [--days 7] [--json]
//            [--sync-issue [--dry-run]]
//
// The SHA mode prints the required verdict's per-job result for that commit
// and marks every failure NEW or INHERITED, with the first bad SHA per failing
// job. Run it before diagnosing a red main: an INHERITED failure belongs to
// another commit and re-diagnosing it costs a turn for nothing.
//
// Needs an authenticated `gh`. Issue synchronization requires --sync-issue.

import { execFile, execFileSync } from 'node:child_process';
import { setTimeout as delay } from 'node:timers/promises';
import { fileURLToPath } from 'node:url';
import { parseArgs, promisify } from 'node:util';

/** @typedef {{id: number, run_number: number, run_attempt?: number, head_sha: string, status: string, conclusion: string | null, created_at: string, updated_at?: string, html_url?: string}} IRun */
/** @typedef {{finishedMs: number, minutes: number, red: boolean, sha: string, startedMs: number}} IVerdict */
/** @typedef {{candidates: number, from: string, hoursWithoutGreenShare: number | null, longestRedStreak: number, medianMinutes: number | null, p90Minutes: number | null, redShare: number | null, to: string, withoutVerdict: number}} IVerdictWindow */
/** @typedef {{id: number, name: string, conclusion: string | null, created_at?: string | null, started_at?: string | null, completed_at?: string | null, steps?: {name: string, conclusion: string | null}[]}} IJob */
/** @typedef {{run: IRun, job: IJob, verdict: 'red' | 'green'}} IJobVerdict */
/** @typedef {{name: string, state: 'streak' | 'flapping', firstRed: {sha: string, subject: string, runNumber: number, date: string}, olderThanWindow: boolean, redRuns: number, greenRuns: number, evidence: {lines: string[], more: number, unavailable: boolean}}} IAttribution */
/** @typedef {IAttribution & {firstRedRunId: number, firstRedJobId: number}} IRawAttribution */
/** @typedef {{sha: string, subject: string, runNumber: number, date: string}} IFirstBad */
/** @typedef {{name: string, conclusion: string | null | undefined, attribution: 'NEW' | 'INHERITED' | 'UNDETERMINED' | null, firstBad: IFirstBad | null, olderThanWindow: boolean, candidates?: string[], lastGood?: string | null, firstBadCandidates?: string[]}} IShaJobVerdict */
/** @typedef {{tier: string, workflow: string, found: boolean, run: IRun | null, jobs: IShaJobVerdict[]}} IShaTier */

// The workflow a commit is judged by: the one required verdict that branch
// protection and the release cutter read. Nightly is deliberately absent: it
// is not about a commit.
const TIER_WORKFLOWS = [
    {
        tier: 'required',
        workflow: 'ci.yml',
    },
];

const { values: options } = parseArgs({
    options: {
        attribute: {
            default: false,
            type: 'boolean',
        },
        branch: {
            default: 'main',
            type: 'string',
        },
        days: {
            default: '7',
            type: 'string',
        },
        'dry-run': { type: 'boolean' },
        jobs: {
            default: '40',
            type: 'string',
        },
        json: {
            default: false,
            type: 'boolean',
        },
        landing: { type: 'boolean' },
        limit: {
            default: '300',
            type: 'string',
        },
        sha: {
            default: '',
            type: 'string',
        },
        'sync-issue': { type: 'boolean' },
        'verdict-times': {
            default: false,
            type: 'boolean',
        },
        workflow: {
            default: 'ci.yml',
            type: 'string',
        },
    },
});

// A read of the Actions API that dies in the network is worth asking again; a
// read the API answered with an error is not. This is a reporting client, not
// a check, so a bounded re-read hides no defect.
const NETWORK_FAILURE =
    /TLS handshake timeout|connection reset|i\/o timeout|EOF|timeout awaiting|temporary failure|could not resolve host|HTTP 50[234]|fetch failed|ECONNRESET|ETIMEDOUT|EAI_AGAIN|UND_ERR_|socket hang up/iu;
const SERVER_FAILURE = /HTTP 50[234]/u;
const NETWORK_ATTEMPTS = 4;
const LANDING_API_CONCURRENCY = 16;
const GH_MAX_BUFFER = 256 * 1024 * 1024;
const execFileAsync = promisify(execFile);

/** @param {unknown} error @returns {string} */
function describeGhFailure(error) {
    const stderr = error && typeof error === 'object' && 'stderr' in error ? String(error.stderr ?? '') : '';
    const message = error instanceof Error ? error.message : String(error);
    return (stderr.trim() || message).split('\n')[0];
}

/** @param {unknown} error @returns {boolean} */
function isNetworkFailure(error) {
    return NETWORK_FAILURE.test(describeGhFailure(error));
}

/** @param {string[]} args @param {boolean} [quiet=false] @returns {string} */
function gh(args, quiet = false) {
    for (let attempt = 1; ; attempt += 1) {
        try {
            return execFileSync('gh', args, {
                encoding: 'utf8',
                maxBuffer: GH_MAX_BUFFER,
                stdio: ['ignore', 'pipe', 'pipe'],
            });
        } catch (error) {
            if (attempt >= NETWORK_ATTEMPTS || !isNetworkFailure(error)) {
                if (!quiet) {
                    process.stderr.write(`${describeGhFailure(error)}\n`);
                }
                throw error;
            }
            Atomics.wait(new Int32Array(new SharedArrayBuffer(4)), 0, 0, 1_500 * attempt);
        }
    }
}

/** @param {string[]} args @returns {string | null} */
function ghOptional(args) {
    try {
        return gh(args, true);
    } catch {
        return null;
    }
}

/** @template T @param {string} endpoint @param {string} jq @param {boolean} [quiet=false] @returns {T[]} */
function ghLines(endpoint, jq, quiet = false) {
    return gh(['api', '--paginate', '-H', 'Accept: application/vnd.github+json', endpoint, '--jq', jq], quiet)
        .split('\n')
        .filter(Boolean)
        .map((line) => JSON.parse(line));
}

/** @param {number} days @returns {string} */
function sinceDate(days) {
    return new Date(Date.now() - days * 24 * 60 * 60 * 1000).toISOString().slice(0, 10);
}

const subjects = new Map();

/** @param {string} sha @returns {string} */
function gitSubject(sha) {
    const cached = subjects.get(sha);
    if (cached) {
        return cached;
    }
    let subject = '(not in local history)';
    try {
        const output = execFileSync('git', ['log', '-1', '--format=%s', sha], {
            encoding: 'utf8',
            stdio: ['ignore', 'pipe', 'ignore'],
        }).trim();
        if (output) {
            subject = output;
        }
    } catch {
        // The API may report a commit that this checkout does not contain.
    }
    subjects.set(sha, subject);
    return subject;
}

/** @param {string} createdAt @returns {string} */
function runDate(createdAt) {
    return createdAt.slice(0, 10);
}

/** @param {{run: IRun, jobs: IJob[]}} left @param {{run: IRun, jobs: IJob[]}} right @returns {number} */
function compareInspectedRuns(left, right) {
    const byCreatedAt = Date.parse(left.run.created_at) - Date.parse(right.run.created_at);
    return byCreatedAt || left.run.id - right.run.id;
}

/** @param {string} line @returns {boolean} */
function isFailureEvidence(line) {
    return (
        /\bFAIL\s+(?:\|[^|]+\|\s+)?\S.*\s+>\s+.+/.test(line) ||
        line.includes('×') ||
        /\S+:\d+:\d+\s+error\b/.test(line) ||
        /\berror TS\b/.test(line)
    );
}

// `gh run view --log-failed` prefixes every line with the job name, the step
// name, and an ISO timestamp, separated by tabs and a space.
/** @param {string} line @returns {string} */
function logMessage(line) {
    const message = line.slice(line.lastIndexOf('\t') + 1);
    return message.replace(/^\d{4}-\d{2}-\d{2}T[\d:.]+Z\s*/, '').trim();
}

/** @param {string} log */
function logMessages(log) {
    const ansiPattern = new RegExp(`${String.fromCharCode(27)}(?:[@-Z\\\\-_]|\\[[0-?]*[ -/]*[@-~])`, 'g');
    return log
        .replace(ansiPattern, '')
        .replace(/\^\[\[[0-?]*[ -/]*[@-~]/g, '')
        .split(/\r?\n/)
        .map(logMessage)
        .filter(Boolean);
}

/**
 * The tests a job log names as failed by Vitest, cargo test or cargo nextest, each once.
 *
 * @param {string} log @returns {{file: string, title: string}[]}
 */
export function failedTests(log) {
    const tests = new Map();
    for (const line of logMessages(log)) {
        const vitest = /^FAIL\s+(?:\|[^|]+\|\s+|\S+\s+)?(\S+\.[cm]?[jt]sx?)\s+>\s+(.+)$/u.exec(line);
        const nextest = /^FAIL\s+\[\s*[\d.]+s\]\s+(?:\(\s*\d+\/\d+\)\s+)?(\S+)\s+(\S+)$/u.exec(line);
        const cargo = /^test\s+(.+?)(?:\s+-\s+should panic)?\s+\.\.\.\s+FAILED$/u.exec(line);
        const [file, title] = vitest?.slice(1) ?? nextest?.slice(1) ?? (cargo ? ['cargo test', cargo[1]] : []);
        if (file && title) {
            tests.set(`${file} > ${title}`, { file, title });
        }
    }
    return [...tests.values()];
}

/** @param {string} log @returns {{lines: string[], more: number, unavailable: boolean}} */
function extractFailureEvidence(log) {
    const messages = logMessages(log);
    const testMatches = messages.filter(isFailureEvidence);
    const matches =
        testMatches.length > 0
            ? testMatches
            : messages.filter((line) => line.startsWith('##[error]')).map((line) => line.slice('##[error]'.length));
    return {
        lines: matches.slice(0, 8),
        more: Math.max(0, matches.length - 8),
        unavailable: false,
    };
}

/** @param {IJob} job */
function isAggregateJob(job) {
    return job.name === 'gates_ok' || job.name === 'draft_gates';
}

/** @param {number} runId @param {number} jobId @returns {{lines: string[], more: number, unavailable: boolean}} */
function failureEvidence(runId, jobId) {
    const log = ghOptional(['run', 'view', String(runId), '--log-failed', '--job', String(jobId)]);
    return log === null
        ? {
              lines: [],
              more: 0,
              unavailable: true,
          }
        : extractFailureEvidence(log);
}

/** @param {IRun[]} runs */
function summarizeRuns(runs) {
    const byConclusion = new Map();
    const bySha = new Map();
    for (const run of runs) {
        const key = run.status === 'completed' ? (run.conclusion ?? 'unknown') : run.status;
        byConclusion.set(key, (byConclusion.get(key) ?? 0) + 1);
        const attempts = bySha.get(run.head_sha) ?? [];
        attempts.push(run);
        bySha.set(run.head_sha, attempts);
    }
    const reruns = [];
    for (const [sha, attempts] of bySha) {
        const retried = attempts.filter((run) => (run.run_attempt ?? 1) > 1);
        if (attempts.length < 2 && retried.length === 0) {
            continue;
        }
        const conclusions = new Set(attempts.map((run) => run.conclusion).filter(Boolean));
        reruns.push({
            flipped: conclusions.has('failure') && conclusions.has('success'),
            sha,
        });
    }
    return {
        byConclusion: Object.fromEntries([...byConclusion].sort((left, right) => right[1] - left[1])),
        flippedShas: reruns.filter((entry) => entry.flipped).map((entry) => entry.sha),
        rerunShas: reruns.map((entry) => entry.sha),
        total: runs.length,
    };
}

/** @param {{run: IRun, jobs: IJob[]}[]} inspected */
function summarizeJobs(inspected) {
    const failures = new Map();
    const durations = new Map();
    for (const { jobs } of inspected) {
        for (const job of jobs) {
            if (isAggregateJob(job)) {
                continue;
            }
            if (job.conclusion === 'failure') {
                const entry = failures.get(job.name) ?? {
                    count: 0,
                    steps: new Map(),
                };
                entry.count += 1;
                for (const step of job.steps ?? []) {
                    if (step.conclusion === 'failure') {
                        entry.steps.set(step.name, (entry.steps.get(step.name) ?? 0) + 1);
                    }
                }
                failures.set(job.name, entry);
            }
            if (job.conclusion === 'success' && job.started_at && job.completed_at) {
                const minutes = (Date.parse(job.completed_at) - Date.parse(job.started_at)) / 60_000;
                durations.set(job.name, [...(durations.get(job.name) ?? []), minutes]);
            }
        }
    }
    const median = (values) => {
        const sorted = [...values].sort((left, right) => left - right);
        return sorted[Math.floor(sorted.length / 2)];
    };
    return {
        failingJobs: [...failures]
            .sort((left, right) => right[1].count - left[1].count)
            .map(([name, entry]) => ({
                count: entry.count,
                name,
                steps: [...entry.steps]
                    .sort((left, right) => right[1] - left[1])
                    .map(([step, count]) => ({
                        count,
                        step,
                    })),
            })),
        inspectedRuns: inspected.length,
        slowestJobs: [...durations]
            .map(([name, values]) => ({
                medianMinutes: median(values),
                name,
                samples: values.length,
            }))
            .sort((left, right) => right.medianMinutes - left.medianMinutes)
            .slice(0, 8),
    };
}

/** @param {{run: IRun, jobs: IJob[]}[]} inspected @returns {IRawAttribution[]} */
function summarizeAttribution(inspected) {
    const chronological = [...inspected].sort(compareInspectedRuns);
    const current = chronological[chronological.length - 1];
    if (!current) {
        return [];
    }
    /** @type {Map<string, IJobVerdict[]>} */
    const verdictsByName = new Map();
    for (const inspectedRun of chronological) {
        for (const job of inspectedRun.jobs) {
            if (isAggregateJob(job)) {
                continue;
            }
            const verdict = job.conclusion === 'failure' ? 'red' : job.conclusion === 'success' ? 'green' : null;
            if (!verdict) {
                continue;
            }
            const verdicts = verdictsByName.get(job.name) ?? [];
            verdicts.push({
                job,
                run: inspectedRun.run,
                verdict,
            });
            verdictsByName.set(job.name, verdicts);
        }
    }
    return current.jobs
        .filter((job) => !isAggregateJob(job) && job.conclusion === 'failure')
        .sort((left, right) => left.name.localeCompare(right.name))
        .flatMap((job) => {
            const verdicts = verdictsByName.get(job.name) ?? [];
            const firstRedIndex = verdicts.findIndex((entry) => entry.verdict === 'red');
            if (firstRedIndex < 0) {
                return [];
            }
            const sinceFirstRed = verdicts.slice(firstRedIndex);
            const redRuns = sinceFirstRed.filter((entry) => entry.verdict === 'red').length;
            const greenRuns = sinceFirstRed.filter((entry) => entry.verdict === 'green').length;
            const firstRed = verdicts[firstRedIndex];
            return [
                {
                    name: job.name,
                    state: greenRuns === 0 ? 'streak' : 'flapping',
                    firstRed: {
                        date: runDate(firstRed.run.created_at),
                        runNumber: firstRed.run.run_number,
                        sha: firstRed.run.head_sha.slice(0, 10),
                        subject: gitSubject(firstRed.run.head_sha),
                    },
                    firstRedJobId: firstRed.job.id,
                    firstRedRunId: firstRed.run.id,
                    olderThanWindow: firstRed.run.id === chronological[0].run.id,
                    redRuns,
                    greenRuns,
                    evidence: {
                        lines: [],
                        more: 0,
                        unavailable: false,
                    },
                },
            ];
        });
}

/**
 * One commit's verdict in one tier. `INHERITED` means the job was already
 * failing on the previous run of that tier that produced a verdict for it, so
 * this commit did not cause it. `firstBad` walks the consecutive red streak
 * back to the run that started it. `NEW` needs a green verdict on the run
 * directly before this one. When runs in between were superseded or skipped the
 * job, the break is somewhere in that range and the answer is `UNDETERMINED`
 * with its candidates: naming this commit would blame whichever push happened
 * to finish first. The same holds for the start of an inherited streak: when
 * superseded runs sit between its first red verdict and the green before it,
 * `firstBadCandidates` lists that range instead of trusting the first red.
 *
 * @param {{run: IRun, jobs: IJob[]}[]} inspected
 * @param {string} sha
 * @returns {{found: boolean, run: IRun | null, jobs: IShaJobVerdict[]}}
 */
export function classifyShaJobs(inspected, sha) {
    const chronological = [...inspected].sort(compareInspectedRuns);
    const targetIndex = chronological.findLastIndex((entry) => entry.run.head_sha.startsWith(sha));
    const target = chronological[targetIndex];
    if (!target) {
        return {
            found: false,
            jobs: [],
            run: null,
        };
    }
    const earlier = chronological.slice(0, targetIndex);

    return {
        found: true,
        run: target.run,
        jobs: target.jobs
            .filter((job) => !isAggregateJob(job))
            .sort((left, right) => left.name.localeCompare(right.name))
            .map((job) => {
                if (job.conclusion !== 'failure') {
                    return {
                        attribution: null,
                        conclusion: job.conclusion,
                        firstBad: null,
                        name: job.name,
                        olderThanWindow: false,
                    };
                }
                // A skipped or cancelled job proves nothing either way, so the
                // streak only looks at runs that reached a verdict for it.
                const history = earlier
                    .map((entry) => ({
                        entry,
                        verdict: entry.jobs.find((candidate) => candidate.name === job.name)?.conclusion,
                    }))
                    .filter((item) => item.verdict === 'failure' || item.verdict === 'success');
                let index = history.length - 1;
                let firstBad = target;
                while (index >= 0 && history[index].verdict === 'failure') {
                    firstBad = history[index].entry;
                    index -= 1;
                }
                const lastVerdict = history.at(-1);
                const inherited = lastVerdict?.verdict === 'failure';
                const greenBeforeStreak = index >= 0 ? history[index].entry : null;
                const unjudgedBeforeStreak = greenBeforeStreak
                    ? chronological.slice(chronological.indexOf(greenBeforeStreak) + 1, chronological.indexOf(firstBad))
                    : [];
                const streakRange =
                    inherited && unjudgedBeforeStreak.length > 0 && greenBeforeStreak
                        ? {
                              firstBadCandidates: [
                                  ...unjudgedBeforeStreak.map((entry) => entry.run.head_sha.slice(0, 10)),
                                  firstBad.run.head_sha.slice(0, 10),
                              ],
                              lastGood: greenBeforeStreak.run.head_sha.slice(0, 10),
                          }
                        : {};
                // Runs after the last verdict that never judged this job.
                const unjudged = lastVerdict ? earlier.slice(earlier.indexOf(lastVerdict.entry) + 1) : earlier;
                const undetermined = !inherited && unjudged.length > 0;

                return {
                    attribution: inherited ? 'INHERITED' : undetermined ? 'UNDETERMINED' : 'NEW',
                    ...(undetermined
                        ? {
                              candidates: [...unjudged.map((entry) => entry.run.head_sha.slice(0, 10)), target.run.head_sha.slice(0, 10)],
                              lastGood: lastVerdict ? lastVerdict.entry.run.head_sha.slice(0, 10) : null,
                          }
                        : streakRange),
                    conclusion: job.conclusion,
                    firstBad: {
                        date: runDate(firstBad.run.created_at),
                        runNumber: firstBad.run.run_number,
                        sha: firstBad.run.head_sha.slice(0, 10),
                        subject: gitSubject(firstBad.run.head_sha),
                    },
                    name: job.name,
                    olderThanWindow: index < 0 && firstBad.run.id === chronological[0]?.run.id,
                };
            }),
    };
}

/** @param {IShaTier[]} tiers @param {string} sha @returns {string} */
export function formatShaReport(tiers, sha) {
    const lines = [`CI attribution for ${sha.slice(0, 10)}: ${gitSubject(sha)}`];
    /** @type {string[]} */
    const newFailures = [];
    /** @type {string[]} */
    const inheritedFailures = [];
    /** @type {string[]} */
    const undeterminedFailures = [];

    for (const tier of tiers) {
        if (!tier.found || !tier.run) {
            lines.push(`  ${tier.tier} (${tier.workflow}): no run for this commit`);
            continue;
        }
        const state = tier.run.status === 'completed' ? (tier.run.conclusion ?? 'unknown') : tier.run.status;
        const superseded = state === 'cancelled' ? ' (superseded, not a verdict)' : '';
        lines.push(`  ${tier.tier} (${tier.workflow}) run ${tier.run.id}: ${state}${superseded}`);
        const failed = tier.jobs.filter((job) => job.conclusion === 'failure');
        for (const job of failed) {
            if (job.attribution === 'UNDETERMINED') {
                undeterminedFailures.push(job.name);
                const candidates = job.candidates ?? [];
                lines.push(
                    `    UNDETERMINED ${job.name}: last green ${job.lastGood ?? 'not in the inspected window'}; ` +
                        `${candidates.length - 1} run(s) in between gave no verdict for it; ` +
                        `the break is in one of ${candidates.join(', ')}`,
                );
                continue;
            }
            (job.attribution === 'NEW' ? newFailures : inheritedFailures).push(job.name);
            if (job.firstBadCandidates) {
                lines.push(
                    `    ${job.attribution} ${job.name}: broke in one of ${job.firstBadCandidates.join(', ')} ` +
                        `(last green ${job.lastGood}; the runs before the first red run ` +
                        `#${job.firstBad?.runNumber} were superseded)`,
                );
                continue;
            }
            const since = job.olderThanWindow ? 'first bad at or before' : 'first bad';
            lines.push(
                `    ${job.attribution} ${job.name}: ${since} ${job.firstBad?.sha} ` +
                    `(run #${job.firstBad?.runNumber}, ${job.firstBad?.date}) ${job.firstBad?.subject}`,
            );
        }
        const passed = tier.jobs.filter((job) => job.conclusion === 'success').length;
        const other = tier.jobs.length - passed - failed.length;
        lines.push(`    ${passed} passed, ${failed.length} failed, ${other} skipped or cancelled`);
    }

    if (newFailures.length > 0) {
        lines.push(`verdict: this commit broke ${newFailures.join(', ')}`);
    }
    if (undeterminedFailures.length > 0) {
        lines.push(
            `verdict: ${undeterminedFailures.join(', ')} broke somewhere in the listed range; ` +
                'earlier runs were superseded, so bisect the candidates before blaming this commit',
        );
    }
    if (newFailures.length === 0 && undeterminedFailures.length === 0) {
        lines.push(
            inheritedFailures.length > 0
                ? `verdict: every failure is inherited; do not re-diagnose ${inheritedFailures.join(', ')}`
                : 'verdict: no failing job attributable to this commit',
        );
    }
    return `${lines.join('\n')}\n`;
}

const HOUR_MS = 60 * 60 * 1000;

/**
 * A run only carries a verdict when it completed with success or failure. A
 * cancelled run proves nothing, so it is counted separately rather than
 * averaged into the time it took to say nothing.
 *
 * @param {IRun} run @returns {IVerdict | null}
 */
function toVerdict(run) {
    if (run.status !== 'completed' || (run.conclusion !== 'success' && run.conclusion !== 'failure')) {
        return null;
    }
    const startedMs = Date.parse(run.created_at);
    const finishedMs = Date.parse(run.updated_at ?? run.created_at);
    if (!Number.isFinite(startedMs) || !Number.isFinite(finishedMs) || finishedMs < startedMs) {
        return null;
    }
    return {
        finishedMs,
        minutes: (finishedMs - startedMs) / 60_000,
        red: run.conclusion === 'failure',
        sha: run.head_sha,
        startedMs,
    };
}

/** @param {number[]} values @param {number} fraction @returns {number | null} */
function nearestRank(values, fraction) {
    if (values.length === 0) {
        return null;
    }
    const sorted = [...values].sort((left, right) => left - right);
    return sorted[Math.min(sorted.length - 1, Math.max(0, Math.ceil(fraction * sorted.length) - 1))] ?? null;
}

/**
 * Hours main spent without a green required verdict. An hour is judged by the
 * newest verdict that had landed by its end, so verdicts from before the
 * window still colour its first hours. An hour with no verdict behind it at
 * all is unknown, not red, and leaves the denominator.
 *
 * @param {IVerdict[]} chronological @param {number} fromMs @param {number} toMs
 * @returns {number | null}
 */
function hoursWithoutGreenShare(chronological, fromMs, toMs) {
    let known = 0;
    let withoutGreen = 0;
    for (let hourEnd = fromMs + HOUR_MS; hourEnd <= toMs; hourEnd += HOUR_MS) {
        const latest = chronological.filter((verdict) => verdict.finishedMs <= hourEnd).at(-1);
        if (!latest) {
            continue;
        }
        known += 1;
        if (latest.red) {
            withoutGreen += 1;
        }
    }
    return known === 0 ? null : withoutGreen / known;
}

/**
 * One window's verdict metrics. Each candidate counts once, through the first
 * verdict its SHA reached: that is the wait the pusher actually paid, and a
 * rerun hours later would otherwise be reported as a slow verdict. Hour
 * coverage uses every verdict, because a rerun that turns green does restore
 * main.
 *
 * @param {IVerdict[]} chronological every verdict, oldest first
 * @param {number} fromMs @param {number} toMs @param {number} cancelled
 * @returns {IVerdictWindow}
 */
function summarizeVerdictWindow(chronological, fromMs, toMs, cancelled) {
    /** @type {Map<string, IVerdict>} */
    const firstBySha = new Map();
    for (const verdict of chronological) {
        if (verdict.startedMs >= fromMs && verdict.startedMs < toMs && !firstBySha.has(verdict.sha)) {
            firstBySha.set(verdict.sha, verdict);
        }
    }
    const candidates = [...firstBySha.values()];
    const minutes = candidates.map((verdict) => verdict.minutes);
    const reds = candidates.filter((verdict) => verdict.red).length;

    let longestRedStreak = 0;
    let currentStreak = 0;
    for (const verdict of candidates) {
        currentStreak = verdict.red ? currentStreak + 1 : 0;
        longestRedStreak = Math.max(longestRedStreak, currentStreak);
    }

    return {
        candidates: candidates.length,
        from: new Date(fromMs).toISOString().slice(0, 16),
        hoursWithoutGreenShare: hoursWithoutGreenShare(chronological, fromMs, toMs),
        longestRedStreak,
        medianMinutes: nearestRank(minutes, 0.5),
        p90Minutes: nearestRank(minutes, 0.9),
        redShare: candidates.length === 0 ? null : reds / candidates.length,
        to: new Date(toMs).toISOString().slice(0, 16),
        withoutVerdict: cancelled,
    };
}

/**
 * Median and p90 time from a pushed candidate to a trustworthy required
 * verdict, with the previous equal window beside it so the trend is visible.
 * Both timestamps come from the run itself, so nothing has to be recorded by
 * hand.
 *
 * @param {IRun[]} runs push runs covering twice the window, any order
 * @param {{days: number, now: number}} scope
 * @returns {{current: IVerdictWindow, previous: IVerdictWindow}}
 */
export function summarizeVerdictTimes(runs, { days, now }) {
    const windowMs = days * 24 * HOUR_MS;
    const currentFromMs = now - windowMs;
    const previousFromMs = currentFromMs - windowMs;
    const chronological = runs
        .map(toVerdict)
        .filter((verdict) => verdict !== null)
        .sort((left, right) => left.finishedMs - right.finishedMs);
    /** @param {number} fromMs @param {number} toMs */
    const cancelledIn = (fromMs, toMs) =>
        runs.filter((run) => {
            const startedMs = Date.parse(run.created_at);
            return (
                run.status === 'completed' &&
                run.conclusion === 'cancelled' &&
                Number.isFinite(startedMs) &&
                startedMs >= fromMs &&
                startedMs < toMs
            );
        }).length;

    return {
        current: summarizeVerdictWindow(chronological, currentFromMs, now, cancelledIn(currentFromMs, now)),
        previous: summarizeVerdictWindow(chronological, previousFromMs, currentFromMs, cancelledIn(previousFromMs, currentFromMs)),
    };
}

/** @param {number | null} value @param {string} suffix @returns {string} */
function formatMetric(value, suffix) {
    return value === null ? 'n/a' : `${value.toFixed(1)}${suffix}`;
}

/** @param {number | null} share @returns {string} */
function formatShare(share) {
    return share === null ? 'n/a' : `${Math.round(share * 100)}%`;
}

/** @param {{current: IVerdictWindow, previous: IVerdictWindow}} windows @param {{branch: string, workflow: string}} scope @returns {string} */
export function formatVerdictTimesReport(windows, scope) {
    const rows = [
        {
            label: 'current',
            window: windows.current,
        },
        {
            label: 'previous',
            window: windows.previous,
        },
    ].map(({ label, window }) => ({
        cells: [
            String(window.candidates).padStart(4),
            formatMetric(window.medianMinutes, 'm').padStart(7),
            formatMetric(window.p90Minutes, 'm').padStart(7),
            formatShare(window.redShare).padStart(5),
            formatShare(window.hoursWithoutGreenShare).padStart(8),
            String(window.longestRedStreak).padStart(6),
            String(window.withoutVerdict).padStart(10),
        ],
        scope: `${label.padEnd(8)} ${window.from}..${window.to}`,
    }));
    const scopeWidth = Math.max(6, ...rows.map((row) => row.scope.length));
    const lines = [
        `Verdict times: ${scope.workflow} push runs on ${scope.branch}`,
        `  ${'window'.padEnd(scopeWidth)}  cand   median      p90    red  no-green  streak  no-verdict`,
        ...rows.map((row) => `  ${row.scope.padEnd(scopeWidth)}  ${row.cells.join('  ')}`),
        '  median and p90 are minutes from push to the completed required verdict; no-green is the share',
        '  of hours whose newest verdict was red; no-verdict counts cancelled runs, which prove nothing.',
    ];
    return `${lines.join('\n')}\n`;
}

/** @param {IRawAttribution[]} attribution @returns {IAttribution[]} */
function loadAttributionEvidence(attribution) {
    return attribution.map((entry) => {
        const { firstRedJobId, firstRedRunId, ...reportEntry } = entry;
        return {
            ...reportEntry,
            evidence: failureEvidence(firstRedRunId, firstRedJobId),
        };
    });
}

/** @param {number} part @param {number} whole @returns {string} */
function percent(part, whole) {
    return whole === 0 ? '0%' : `${Math.round((part / whole) * 100)}%`;
}

/** @param {ReturnType<typeof summarizeRuns>} runs @param {ReturnType<typeof summarizeJobs>} jobs @param {{branch: string, days: number, workflow: string}} scope @param {IAttribution[]} [attribution] */
function formatReport(runs, jobs, scope, attribution = []) {
    const lines = [`CI health: ${scope.workflow} push runs on ${scope.branch} since ${sinceDate(scope.days)}: ${runs.total} runs`];
    const conclusions = Object.entries(runs.byConclusion).map(([conclusion, count]) => {
        const note = conclusion === 'cancelled' ? ' (cancelled without a verdict, not a failure)' : '';
        return `  ${conclusion} ${count} (${percent(count, runs.total)})${note}`;
    });
    lines.push(...conclusions);
    lines.push(
        `  reruns: ${runs.rerunShas.length} commits ran more than once; ` +
            `${runs.flippedShas.length} flipped between failure and success (flake signal)`,
    );
    for (const sha of runs.flippedShas.slice(0, 10)) {
        lines.push(`    flipped: ${sha.slice(0, 10)}`);
    }
    lines.push(`Failing jobs in the last ${jobs.inspectedRuns} completed runs:`);
    if (jobs.failingJobs.length === 0) {
        lines.push('  none');
    }
    for (const job of jobs.failingJobs) {
        const steps = job.steps.map((step) => `${step.step} ${step.count}`).join(', ');
        lines.push(`  ${job.count.toString().padStart(3)}  ${job.name}${steps ? `  [${steps}]` : ''}`);
    }
    lines.push('Attribution:');
    if (attribution.length === 0) {
        lines.push('  none');
    }
    for (const entry of attribution) {
        const counts =
            entry.state === 'flapping'
                ? `${entry.redRuns} red, ${entry.greenRuns} green`
                : `${entry.redRuns} red verdict${entry.redRuns === 1 ? '' : 's'}`;
        const since = entry.olderThanWindow ? 'since at least' : 'since';
        lines.push(
            `  ${entry.name}: ${entry.state} ${since} ${entry.firstRed.sha} ` +
                `(run #${entry.firstRed.runNumber}, ${entry.firstRed.date}, ${counts}): ` +
                entry.firstRed.subject +
                (entry.olderThanWindow ? ' [oldest inspected run; widen --jobs to find the start]' : ''),
        );
        if (entry.evidence.unavailable) {
            lines.push('    log: unavailable');
        } else if (entry.evidence.lines.length === 0) {
            lines.push('    log: no matching failure lines');
        } else {
            lines.push('    log:');
            for (const line of entry.evidence.lines) {
                lines.push(`      ${line}`);
            }
            if (entry.evidence.more > 0) {
                lines.push(`      +${entry.evidence.more} more`);
            }
        }
    }
    lines.push('Slowest green jobs (median minutes):');
    for (const job of jobs.slowestJobs) {
        lines.push(`  ${job.medianMinutes.toFixed(1).padStart(6)}  ${job.name} (${job.samples} runs)`);
    }
    return `${lines.join('\n')}\n`;
}

/** @param {string} workflow @param {number} days @param {number} limit @param {boolean} [quiet=false] @returns {IRun[]} */
function listPushRuns(workflow, days, limit, quiet = false) {
    return ghLines(
        `repos/{owner}/{repo}/actions/workflows/${workflow}/runs?branch=${options.branch}` +
            `&event=push&per_page=100&created=>=${sinceDate(days)}`,
        '.workflow_runs[] | {id, run_number, run_attempt, head_sha, status, conclusion, created_at, updated_at, html_url}',
        quiet,
    ).slice(0, limit);
}

/** @param {IRun} run @returns {{run: IRun, jobs: IJob[]}} */
function withJobs(run) {
    return {
        jobs: /** @type {IJob[]} */ (
            ghLines(
                `repos/{owner}/{repo}/actions/runs/${run.id}/jobs?per_page=100`,
                '.jobs[] | {id, name, conclusion, started_at, completed_at, steps: [.steps[] | {name, conclusion}]}',
            )
        ),
        run,
    };
}

/** @param {string} rev @returns {string} */
function resolveRevision(rev) {
    try {
        return execFileSync('git', ['rev-parse', rev], {
            encoding: 'utf8',
            stdio: ['ignore', 'pipe', 'ignore'],
        }).trim();
    } catch {
        // Already a SHA, or a revision this checkout does not know. The run
        // lookup is a prefix match, so hand it through unchanged.
        return rev;
    }
}

function reportSha() {
    const days = Number(options.days);
    const limit = Number(options.limit);
    const jobsToInspect = Number(options.jobs);
    const sha = resolveRevision(options.sha || `${options.branch === 'main' ? 'origin/main' : options.branch}`);
    /** @type {IShaTier[]} */
    const tiers = TIER_WORKFLOWS.map(({ tier, workflow }) => {
        // A tier whose workflow file does not exist on the branch being asked
        // about reports nothing rather than aborting the other tier's answer.
        // Anything else, a network error above all, has to surface: silently
        // reading it as "no run" would report a green commit for an outage.
        let runs = [];
        try {
            runs = listPushRuns(workflow, days, limit, true);
        } catch (error) {
            const message = String(/** @type {{stderr?: unknown}} */ (error)?.stderr ?? '');
            if (!message.includes('HTTP 404')) {
                throw error;
            }
            return {
                found: false,
                jobs: [],
                run: null,
                tier,
                workflow,
            };
        }
        const newestFirst = runs
            .filter((run) => run.status === 'completed')
            .sort((left, right) => Date.parse(right.created_at) - Date.parse(left.created_at) || right.id - left.id);
        const targetPosition = Math.max(
            0,
            newestFirst.findIndex((run) => run.head_sha.startsWith(sha)),
        );
        const window = newestFirst.slice(targetPosition, targetPosition + jobsToInspect).map(withJobs);
        return {
            ...classifyShaJobs(window, sha),
            tier,
            workflow,
        };
    });

    if (options.json) {
        process.stdout.write(
            `${JSON.stringify(
                {
                    sha,
                    subject: gitSubject(sha),
                    tiers,
                    newFailures: tiers.flatMap((tier) => tier.jobs.filter((job) => job.attribution === 'NEW').map((job) => job.name)),
                    inheritedFailures: tiers.flatMap((tier) =>
                        tier.jobs.filter((job) => job.attribution === 'INHERITED').map((job) => job.name),
                    ),
                    undeterminedFailures: tiers.flatMap((tier) =>
                        tier.jobs.filter((job) => job.attribution === 'UNDETERMINED').map((job) => job.name),
                    ),
                },
                null,
                2,
            )}\n`,
        );
        return;
    }
    process.stdout.write(formatShaReport(tiers, sha));
}

function reportVerdictTimes() {
    const days = Number(options.days);
    // Both windows come from one fetch, so the previous window is measured the
    // same way the current one is.
    const runs = listPushRuns(options.workflow, days * 2, Number(options.limit) * 2);
    const windows = summarizeVerdictTimes(runs, {
        days,
        now: Date.now(),
    });
    if (options.json) {
        process.stdout.write(
            `${JSON.stringify(
                {
                    branch: options.branch,
                    days,
                    workflow: options.workflow,
                    ...windows,
                },
                null,
                2,
            )}\n`,
        );
        return;
    }
    process.stdout.write(
        formatVerdictTimesReport(windows, {
            branch: options.branch,
            workflow: options.workflow,
        }),
    );
}

/** @typedef {'opened' | 'synchronize' | 'labeled' | 'reopened' | 'ready_for_review'} TPrTriggerAction */
/** @typedef {IRun & {event: 'pull_request' | 'push', head_branch: string, html_url: string, repositoryId: number | null, pullNumbers: number[], run_started_at?: string, trigger_action?: TPrTriggerAction}} ILandingRun */
/** @typedef {{workflow: string, runs: number, sampledRuns?: number, runnerMinutes: number, unavailable: boolean}} INonLandingWorkflowSummary */
/** @typedef {{number: number, created_at: string, closed_at: string | null, updated_at: string, merged_at: string | null, merge_commit_sha: string | null, base: string, head: string, headBranch: string, repositoryId: number | null}} ILandingPr */
/** @typedef {{number: number, jobs: IJob[]}} IAttempt */
/** @typedef {{run: ILandingRun, attempts: IAttempt[]}} ILandingRunAttempts */
/** @typedef {{runId: number, attempt: number, jobId: number, conclusion: 'failure' | 'success', url: string}} ILandingJobVerdict */
/** @typedef {ILandingJobVerdict & {finished: number}} ITimedLandingJobVerdict */
/** @typedef {{jobName: string, sha: string, runId: number, attempts: ILandingJobVerdict[]}} ISameShaFlip */
/** @typedef {{from: number, to: number, branch: string, workflow: string}} ILandingScope */
/** @typedef {(args: string[]) => string | Promise<string>} IGhRunner */

const REUSE_JOBS = new Set(['Changed Area Detection', 'Publication Policy', 'Build Browser WASM', 'gates_ok']);
const REUSE_RUST_JOBS = new Set([...REUSE_JOBS, 'Rust', 'Scan Cleanup Catastrophe Oracle']);
const REUSE_SHARDED_RUST_JOBS = new Set([
    ...REUSE_JOBS,
    'Rust (scan-cleanup-lib)',
    'Rust (scan-cleanup-suite)',
    'Rust (pdf-page-ops)',
    'Rust (engine)',
    'Rust (other)',
    'Scan Cleanup Catastrophe Oracle',
]);
const DRAFT_JOBS = new Set([
    'Publication Policy',
    'Lint',
    'Typecheck',
    'Unit App & Core',
    'Unit App & Core (1/2)',
    'Unit App & Core (2/2)',
    'Unit Electron & Scripts',
    'Unit Tests',
    'Typecheck And Unit Tests',
    'Build Browser WASM',
]);
const NON_LANDING_WORKFLOWS = ['ci-nightly.yml', 'release.yml', 'store-appx.yml'];
const PR_TRIGGER_ACTIONS = new Set(['opened', 'synchronize', 'labeled', 'reopened', 'ready_for_review']);

/** @param {string | null | undefined} start @param {string | null | undefined} end */
function elapsedMinutes(start, end) {
    const elapsed = Date.parse(end ?? '') - Date.parse(start ?? '');
    return Number.isFinite(elapsed) && elapsed >= 0 ? elapsed / 60_000 : null;
}

/** @param {number[]} values */
function landingMedian(values) {
    const sorted = [...values].sort((left, right) => left - right);
    const middle = Math.floor(sorted.length / 2);
    return sorted.length ? (sorted[middle] + sorted[Math.floor((sorted.length - 1) / 2)]) / 2 : null;
}

/** @param {ILandingRun} run @param {IAttempt} attempt */
function attemptStartedAt(run, attempt) {
    if (attempt.number === 1) {
        return run.created_at;
    }
    return (
        attempt.jobs
            .map((job) => job.created_at ?? job.started_at ?? '')
            .filter(Boolean)
            .sort()[0] ?? (attempt.number === run.run_attempt ? run.run_started_at : undefined)
    );
}

/** @param {ILandingRunAttempts} inspected */
function isReadyMatrix({ attempts }) {
    const jobs = attempts.flatMap((attempt) => attempt.jobs);
    const gate = jobs.find(isAggregateJob);
    if (gate) {
        return gate.name === 'gates_ok';
    }
    // A ready attempt can be cancelled before its aggregate job is created.
    return jobs.some((job) => !job.name.startsWith('Changed Area Detection') && !DRAFT_JOBS.has(job.name) && job.conclusion !== 'skipped');
}

/** @param {ILandingRunAttempts[]} inspected @param {number} to @returns {ISameShaFlip[]} */
function findSameShaFlips(inspected, to) {
    /** @type {Map<string, {sha: string, jobName: string, verdicts: ITimedLandingJobVerdict[]}>} */
    const history = new Map();
    for (const { run, attempts } of inspected) {
        const sha = run.head_sha;
        for (const { number, jobs } of attempts) {
            for (const job of jobs) {
                if (isAggregateJob(job) || (job.conclusion !== 'failure' && job.conclusion !== 'success')) {
                    continue;
                }
                const finished = Date.parse(job.completed_at ?? '');
                if (finished > to) {
                    continue;
                }
                const key = JSON.stringify([sha, job.name]);
                const group = history.get(key) ?? { sha, jobName: job.name, verdicts: [] };
                group.verdicts.push({
                    attempt: number,
                    conclusion: job.conclusion,
                    finished,
                    jobId: job.id,
                    runId: run.id,
                    url: `${run.html_url}/job/${job.id}`,
                });
                history.set(key, group);
            }
        }
    }
    /** @type {ISameShaFlip[]} */
    const flips = [];
    for (const { sha, jobName, verdicts } of history.values()) {
        const green = verdicts.filter((entry) => entry.conclusion === 'success');
        /** @type {Map<number, Map<number, ITimedLandingJobVerdict>>} */
        const byRun = new Map();
        for (const red of verdicts.filter((entry) => entry.conclusion === 'failure')) {
            const pass =
                green.find((entry) => entry.runId === red.runId && entry.attempt > red.attempt) ??
                green.find((entry) => entry.runId !== red.runId && entry.finished > red.finished);
            if (!pass) {
                continue;
            }
            const matches = byRun.get(red.runId) ?? new Map();
            for (const entry of [red, pass]) {
                matches.set(entry.jobId, entry);
            }
            byRun.set(red.runId, matches);
        }
        for (const [runId, matches] of byRun) {
            const attempts = [...matches.values()]
                .sort((left, right) => left.finished - right.finished || left.runId - right.runId || left.attempt - right.attempt)
                .map(({ finished: _finished, ...entry }) => entry);
            flips.push({ jobName, sha, runId, attempts });
        }
    }
    return flips;
}

/** @param {ILandingRunAttempts[]} inspected @param {number} to */
function consecutiveHeadFailures(inspected, to) {
    /** @type {Map<string, Set<string>>} */
    const jobsByHead = new Map();
    for (const { run, attempts } of inspected) {
        const failed = jobsByHead.get(run.head_sha) ?? new Set();
        for (const { jobs } of attempts) {
            for (const job of jobs) {
                if (!isAggregateJob(job) && job.conclusion === 'failure' && Date.parse(job.completed_at ?? '') <= to) {
                    failed.add(job.name);
                }
            }
        }
        jobsByHead.set(run.head_sha, failed);
    }
    const streaks = [];
    /** @type {Map<string, string[]>} */
    const current = new Map();
    for (const [sha, failed] of jobsByHead) {
        for (const jobName of current.keys()) {
            if (!failed.has(jobName)) {
                current.delete(jobName);
            }
        }
        for (const jobName of failed) {
            const heads = current.get(jobName) ?? [];
            heads.push(sha);
            current.set(jobName, heads);
            if (heads.length === 2) {
                streaks.push({ jobName, heads });
            }
        }
    }
    return streaks;
}

/** @param {ILandingRunAttempts[]} inspected @param {ILandingPr[]} prs @param {ILandingScope} scope */
export function summarizeLanding(inspected, prs, { from, to, branch }) {
    const chronological = inspected
        .filter(({ run }) => Date.parse(run.created_at) >= from && Date.parse(run.created_at) <= to)
        .sort((left, right) => Date.parse(left.run.created_at) - Date.parse(right.run.created_at) || left.run.id - right.run.id);
    /** @type {Map<number, ILandingRunAttempts[]>} */
    const byPr = new Map();
    /** @type {Map<number, number[]>} */
    const matchesByRunId = new Map();
    for (const entry of chronological.filter(({ run }) => run.event === 'pull_request')) {
        const { run } = entry;
        // Actions clears pull_requests after a PR closes. Match a missing
        // association by head repository, branch and the PR's lifetime.
        const matches =
            run.pullNumbers.length > 0
                ? run.pullNumbers
                : prs
                      .filter(
                          (pr) =>
                              run.repositoryId !== null &&
                              pr.repositoryId === run.repositoryId &&
                              pr.headBranch === run.head_branch &&
                              pr.created_at <= run.created_at &&
                              (pr.closed_at === null || run.created_at <= pr.closed_at),
                      )
                      .map((pr) => pr.number);
        matchesByRunId.set(run.id, matches);
        for (const number of matches) {
            const entries = byPr.get(number) ?? [];
            entries.push(entry);
            byPr.set(number, entries);
        }
    }

    const merged = prs.filter((pr) => {
        const at = Date.parse(pr.merged_at ?? '');
        return pr.base === branch && at >= from && at <= to;
    });
    const landingTimes = [];
    const verdictTimes = [];
    let readyAttempts = 0;
    for (const pr of merged) {
        const mergeTime = pr.merged_at ?? '';
        const landingTime = elapsedMinutes(pr.created_at, mergeTime);
        if (landingTime !== null) {
            landingTimes.push(landingTime);
        }
        /** @type {{end: string, minutes: number} | undefined} */
        let verdict;
        for (const entry of byPr.get(pr.number) ?? []) {
            if (!isReadyMatrix(entry)) {
                continue;
            }
            for (const attempt of entry.attempts) {
                const startedAt = attemptStartedAt(entry.run, attempt);
                if (!startedAt || startedAt > mergeTime) {
                    continue;
                }
                readyAttempts += 1;
                if (entry.run.head_sha !== pr.head) {
                    continue;
                }
                const gate = attempt.jobs.find((job) => job.name === 'gates_ok' && job.conclusion === 'success');
                const end = gate?.completed_at;
                const minutes = elapsedMinutes(startedAt, end);
                if (end && end <= mergeTime && minutes !== null && (!verdict || end > verdict.end)) {
                    verdict = { end, minutes };
                }
            }
        }
        if (verdict) {
            verdictTimes.push(verdict.minutes);
        }
    }

    const mergedPrNumbers = new Set(merged.map((pr) => pr.number));
    const mergedShas = new Set(merged.map((pr) => pr.merge_commit_sha));
    const mainRuns = chronological.filter(
        ({ run, attempts }) =>
            run.event === 'push' &&
            run.head_branch === branch &&
            run.status === 'completed' &&
            run.conclusion === 'success' &&
            mergedShas.has(run.head_sha) &&
            attempts.some(({ jobs }) =>
                jobs.some((job) => job.name === 'gates_ok' && job.conclusion === 'success' && Date.parse(job.completed_at ?? '') <= to),
            ),
    );
    const reused = mainRuns.filter(({ attempts }) => {
        const ran = new Set(
            attempts.flatMap(({ jobs }) => jobs.filter((job) => job.conclusion !== 'skipped' && job.started_at).map((job) => job.name)),
        );
        return (
            (ran.size === REUSE_JOBS.size && [...ran].every((name) => REUSE_JOBS.has(name))) ||
            (ran.size === REUSE_RUST_JOBS.size && [...ran].every((name) => REUSE_RUST_JOBS.has(name))) ||
            (ran.size === REUSE_SHARDED_RUST_JOBS.size && [...ran].every((name) => REUSE_SHARDED_RUST_JOBS.has(name)))
        );
    }).length;

    let queued = 0;
    let jobMinutes = 0;
    for (const { attempts } of chronological) {
        for (const { jobs } of attempts) {
            for (const job of jobs) {
                if (job.conclusion === 'skipped' || !(Date.parse(job.completed_at ?? '') <= to)) {
                    continue;
                }
                const wait = elapsedMinutes(job.created_at, job.started_at);
                const work = elapsedMinutes(job.started_at, job.completed_at);
                if (wait !== null && work !== null) {
                    queued += wait;
                    jobMinutes += work + wait;
                }
            }
        }
    }

    const triggerCauses = {
        opened: 0,
        synchronize: 0,
        labeled: 0,
        reopened: 0,
        ready_for_review: 0,
        pull_request_unknown: 0,
        push: 0,
        rerun: 0,
    };
    const inferredPrRunPatterns = {
        firstSeenInWindow: 0,
        newHead: 0,
        sameHeadRetrigger: 0,
    };
    /** @type {Map<string, string>} */
    const lastShaByPrKey = new Map();
    /** @type {Set<number>} */
    const seenRunnerJobIds = new Set();
    let prRunnerMinutes = 0;
    let mainRunnerMinutes = 0;
    let failedOrCancelledRunnerMinutes = 0;
    let unmatchedRunnerMinutes = 0;
    let missingTimestampJobCount = 0;
    for (const { run, attempts } of chronological) {
        const isPrRun = run.event === 'pull_request';
        const isMainPush = run.event === 'push' && run.head_branch === branch;
        if (!isPrRun && !isMainPush) {
            continue;
        }
        if (isMainPush) {
            triggerCauses.push += 1;
        } else if (run.trigger_action && PR_TRIGGER_ACTIONS.has(run.trigger_action)) {
            triggerCauses[run.trigger_action] += 1;
        } else {
            triggerCauses.pull_request_unknown += 1;
            const matchedPrs = matchesByRunId.get(run.id) ?? [];
            const key = matchedPrs.length > 0 ? `pr:${matchedPrs[0]}` : `branch:${run.repositoryId ?? 'unknown'}:${run.head_branch}`;
            const previousSha = lastShaByPrKey.get(key);
            if (previousSha === undefined) {
                inferredPrRunPatterns.firstSeenInWindow += 1;
            } else if (previousSha !== run.head_sha) {
                inferredPrRunPatterns.newHead += 1;
            } else {
                inferredPrRunPatterns.sameHeadRetrigger += 1;
            }
            lastShaByPrKey.set(key, run.head_sha);
        }
        const isMatchedToMergedPr = isPrRun
            ? (matchesByRunId.get(run.id) ?? []).some((number) => mergedPrNumbers.has(number))
            : mergedShas.has(run.head_sha);
        for (const attempt of attempts) {
            if (attempt.number > 1) {
                triggerCauses.rerun += 1;
            }
            const isFinalAttempt = attempt.number === (run.run_attempt ?? 1);
            const attemptFailedOrCancelled =
                attempt.jobs.some(
                    (job) => job.conclusion === 'failure' || job.conclusion === 'cancelled' || job.conclusion === 'timed_out',
                ) ||
                (isFinalAttempt && (run.conclusion === 'failure' || run.conclusion === 'cancelled'));
            for (const job of attempt.jobs) {
                if (seenRunnerJobIds.has(job.id)) {
                    continue;
                }
                seenRunnerJobIds.add(job.id);
                if (job.conclusion === 'skipped') {
                    continue;
                }
                if (!job.conclusion && !job.completed_at) {
                    continue;
                }
                const completedMs = job.completed_at ? Date.parse(job.completed_at) : Number.NaN;
                if (Number.isFinite(completedMs) && completedMs > to) {
                    continue;
                }
                if (!job.started_at) {
                    // A job cancelled before starting consumed no runner time;
                    // a verdict-bearing job without started_at is a timestamp gap.
                    if (job.conclusion === 'success' || job.conclusion === 'failure' || job.conclusion === 'timed_out') {
                        missingTimestampJobCount += 1;
                    }
                    continue;
                }
                const work = elapsedMinutes(job.started_at, job.completed_at);
                if (work === null) {
                    missingTimestampJobCount += 1;
                    continue;
                }
                if (isPrRun) {
                    prRunnerMinutes += work;
                } else {
                    mainRunnerMinutes += work;
                }
                if (
                    attemptFailedOrCancelled ||
                    job.conclusion === 'failure' ||
                    job.conclusion === 'cancelled' ||
                    job.conclusion === 'timed_out'
                ) {
                    failedOrCancelledRunnerMinutes += work;
                }
                if (!isMatchedToMergedPr) {
                    unmatchedRunnerMinutes += work;
                }
            }
        }
    }
    const totalRunnerMinutes = prRunnerMinutes + mainRunnerMinutes;

    return {
        matrixRunsPerPr: merged.length ? readyAttempts / merged.length : null,
        runnerMinutesPerLandedPr: merged.length ? totalRunnerMinutes / merged.length : null,
        prOpenToMergeMedianMin: landingMedian(landingTimes),
        prOpenToMergeP90Min: nearestRank(landingTimes, 0.9),
        readyMatrixVerdictMedianMin: landingMedian(verdictTimes),
        readyMatrixVerdictP90Min: nearestRank(verdictTimes, 0.9),
        sameShaFlips: findSameShaFlips(chronological, to),
        consecutiveHeadSameJobFailures: [...byPr].flatMap(([prNumber, entries]) =>
            consecutiveHeadFailures(entries, to).map((streak) => ({ prNumber, ...streak })),
        ),
        queuedJobMinutesShare: jobMinutes ? queued / jobMinutes : null,
        mainReuseShare: mainRuns.length ? reused / mainRuns.length : null,
        triggerCauses,
        inferredPrRunPatterns,
        samples: {
            mergedPrs: merged.length,
            readyAttempts,
            readyVerdicts: verdictTimes.length,
            queuedJobMinutes: queued,
            totalJobMinutes: jobMinutes,
            totalRunnerMinutes,
            prRunnerMinutes,
            mainRunnerMinutes,
            failedOrCancelledRunnerMinutes,
            unmatchedRunnerMinutes,
            missingTimestampJobCount,
            greenMainMergeRuns: mainRuns.length,
            reusedMainMergeRuns: reused,
            runs: chronological.length,
            attempts: chronological.reduce((count, entry) => count + entry.attempts.length, 0),
        },
    };
}

/** @typedef {ReturnType<typeof summarizeLanding>} ILandingMetrics */

/** @param {ILandingMetrics} metrics */
export function evaluateLandingTargets(metrics) {
    /** @type {{metric: string, value: number | null, limit: number, standingLimit?: number, operator: '≤' | '<' | '=' | '≥', suffix: string}[]} */
    const measurements = [
        { metric: 'matrixRunsPerPr', value: metrics.matrixRunsPerPr, limit: 1.2, operator: '≤', suffix: '' },
        {
            metric: 'runnerMinutesPerLandedPr',
            value: metrics.runnerMinutesPerLandedPr,
            limit: 200,
            standingLimit: 150,
            operator: '≤',
            suffix: 'm',
        },
        { metric: 'prOpenToMergeMedianMin', value: metrics.prOpenToMergeMedianMin, limit: 25, operator: '≤', suffix: 'm' },
        { metric: 'prOpenToMergeP90Min', value: metrics.prOpenToMergeP90Min, limit: 35, operator: '≤', suffix: 'm' },
        { metric: 'readyMatrixVerdictMedianMin', value: metrics.readyMatrixVerdictMedianMin, limit: 12, operator: '≤', suffix: 'm' },
        { metric: 'readyMatrixVerdictP90Min', value: metrics.readyMatrixVerdictP90Min, limit: 16, operator: '≤', suffix: 'm' },
        { metric: 'sameShaFlips', value: metrics.sameShaFlips.length, limit: 0, operator: '=', suffix: '' },
        { metric: 'queuedJobMinutesShare', value: metrics.queuedJobMinutesShare, limit: 0.05, operator: '<', suffix: '%' },
        { metric: 'mainReuseShare', value: metrics.mainReuseShare, limit: 0.75, operator: '≥', suffix: '%' },
    ];
    const targets = measurements.map(({ metric, value, operator, limit, standingLimit, suffix }) => {
        const meets =
            value === null
                ? null
                : {
                      '≤': value <= limit,
                      '<': value < limit,
                      '=': value === limit,
                      '≥': value >= limit,
                  }[operator];
        const scale = suffix === '%' ? 100 : 1;
        return {
            metric,
            value,
            meets,
            actual: value === null ? 'n/a' : `${Number((value * scale).toFixed(2))}${suffix}`,
            target:
                standingLimit === undefined
                    ? `${operator} ${limit * scale}${suffix}`
                    : `${operator} ${limit * scale}${suffix} (standing ${operator} ${standingLimit * scale}${suffix})`,
        };
    });
    return {
        targets,
        breaches: targets.filter(({ meets }) => meets === false),
        allGreen: targets.every(({ meets }) => meets === true),
    };
}

const JQ_LANDING_PRS =
    'map({number, created_at, closed_at, updated_at, merged_at, merge_commit_sha, base: .base.ref, head: .head.sha, headBranch: .head.ref, repositoryId: .head.repo.id})';
const JQ_JOB_FIELDS = '{id, name, conclusion, created_at, started_at, completed_at, steps: [.steps[] | {name, conclusion}]}';
const JQ_ATTEMPT_JOBS = `.jobs[] | ${JQ_JOB_FIELDS}`;
const JQ_NON_LANDING_RUNS = '.workflow_runs[] | {id, run_attempt, status, conclusion, created_at, run_started_at, updated_at}';
const JQ_LANDING_RUNS =
    '.workflow_runs[] | {id, run_number, run_attempt, run_started_at, head_sha, head_branch, event, status, conclusion, created_at, html_url, repositoryId: .head_repository.id, pullNumbers: [.pull_requests[].number]}';

/** @param {IGhRunner} runGh @param {string} endpoint @param {string} jq */
async function landingApi(runGh, endpoint, jq) {
    const output = await runGh(['api', '--paginate', '-H', 'Accept: application/vnd.github+json', endpoint, '--jq', jq]);
    return output
        .split('\n')
        .filter(Boolean)
        .map((line) => JSON.parse(line));
}

/** @param {IGhRunner} runGh @param {number} from @returns {Promise<ILandingPr[]>} */
async function listLandingPrs(runGh, from) {
    /** @type {ILandingPr[]} */
    const prs = [];
    for (let page = 1; ; page += 1) {
        const batch = await runGh([
            'api',
            '-H',
            'Accept: application/vnd.github+json',
            `repos/{owner}/{repo}/pulls?state=all&sort=updated&direction=desc&per_page=100&page=${page}`,
            '--jq',
            JQ_LANDING_PRS,
        ]);
        const rows = /** @type {ILandingPr[]} */ (JSON.parse(batch));
        prs.push(...rows.filter((pr) => Date.parse(pr.updated_at) >= from));
        if (rows.length < 100 || Date.parse(rows.at(-1)?.updated_at ?? '') < from) {
            return prs;
        }
    }
}

/** @template T,U @param {T[]} entries @param {(entry: T) => Promise<U>} read */
async function readLandingBatch(entries, read) {
    const results = [];
    let next = 0;
    await Promise.all(
        Array.from({ length: Math.min(entries.length, LANDING_API_CONCURRENCY) }, async () => {
            while (next < entries.length) {
                const index = next++;
                try {
                    results[index] = await read(entries[index]);
                } catch (error) {
                    next = entries.length;
                    throw error;
                }
            }
        }),
    );
    return results;
}

/** @param {IGhRunner} runGh @param {number} runId @param {number} attempt @returns {Promise<IJob[]>} */
async function listAttemptJobs(runGh, runId, attempt) {
    const root = `repos/{owner}/{repo}/actions/runs/${runId}`;
    try {
        return await landingApi(runGh, `${root}/attempts/${attempt}/jobs?per_page=100`, JQ_ATTEMPT_JOBS);
    } catch (error) {
        // GitHub can return a persistent 502 on the attempt endpoint while
        // the unfiltered job history still contains that exact attempt.
        if (!SERVER_FAILURE.test(describeGhFailure(error))) {
            throw error;
        }
        const jobs = await landingApi(
            runGh,
            `${root}/jobs?filter=all&per_page=100`,
            `.jobs[] | select(.run_attempt == ${attempt}) | ${JQ_JOB_FIELDS}`,
        );
        if (jobs.length === 0) {
            throw error;
        }
        return jobs;
    }
}

const NON_LANDING_RUN_SAMPLE_CAP = 15;

/** @param {IGhRunner} runGh @param {ILandingScope} scope @returns {Promise<INonLandingWorkflowSummary[]>} */
export async function collectNonLandingWorkflows(runGh, scope) {
    const range = `${new Date(scope.from).toISOString()}..${new Date(scope.to).toISOString()}`;
    return Promise.all(
        NON_LANDING_WORKFLOWS.map(async (workflow) => {
            try {
                const output = await runGh([
                    'api',
                    '-H',
                    'Accept: application/vnd.github+json',
                    `repos/{owner}/{repo}/actions/workflows/${encodeURIComponent(workflow)}/runs?per_page=100&created=${range}`,
                    '--jq',
                    JQ_NON_LANDING_RUNS,
                ]);
                const runs = output
                    .split('\n')
                    .filter(Boolean)
                    .map((line) => JSON.parse(line));
                const sampled = runs.slice(0, NON_LANDING_RUN_SAMPLE_CAP);
                /** @type {Set<number>} */
                const seenJobIds = new Set();
                let runnerMinutes = 0;
                await readLandingBatch(sampled, async (run) => {
                    for (let attempt = 1; attempt <= (run.run_attempt ?? 1); attempt += 1) {
                        const jobs = await listAttemptJobs(runGh, run.id, attempt);
                        for (const job of jobs) {
                            if (seenJobIds.has(job.id) || job.conclusion === 'skipped' || !job.started_at) {
                                continue;
                            }
                            if (!job.conclusion && !job.completed_at) {
                                continue;
                            }
                            const completedMs = job.completed_at ? Date.parse(job.completed_at) : Number.NaN;
                            if (Number.isFinite(completedMs) && completedMs > scope.to) {
                                continue;
                            }
                            seenJobIds.add(job.id);
                            const minutes = elapsedMinutes(job.started_at, job.completed_at);
                            if (minutes !== null) {
                                runnerMinutes += minutes;
                            }
                        }
                    }
                });
                return {
                    workflow,
                    runs: runs.length,
                    sampledRuns: sampled.length,
                    runnerMinutes,
                    unavailable: false,
                };
            } catch {
                return { workflow, runs: 0, sampledRuns: 0, runnerMinutes: 0, unavailable: true };
            }
        }),
    );
}

const ACTIONS_RUN_QUERY_LIMIT = 1_000;

/**
 * Filtered workflow queries return at most 1,000 runs. A window that reaches
 * the limit may be truncated, so it is split in half until each part is whole.
 *
 * @param {IGhRunner} runGh @param {string} workflow @param {string} event @param {number} from @param {number} to
 * @returns {Promise<ILandingRun[]>}
 */
async function listLandingRuns(runGh, workflow, event, from, to) {
    const range = `${new Date(from).toISOString()}..${new Date(to).toISOString()}`;
    const runs = /** @type {ILandingRun[]} */ (
        await landingApi(
            runGh,
            `repos/{owner}/{repo}/actions/workflows/${encodeURIComponent(workflow)}/runs?event=${event}&per_page=100&created=${range}`,
            JQ_LANDING_RUNS,
        )
    );
    if (runs.length < ACTIONS_RUN_QUERY_LIMIT) {
        return runs;
    }
    // Run timestamps have whole seconds, so a shorter window cannot be split.
    const middle = Math.floor((from + to) / 2_000) * 1_000;
    if (middle <= from || middle >= to) {
        throw new Error(`ci-health: ${event} reached the Actions API's 1,000-run limit within ${range}.`);
    }
    // One half at a time, so a window that cannot be split fails after a few queries.
    const later = await listLandingRuns(runGh, workflow, event, middle, to);
    const earlier = await listLandingRuns(runGh, workflow, event, from, middle);
    // Both halves include the middle second.
    return [...new Map([...later, ...earlier].map((run) => [run.id, run])).values()];
}

/** @param {IGhRunner} runGh @param {ILandingScope} scope */
export async function collectLanding(runGh, scope) {
    const [runLists, prs, nonLandingWorkflows] = await Promise.all([
        Promise.all(['pull_request', 'push'].map((event) => listLandingRuns(runGh, scope.workflow, event, scope.from, scope.to))),
        listLandingPrs(runGh, scope.from),
        collectNonLandingWorkflows(runGh, scope),
    ]);
    const inspected = await readLandingBatch(runLists.flat(), async (run) => {
        const attempts = [];
        for (let number = 1; number <= (run.run_attempt ?? 1); number += 1) {
            attempts.push({ number, jobs: await listAttemptJobs(runGh, run.id, number) });
        }
        return { run, attempts };
    });
    const metrics = summarizeLanding(inspected, prs, scope);
    const jobsById = new Map(inspected.flatMap(({ attempts }) => attempts.flatMap(({ jobs }) => jobs.map((job) => [job.id, job]))));
    const flipFindings = await readLandingBatch(metrics.sameShaFlips, async (flip) => {
        const evidence = [];
        for (const entry of flip.attempts.filter(({ conclusion }) => conclusion === 'failure')) {
            const failedSteps =
                jobsById
                    .get(entry.jobId)
                    ?.steps?.filter((step) => step.conclusion === 'failure')
                    .map(({ name }) => name) ?? [];
            let log = '';
            try {
                log = await runGh(['api', `repos/{owner}/{repo}/actions/jobs/${entry.jobId}/logs`]);
            } catch {
                // A retained job verdict can outlive its logs.
            }
            const tests = failedTests(log);
            evidence.push({ jobId: entry.jobId, tests, failedSteps, logAvailable: log.length > 0 });
        }
        return { ...flip, evidence };
    });
    return { scope, metrics, ...evaluateLandingTargets(metrics), flipFindings, nonLandingWorkflows };
}

/** @typedef {Awaited<ReturnType<typeof collectLanding>>} ILandingReport */

/** @param {string} value */
function markdownCode(value) {
    const delimiter = '`'.repeat(1 + Math.max(0, ...(value.match(/`+/gu) ?? []).map((ticks) => ticks.length)));
    return `${delimiter} ${value} ${delimiter}`;
}

/** @param {ILandingReport} report */
export function formatLandingReport({ scope, metrics, targets, breaches, allGreen, flipFindings, nonLandingWorkflows = [] }) {
    const { samples, triggerCauses, inferredPrRunPatterns } = metrics;
    const triggerSummary =
        Object.entries(triggerCauses)
            .filter(([, count]) => count > 0)
            .map(([cause, count]) => `${cause} ${count}`)
            .join(', ') || 'none';
    const inferredParts = inferredPrRunPatterns
        ? Object.entries(inferredPrRunPatterns)
              .filter(([, count]) => count > 0)
              .map(([pattern, count]) => `${pattern} ${count}`)
        : [];
    const inferredLine = inferredParts.length > 0 ? [`Inferred PR SHA patterns (action unavailable): ${inferredParts.join(', ')}.`] : [];
    const nonLandingLine = nonLandingWorkflows.length
        ? [
              `Non-landing workflows (outside PR denominator): ${nonLandingWorkflows
                  .map(({ workflow, runs, sampledRuns, runnerMinutes, unavailable }) => {
                      if (unavailable) {
                          return `${workflow} unavailable`;
                      }
                      const sampleLabel = sampledRuns !== undefined && sampledRuns < runs ? `${sampledRuns}/${runs} runs` : `${runs} runs`;
                      return `${workflow} ${runnerMinutes.toFixed(1)}m (${sampleLabel})`;
                  })
                  .join(', ')}.`,
          ]
        : [];
    return [
        `## CI landing telemetry for ${scope.workflow}`,
        '',
        `${new Date(scope.from).toISOString()} to ${new Date(scope.to).toISOString()} (UTC)`,
        '',
        `${samples.runs} workflow runs, ${samples.attempts} attempts, ${samples.mergedPrs} PRs merged into ${scope.branch}.`,
        `${samples.readyAttempts} ready attempts in the window, ${samples.readyVerdicts} successful final-head verdicts, ${samples.reusedMainMergeRuns}/${samples.greenMainMergeRuns} green merge runs reused PR proof.`,
        `${samples.queuedJobMinutes.toFixed(1)} of ${samples.totalJobMinutes.toFixed(1)} measured job-minutes were queued.`,
        `Runner-minutes: ${samples.totalRunnerMinutes.toFixed(1)}m total (pr ${samples.prRunnerMinutes.toFixed(1)}m, main ${samples.mainRunnerMinutes.toFixed(1)}m, failed/cancelled ${samples.failedOrCancelledRunnerMinutes.toFixed(1)}m, unmatched ${samples.unmatchedRunnerMinutes.toFixed(1)}m, missing timestamps ${samples.missingTimestampJobCount} jobs).`,
        `Trigger causes: ${triggerSummary}.`,
        ...inferredLine,
        ...nonLandingLine,
        '',
        '| Metric | Observed | Target | Result |',
        '| --- | ---: | ---: | --- |',
        ...targets.map(
            ({ metric, actual, target, meets }) =>
                `| ${metric} | ${actual} | ${target} | ${meets === null ? 'No sample' : meets ? 'Met' : 'Breached'} |`,
        ),
        '',
        '### Actionable findings',
        '',
        ...(breaches.length
            ? breaches.map(({ metric, actual, target }) => `- ${metric} was ${actual} (target ${target}).`)
            : [allGreen ? 'All evaluated limits met.' : 'No measured target breached. Some targets have no sample.']),
        ...flipFindings.flatMap(({ jobName, sha, attempts, evidence }) => [
            `- ${markdownCode(jobName)} flipped on ${markdownCode(sha)}. ${attempts.map(({ attempt, conclusion, url }) => `[${conclusion} on attempt ${attempt}](${url})`).join(', ')}.`,
            ...evidence.flatMap(({ tests, failedSteps, logAvailable }) =>
                tests.length
                    ? tests.map(({ file, title }) => `  - ${markdownCode(file)} › ${markdownCode(title)}`)
                    : [
                          `  - ${failedSteps.length ? `Failed step: ${failedSteps.map(markdownCode).join(', ')}. ` : ''}${logAvailable ? 'No test identity in the job log.' : 'Job log unavailable.'}`,
                      ],
            ),
        ]),
        '',
        '### Consecutive-head job failures',
        '',
        ...(metrics.consecutiveHeadSameJobFailures.length
            ? metrics.consecutiveHeadSameJobFailures.map(
                  ({ prNumber, jobName, heads }) =>
                      `- PR #${prNumber}, ${markdownCode(jobName)}, heads ${heads.map((sha) => markdownCode(sha.slice(0, 12))).join(' → ')}.`,
              )
            : ['None.']),
    ].join('\n');
}

const REGRESSION_LABEL = 'ci-regression';
const REGRESSION_TITLE = 'CI landing targets regressed';

/** @param {IGhRunner} runGh @param {ILandingReport} report @param {{dryRun?: boolean}} [options] */
export async function syncLandingIssue(runGh, report, { dryRun = false } = {}) {
    const issues = /** @type {{number: number, title: string, body: string}[]} */ (
        JSON.parse(await runGh(['issue', 'list', '--label', REGRESSION_LABEL, '--state', 'open', '--json', 'number,title,body']))
    );
    const issue = issues.sort((left, right) => left.number - right.number)[0];
    const body = formatLandingReport(report);
    /** @type {'create' | 'update' | 'close' | 'noop'} */
    let action = 'noop';
    if (report.breaches.length > 0 || report.flipFindings.length > 0) {
        action = issue ? (issue.body === body ? 'noop' : 'update') : 'create';
    } else if (issue && report.allGreen) {
        action = 'close';
    }
    if (!dryRun) {
        if (action === 'create') {
            const labels = /** @type {{name: string}[]} */ (
                JSON.parse(await runGh(['label', 'list', '--search', REGRESSION_LABEL, '--json', 'name']))
            );
            if (!labels.some(({ name }) => name === REGRESSION_LABEL)) {
                await runGh([
                    'label',
                    'create',
                    REGRESSION_LABEL,
                    '--color',
                    'B60205',
                    '--description',
                    'CI landing telemetry regressions',
                ]);
            }
            await runGh(['issue', 'create', '--title', REGRESSION_TITLE, '--label', REGRESSION_LABEL, '--body', body]);
        } else if (action === 'update') {
            await runGh(['issue', 'edit', String(issue.number), '--body', body]);
        } else if (action === 'close') {
            await runGh(['issue', 'close', String(issue.number), '--comment', body]);
        }
    }
    return { action, issueNumber: issue?.number ?? null, body };
}

/** @param {string | null} linkHeader @returns {string | null} */
function parseNextLink(linkHeader) {
    if (!linkHeader) {
        return null;
    }
    for (const part of linkHeader.split(',')) {
        const match = /<([^>]+)>\s*;\s*rel="next"/u.exec(part);
        if (match) {
            return match[1];
        }
    }
    return null;
}

/** @param {Record<string, any>} job */
function projectLandingJob(job) {
    return {
        id: job.id,
        name: job.name,
        conclusion: job.conclusion ?? null,
        created_at: job.created_at ?? null,
        started_at: job.started_at ?? null,
        completed_at: job.completed_at ?? null,
        steps: Array.isArray(job.steps) ? job.steps.map((step) => ({ name: step.name, conclusion: step.conclusion ?? null })) : [],
    };
}

/**
 * Projects GitHub REST payloads in-process for the exact `--jq` shapes used by
 * landing telemetry so `ci-health --landing` never spawns 750+ `gh api`
 * subprocesses.
 *
 * @param {string} jq
 * @param {unknown[]} pages
 * @returns {string | null}
 */
function projectGithubApiPayload(jq, pages) {
    if (jq === JQ_LANDING_PRS) {
        const rows = pages.flatMap((page) => (Array.isArray(page) ? page : []));
        return JSON.stringify(
            rows.map((pr) => ({
                number: pr.number,
                created_at: pr.created_at,
                closed_at: pr.closed_at ?? null,
                updated_at: pr.updated_at,
                merged_at: pr.merged_at ?? null,
                merge_commit_sha: pr.merge_commit_sha ?? null,
                base: pr.base?.ref ?? null,
                head: pr.head?.sha ?? null,
                headBranch: pr.head?.ref ?? null,
                repositoryId: pr.head?.repo?.id ?? null,
            })),
        );
    }
    if (jq === JQ_ATTEMPT_JOBS) {
        return pages
            .flatMap((page) => {
                if (!page || typeof page !== 'object' || !Array.isArray(page.jobs)) {
                    throw new Error('Unexpected GitHub API jobs response: missing jobs array.');
                }
                return page.jobs;
            })
            .map((job) => JSON.stringify(projectLandingJob(job)))
            .join('\n');
    }
    const selectAttemptMatch = /^\.jobs\[\] \| select\(\.run_attempt == (\d+)\) \| (.+)$/u.exec(jq);
    if (selectAttemptMatch && selectAttemptMatch[2] === JQ_JOB_FIELDS) {
        const expectedAttempt = Number(selectAttemptMatch[1]);
        return pages
            .flatMap((page) => {
                if (!page || typeof page !== 'object' || !Array.isArray(page.jobs)) {
                    throw new Error('Unexpected GitHub API jobs response: missing jobs array.');
                }
                return page.jobs;
            })
            .filter((job) => job.run_attempt === expectedAttempt)
            .map((job) => JSON.stringify(projectLandingJob(job)))
            .join('\n');
    }
    if (jq === JQ_NON_LANDING_RUNS) {
        return pages
            .flatMap((page) => {
                if (!page || typeof page !== 'object' || !Array.isArray(page.workflow_runs)) {
                    throw new Error('Unexpected GitHub API runs response: missing workflow_runs array.');
                }
                return page.workflow_runs;
            })
            .map((run) =>
                JSON.stringify({
                    id: run.id,
                    run_attempt: run.run_attempt,
                    status: run.status,
                    conclusion: run.conclusion ?? null,
                    created_at: run.created_at,
                    run_started_at: run.run_started_at,
                    updated_at: run.updated_at,
                }),
            )
            .join('\n');
    }
    if (jq === JQ_LANDING_RUNS) {
        return pages
            .flatMap((page) => {
                if (!page || typeof page !== 'object' || !Array.isArray(page.workflow_runs)) {
                    throw new Error('Unexpected GitHub API runs response: missing workflow_runs array.');
                }
                return page.workflow_runs;
            })
            .map((run) =>
                JSON.stringify({
                    id: run.id,
                    run_number: run.run_number,
                    run_attempt: run.run_attempt,
                    run_started_at: run.run_started_at,
                    head_sha: run.head_sha,
                    head_branch: run.head_branch,
                    event: run.event,
                    status: run.status,
                    conclusion: run.conclusion ?? null,
                    created_at: run.created_at,
                    html_url: run.html_url,
                    repositoryId: run.head_repository?.id ?? null,
                    pullNumbers: Array.isArray(run.pull_requests) ? run.pull_requests.map((pr) => pr.number) : [],
                }),
            )
            .join('\n');
    }
    return null;
}

/** @param {string[]} args */
function parseGhApiArgs(args) {
    let paginate = false;
    /** @type {string | null} */
    let jq = null;
    /** @type {string | null} */
    let endpoint = null;
    /** @type {Record<string, string>} */
    const headers = {};
    for (let index = 1; index < args.length; index += 1) {
        const arg = args[index];
        if (arg === '--paginate') {
            paginate = true;
        } else if (arg === '--jq' && index + 1 < args.length) {
            jq = args[++index];
        } else if ((arg === '-H' || arg === '--header') && index + 1 < args.length) {
            const raw = args[++index];
            const colon = raw.indexOf(':');
            if (colon > 0) {
                headers[raw.slice(0, colon).trim()] = raw.slice(colon + 1).trim();
            }
        } else if (arg.startsWith('-')) {
            return null;
        } else if (endpoint === null) {
            endpoint = arg;
        } else {
            return null;
        }
    }
    if (!endpoint) {
        return null;
    }
    return { paginate, jq, endpoint, headers };
}

/**
 * Builds an `IGhRunner` that serves GitHub REST `api` calls via native Node
 * `fetch()` with HTTP keep-alive and falls back to `fallbackGh` for non-API
 * commands (`issue`, `label`) or unrecognized flags/`--jq` filters.
 *
 * @param {{token: string, repo: string, apiBaseUrl?: string, fetchImpl?: typeof globalThis.fetch, retryDelayMs?: number, fallbackGh?: IGhRunner | null}} config
 * @returns {IGhRunner}
 */
export function createNativeGithubApiRunner({
    token,
    repo,
    apiBaseUrl,
    fetchImpl = globalThis.fetch,
    retryDelayMs = 1_500,
    requestTimeoutMs = 30_000,
    fallbackGh = null,
}) {
    const repoParts = repo.split('/').filter(Boolean);
    let host = 'github.com';
    let owner = '';
    let repoName = '';
    if (repoParts.length === 2) {
        [owner, repoName] = repoParts;
    } else if (repoParts.length === 3) {
        [host, owner, repoName] = repoParts;
    }
    if (!owner || !repoName) {
        throw new Error(`Invalid repository slug "${repo}" (expected [host/]owner/repo).`);
    }
    const resolvedBaseUrl = apiBaseUrl ?? (host === 'github.com' ? 'https://api.github.com' : `https://${host}/api/v3`);
    const normalizedBaseUrl = resolvedBaseUrl.replace(/\/+$/u, '');
    const apiOrigin = new URL(normalizedBaseUrl).origin;

    /** @param {string} url @param {Record<string, string>} headers @param {string} request */
    async function fetchPageWithRetries(url, headers, request) {
        for (let attempt = 1; ; attempt += 1) {
            const controller = new AbortController();
            const timer = setTimeout(() => {
                controller.abort(new Error(`GitHub API request timed out after ${requestTimeoutMs}ms`));
            }, requestTimeoutMs);
            timer.unref?.();
            try {
                let currentUrl = url;
                /** @type {Response | null} */
                let response = null;
                for (let redirectHop = 0; redirectHop < 5; redirectHop += 1) {
                    const currentOrigin = new URL(currentUrl).origin;
                    const requestHeaders =
                        currentOrigin === apiOrigin
                            ? {
                                  Accept: 'application/vnd.github+json',
                                  Authorization: `Bearer ${token}`,
                                  'X-GitHub-Api-Version': '2022-11-28',
                                  'User-Agent': 'evb-viewer-ci-health',
                                  ...headers,
                              }
                            : { 'User-Agent': 'evb-viewer-ci-health' };
                    response = await fetchImpl(currentUrl, {
                        headers: requestHeaders,
                        redirect: 'follow',
                        signal: controller.signal,
                    });
                    if (response.status >= 300 && response.status < 400) {
                        const location = response.headers.get('location');
                        if (!location) {
                            break;
                        }
                        currentUrl = new URL(location, currentUrl).toString();
                        continue;
                    }
                    break;
                }
                if (!response || !response.ok) {
                    const status = response?.status ?? 0;
                    const detail = response ? (await response.text()).trim().split('\n')[0] : 'no response';
                    throw new Error(`HTTP ${status}${detail ? ` (${detail})` : ''}`);
                }
                return {
                    body: await response.text(),
                    nextUrl: parseNextLink(response.headers.get('link')),
                };
            } catch (error) {
                const message = describeGhFailure(error);
                const hasAttemptFallback = request.includes('/attempts/') && SERVER_FAILURE.test(message);
                if (hasAttemptFallback || attempt >= NETWORK_ATTEMPTS || !NETWORK_FAILURE.test(message)) {
                    throw new Error(`${request}: ${message}`, { cause: error });
                }
                if (retryDelayMs > 0) {
                    await delay(retryDelayMs * attempt);
                }
            } finally {
                clearTimeout(timer);
            }
        }
    }

    return async (args) => {
        if (args[0] !== 'api') {
            if (fallbackGh) {
                return fallbackGh(args);
            }
            throw new Error(`Native GitHub API runner cannot execute non-API command: gh ${args.join(' ')}`);
        }
        const parsed = parseGhApiArgs(args);
        if (!parsed) {
            if (fallbackGh) {
                return fallbackGh(args);
            }
            throw new Error(`Unsupported gh api arguments: ${args.join(' ')}`);
        }
        if (parsed.jq !== null && projectGithubApiPayload(parsed.jq, []) === null) {
            if (fallbackGh) {
                return fallbackGh(args);
            }
            throw new Error(`Unsupported --jq projection: ${parsed.jq}`);
        }
        const request = parsed.endpoint;
        const resolvedEndpoint = parsed.endpoint
            .replaceAll('{owner}', encodeURIComponent(owner))
            .replaceAll('{repo}', encodeURIComponent(repoName))
            .replace(/^\/+/u, '');
        /** @type {string | null} */
        let nextUrl = `${normalizedBaseUrl}/${resolvedEndpoint}`;
        /** @type {string[]} */
        const rawPages = [];
        while (nextUrl) {
            const page = await fetchPageWithRetries(nextUrl, parsed.headers, request);
            rawPages.push(page.body);
            if (!parsed.paginate || !page.nextUrl) {
                break;
            }
            if (new URL(page.nextUrl).origin !== apiOrigin) {
                throw new Error(`${request}: refused cross-origin pagination URL ${page.nextUrl}`);
            }
            nextUrl = page.nextUrl;
        }
        if (parsed.jq === null) {
            return rawPages.join('');
        }
        const jsonPages = rawPages.map((raw) => JSON.parse(raw));
        const projected = projectGithubApiPayload(parsed.jq, jsonPages);
        if (projected === null) {
            throw new Error(`Unsupported --jq projection: ${parsed.jq}`);
        }
        return projected;
    };
}

/** @returns {Promise<{token: string, repo: string} | null>} */
async function resolveGithubApiCredentials() {
    let token = (process.env.GH_TOKEN || process.env.GITHUB_TOKEN || '').trim();
    if (!token) {
        try {
            token = (await execFileAsync('gh', ['auth', 'token'], { encoding: 'utf8' })).stdout.trim();
        } catch {
            return null;
        }
    }
    let repo = (process.env.GH_REPO || process.env.GITHUB_REPOSITORY || '').trim();
    if (!repo) {
        try {
            repo = (
                await execFileAsync('gh', ['repo', 'view', '--json', 'nameWithOwner', '--jq', '.nameWithOwner'], { encoding: 'utf8' })
            ).stdout.trim();
        } catch {
            return null;
        }
    }
    if (!token || !repo.includes('/')) {
        return null;
    }
    return { token, repo };
}

async function reportLanding() {
    const days = Number(options.days);
    const to = Date.now();
    if (!Number.isSafeInteger(days) || days <= 0 || !Number.isFinite(new Date(to - days * 24 * HOUR_MS).getTime())) {
        throw new Error('--days must be a positive integer within the supported date range.');
    }
    /** @type {IGhRunner} */
    const runGhSubprocess = async (args) => {
        const readOnly = args[0] === 'api' || args[1] === 'list';
        const request = args.find((arg) => arg.startsWith('repos/')) ?? args.slice(0, 2).join(' ');
        for (let attempt = 1; ; attempt += 1) {
            try {
                return (await execFileAsync('gh', args, { encoding: 'utf8', maxBuffer: GH_MAX_BUFFER })).stdout;
            } catch (error) {
                const message = describeGhFailure(error);
                // The attempt reader can switch to the exact-attempt fallback
                // as soon as GitHub returns a server error.
                const hasAttemptFallback = request.includes('/attempts/') && SERVER_FAILURE.test(message);
                if (!readOnly || hasAttemptFallback || attempt >= NETWORK_ATTEMPTS || !NETWORK_FAILURE.test(message)) {
                    throw new Error(`${request}: ${message}`, { cause: error });
                }
                await delay(1_500 * attempt);
            }
        }
    };
    const credentials = await resolveGithubApiCredentials();
    const runGh = credentials
        ? createNativeGithubApiRunner({
              token: credentials.token,
              repo: credentials.repo,
              fallbackGh: runGhSubprocess,
          })
        : runGhSubprocess;
    const report = await collectLanding(runGh, {
        from: to - days * 24 * HOUR_MS,
        to,
        branch: options.branch,
        workflow: options.workflow,
    });
    const watchdog =
        options['sync-issue'] || options['dry-run'] ? await syncLandingIssue(runGh, report, { dryRun: options['dry-run'] }) : null;
    if (options.json) {
        process.stdout.write(`${JSON.stringify({ ...report, watchdog }, null, 2)}\n`);
    } else {
        const issue = watchdog?.issueNumber ? ` #${watchdog.issueNumber}` : '';
        const status = watchdog ? `Watchdog${options['dry-run'] ? ' dry-run' : ''}: ${watchdog.action}${issue}\n\n` : '';
        process.stdout.write(`${status}${watchdog?.body ?? formatLandingReport(report)}\n`);
    }
}

function main() {
    if (options.landing) {
        return reportLanding();
    }
    if (options['sync-issue'] || options['dry-run']) {
        throw new Error('--sync-issue and --dry-run require --landing.');
    }
    if (options['verdict-times']) {
        reportVerdictTimes();
        return;
    }
    if (options.attribute || options.sha) {
        reportSha();
        return;
    }
    const days = Number(options.days);
    const limit = Number(options.limit);
    const jobsToInspect = Number(options.jobs);
    const runs = listPushRuns(options.workflow, days, limit);
    const inspected = runs
        .filter((run) => run.status === 'completed' && run.conclusion !== 'cancelled')
        .sort((left, right) => Date.parse(right.created_at) - Date.parse(left.created_at) || right.id - left.id)
        .slice(0, jobsToInspect)
        .map(withJobs);
    const runSummary = summarizeRuns(runs);
    const jobSummary = summarizeJobs(inspected);
    const attribution = loadAttributionEvidence(summarizeAttribution(inspected));
    if (options.json) {
        process.stdout.write(
            `${JSON.stringify(
                {
                    attribution,
                    jobs: jobSummary,
                    runs: runSummary,
                },
                null,
                2,
            )}\n`,
        );
        return;
    }
    process.stdout.write(
        formatReport(
            runSummary,
            jobSummary,
            {
                branch: options.branch,
                days,
                workflow: options.workflow,
            },
            attribution,
        ),
    );
}

// The classification helpers are unit tested against recorded API shapes, so
// importing this module must not reach the network.
if (process.argv[1] && fileURLToPath(import.meta.url) === process.argv[1]) {
    try {
        await main();
    } catch (error) {
        // An agent reads this output to decide what to do next; one line it can
        // act on beats a stack trace through the API wrapper.
        process.stderr.write(
            !options.landing && isNetworkFailure(error)
                ? `ci-health: the GitHub API was unreachable after ${NETWORK_ATTEMPTS} attempts; nothing was read. Run it again.\n`
                : `ci-health: ${describeGhFailure(error)}\n`,
        );
        process.exitCode = 2;
    }
}
