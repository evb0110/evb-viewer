// Waits for the exact-SHA ci.yml run of a release target to reach a
// successful terminal state with a green gates_ok aggregate. ci.yml is the
// one required CI verdict; nothing else gates a release.
//
// Usage: wait-for-exact-sha-ci.mjs [<commit-ish>]
//        The target defaults to HEAD and may be any revision this checkout
//        resolves: HEAD, a short SHA, a branch name, or a full SHA.
//
// Dependency-free on purpose: the release workflow's prepare job runs this
// before any dependency install, from the trusted dispatch-ref checkout.
// Issue #109: the previous inline loop gave CI a fixed 45-minute budget that
// was calibrated to a ~33-minute CI and silently fell behind as blocking
// lanes grew, failing releases seconds before gates_ok completed and
// reporting real late CI failures as timeouts. The budgets here are policy:
// tests/unit/scripts/waitForExactShaCi.test.ts asserts the completion budget
// stays ahead of the blocking CI job timeouts declared in ci.yml.
import { getCliErrorMessage } from '../lib/cli-error.mjs';
import { execFileSync } from 'node:child_process';
import { setTimeout as delay } from 'node:timers/promises';
import { fileURLToPath } from 'node:url';
import path from 'node:path';
import { getCommitParentSha, isVersionOnlyPackageCommit } from './shared.mjs';
import { parsePolicyModeFromSource, selectReleaseGateRequirements } from '../ci/lanes.ts';

/** @typedef {{conclusion?: string | null, event?: string, head_branch?: string, head_repository?: {full_name?: string}, head_sha?: string, html_url?: string, id: number, run_number?: number, status?: string}} IWorkflowRun */
/** @typedef {(command: string, args: string[], options?: import('node:child_process').ExecFileSyncOptions) => string} TCommandRunner */
/** @typedef {{write: (chunk: string) => unknown}} IWritable */
/** @typedef {{stable?: boolean, appearanceTimeoutMs?: number | undefined, completionTimeoutMs?: number | undefined, pollIntervalMs?: number | undefined, nowFn?: (() => number) | undefined, sleepFn?: (milliseconds: number) => Promise<unknown>, runCommand?: TCommandRunner | undefined, stderr?: IWritable | undefined, failOnLookupError?: boolean | undefined}} IWaitOptions */

// A target that is not a version-only release commit must have its own CI
// run; this window covers the API lag between a push and its run listing.
export const EXACT_SHA_CI_APPEARANCE_TIMEOUT_MS = 60_000;
// Must cover the slowest ci.yml job's declared timeout plus runner queueing
// and the gates_ok aggregation tail.
export const EXACT_SHA_CI_COMPLETION_TIMEOUT_MS = 60 * 60_000;
export const EXACT_SHA_CI_POLL_INTERVAL_MS = 30_000;

// Exported for its own contract test: every caller in this module invokes
// the runner as (command, args), so the default adapter must too.
/** @param {string} command @param {string[]} args @param {import('node:child_process').ExecFileSyncOptions} [options] @returns {string} */
export function defaultCommandRunner(command, args, options = {}) {
    const output = execFileSync(command, args, {
        encoding: 'utf8',
        stdio: ['ignore', 'pipe', 'pipe'],
        ...options,
    });

    return output == null ? '' : String(output).trim();
}

// A pull request can have the same SHA and a reduced lane set. Nightly,
// Next and version-only parents always need the push on main.
/** @param {IWorkflowRun | null | undefined} runInfo @returns {runInfo is IWorkflowRun} */
function isMainPushRun(runInfo) {
    return runInfo?.head_branch === 'main' && runInfo.event === 'push';
}

const DESKTOP_FOCUS_TRUE_PATTERN = /^\s*DESKTOP_FOCUS:\s*['"]?true['"]?\s*(?:#.*)?$/mu;

/**
 * Resolves the CI policy mode at `targetSha` from `scripts/ci/lanes.ts`,
 * falling back to `.github/workflows/ci.yml` (`DESKTOP_FOCUS`) for historical
 * commits predating the declarative lane table.
 * @param {string} targetSha
 * @param {TCommandRunner} [runCommand]
 * @returns {'desktop-focus' | 'full'}
 */
export function resolvePolicyModeAtCommit(targetSha, runCommand = defaultCommandRunner) {
    try {
        const lanesSource = runCommand('git', ['show', `${targetSha}:scripts/ci/lanes.ts`]);
        const parsed = parsePolicyModeFromSource(lanesSource);
        if (parsed) {
            return parsed;
        }
    } catch {
        // Fall through to legacy ci.yml env switch on commits before scripts/ci/lanes.ts.
    }
    const workflowYaml = runCommand('git', ['show', `${targetSha}:.github/workflows/ci.yml`]);
    return DESKTOP_FOCUS_TRUE_PATTERN.test(workflowYaml) ? 'desktop-focus' : 'full';
}

/**
 * Reports whether `desktop-focus` mode is active at `targetSha`.
 * @param {string} targetSha
 * @param {TCommandRunner} [runCommand]
 * @returns {boolean}
 */
export function isDesktopFocusEnabledAtCommit(targetSha, runCommand = defaultCommandRunner) {
    return resolvePolicyModeAtCommit(targetSha, runCommand) === 'desktop-focus';
}

const PROTECTED_MAIN = 'refs/remotes/origin/main';

// The workflow runs the candidate's classifier, and finalize runs its verifier.
// Compare both import trees to the policy in the protected checkout.
const DISPATCH_POLICY = [
    '.github',
    'scripts/ci/classify-changed-areas.mjs',
    'scripts/ci/lanes.ts',
    'desktop-shell-inputs.ts',
    'scripts/lib/browser-integration-shards.mjs',
    'scripts/lib/unit-app-shards.mjs',
    'scripts/release/wait-for-exact-sha-ci.mjs',
    'scripts/lib/cli-error.mjs',
    'scripts/release/shared.mjs',
    'scripts/release/command-runner.mjs',
    'scripts/release/releaseTag.mjs',
    'packages/contracts/releaseChannels.mjs',
];

/** @param {string} targetSha @param {TCommandRunner} runCommand */
function requireDispatchPolicy(targetSha, runCommand) {
    const args = [PROTECTED_MAIN, targetSha, '--', ...DISPATCH_POLICY];
    try {
        runCommand('git', ['diff', '--quiet', ...args]);
    } catch (cause) {
        const files = runCommand('git', ['diff', '--name-only', ...args]);
        throw new Error(`Cannot verify dispatched CI against origin/main for ${targetSha}. ${files || getCliErrorMessage(cause)}`, {
            cause,
        });
    }
}

/** @param {string} targetSha @param {TCommandRunner} runCommand @param {boolean} stable @param {boolean} full @returns {IWorkflowRun | null} */
function findLatestCiRun(targetSha, runCommand, stable, full) {
    const branch = stable ? '' : '&branch=main';
    const payload = runCommand('gh', [
        'api',
        '-H',
        'Accept: application/vnd.github+json',
        `repos/{owner}/{repo}/actions/workflows/ci.yml/runs?head_sha=${targetSha}${branch}&per_page=20`,
    ]);
    const workflowRuns = JSON.parse(payload)?.workflow_runs;
    if (!Array.isArray(workflowRuns)) {
        throw new Error('Unexpected GitHub API response while looking up exact-SHA CI runs');
    }
    return (
        workflowRuns
            .filter((runInfo) => {
                if (runInfo?.head_sha !== targetSha) {
                    return false;
                }
                // Only writers can dispatch, and the classifier always runs the complete set.
                if (stable && runInfo.event === 'workflow_dispatch') {
                    return Boolean(process.env.GITHUB_REPOSITORY) && runInfo.head_repository?.full_name === process.env.GITHUB_REPOSITORY;
                }
                return full
                    ? runInfo.head_branch === 'main' && (runInfo.event === 'schedule' || runInfo.event === 'workflow_dispatch')
                    : isMainPushRun(runInfo);
            })
            .sort((left, right) => (left.run_number ?? 0) - (right.run_number ?? 0))
            .at(-1) ?? null
    );
}

/** @param {string} targetSha @param {TCommandRunner} [runCommand] @returns {IWorkflowRun | null} */
export function findLatestFullCiRun(targetSha, runCommand = defaultCommandRunner) {
    return findLatestCiRun(targetSha, runCommand, process.env.EVB_RELEASE_CHANNEL === 'stable', true);
}

/**
 * Guards Stable and Android releases while `DESKTOP_FOCUS`
 * is active in `ci.yml`: requires a completed green exact-SHA full `ci.yml`
 * run (`workflow_dispatch` or `schedule`) with a green `gates_ok` aggregate so
 * Stable and Android never ship without Android, web/WASM and desktop
 * verification. Returns `{ required: false, run: null }` once `DESKTOP_FOCUS`
 * is flipped back to `'false'`.
 * @param {string} targetSha
 * @param {TCommandRunner} [runCommand]
 * @returns {{required: boolean, run: IWorkflowRun | null}}
 */
export function requireFullCiForDesktopFocus(targetSha, runCommand = defaultCommandRunner) {
    const stable = process.env.EVB_RELEASE_CHANNEL === 'stable';
    const mode =
        stable && isDesktopFocusEnabledAtCommit(PROTECTED_MAIN, runCommand)
            ? 'desktop-focus'
            : resolvePolicyModeAtCommit(targetSha, runCommand);
    const requirements = selectReleaseGateRequirements('stable', mode);
    if (!requirements.requireFullCi) {
        return { required: false, run: null };
    }
    const fullRun = findLatestFullCiRun(targetSha, runCommand);
    if (!fullRun || fullRun.status !== 'completed' || fullRun.conclusion !== 'success') {
        throw new Error(
            `CI policy mode '${mode}' in scripts/ci/lanes.ts at ${targetSha} defers ` +
                `${requirements.deferredLanes.length} cross-product lane(s) off per-push. ` +
                'Stable and Android releases require a completed green full ci.yml run ' +
                `(workflow_dispatch or schedule) on exact SHA ${targetSha} or flipping CI_POLICY_MODE to 'full'. ` +
                'Dispatch one with: gh workflow run ci.yml --ref main',
        );
    }
    if (stable && fullRun.event === 'workflow_dispatch') {
        requireDispatchPolicy(targetSha, runCommand);
    }
    const gatesConclusion = readGatesOkConclusion(fullRun.id, runCommand);
    if (gatesConclusion !== 'success') {
        throw new Error(
            `Full ci.yml ${describeRun(fullRun)} for ${targetSha} did not contain a successful gates_ok ` +
                `aggregate (saw '${gatesConclusion ?? 'no gates_ok job'}').`,
        );
    }
    return { required: true, run: fullRun };
}

/** @param {string} targetSha @param {TCommandRunner} [runCommand] @param {boolean} [stable] @returns {IWorkflowRun | null} */
export function findLatestMatchingRun(targetSha, runCommand = defaultCommandRunner, stable = false) {
    return findLatestCiRun(targetSha, runCommand, stable, false);
}

/**
 * Recent ci.yml push runs on main, newest first.
 */
/** @param {TCommandRunner} [runCommand] @param {number} [limit] @returns {IWorkflowRun[]} */
export function listMainPushRuns(runCommand = defaultCommandRunner, limit = 30) {
    const payload = runCommand('gh', [
        'api',
        '-H',
        'Accept: application/vnd.github+json',
        `repos/{owner}/{repo}/actions/workflows/ci.yml/runs?branch=main&event=push&per_page=${limit}`,
    ]);
    const workflowRuns = JSON.parse(payload)?.workflow_runs;
    if (!Array.isArray(workflowRuns)) {
        throw new Error('Unexpected GitHub API response while listing main push runs');
    }
    return workflowRuns.filter((runInfo) => isMainPushRun(runInfo)).sort((left, right) => (right.run_number ?? 0) - (left.run_number ?? 0));
}

/**
 * Successful ci.yml push runs on main, newest first. The release cutter
 * walks this list to find the newest verified commit. The conclusion is
 * checked here rather than with the API's `status=success` filter: on
 * 2026-09-29 that filter returned nothing newer than 2026-09-11 while the
 * unfiltered list held the day's green runs.
 */
/** @param {TCommandRunner} [runCommand] @param {number} [limit] @returns {IWorkflowRun[]} */
export function listSuccessfulMainPushRuns(runCommand = defaultCommandRunner, limit = 30) {
    return listMainPushRuns(runCommand, limit).filter((runInfo) => runInfo.conclusion === 'success');
}

/** @typedef {{name: string, status: string, conclusion: string | null}} ICiJob */
/** @param {number} runId @param {TCommandRunner} runCommand @returns {ICiJob[]} */
function readCiJobs(runId, runCommand) {
    return runCommand('gh', [
        'api',
        '--paginate',
        '-H',
        'Accept: application/vnd.github+json',
        `repos/{owner}/{repo}/actions/runs/${runId}/jobs?per_page=100`,
        '--jq',
        '.jobs[] | {name,status,conclusion} | @json',
    ])
        .split('\n')
        .filter(Boolean)
        .map((line) => JSON.parse(line));
}

/** @param {ICiJob[]} jobs */
const gateConclusion = (jobs) => jobs.findLast((job) => job.name === 'gates_ok')?.conclusion ?? undefined;

/** @param {number} runId @param {TCommandRunner} [runCommand] @returns {string | undefined} */
export function readGatesOkConclusion(runId, runCommand = defaultCommandRunner) {
    return gateConclusion(readCiJobs(runId, runCommand));
}

// Mac-only Nightlies need the Linux gate and report other jobs in the release notes.
// Next and all-platform Nightlies also require success of the whole push run.
/** @param {string} sha @param {TCommandRunner} runCommand @param {boolean} [macOnly] */
export function requireNightlyCi(sha, runCommand, macOnly = false) {
    const push = findLatestMatchingRun(sha, runCommand);
    const jobs = push ? readCiJobs(push.id, runCommand) : [];
    if (!push || (!macOnly && push.conclusion !== 'success') || gateConclusion(jobs) !== 'success') {
        throw new Error(`No green push CI job 'gates_ok' on main for ${sha}`);
    }
    return { id: push.id, jobs };
}

/** @param {IWorkflowRun} runInfo @returns {string} */
function describeRun(runInfo) {
    return `run ${runInfo.id} (${runInfo.html_url ?? 'no url'})`;
}

/**
 * A release commit changes only the package.json version line over a parent
 * on main and carries [skip ci], so it never has a push run of its own. Its
 * verdict is the parent's push run. Returns the parent SHA when the target
 * is such a commit, null when the target has to prove itself.
 */
/** @param {string} targetSha @param {TCommandRunner} runCommand @returns {string | null} */
function readVersionOnlyParent(targetSha, runCommand) {
    let parentSha;
    try {
        parentSha = getCommitParentSha(targetSha, { runCommand });
    } catch (error) {
        throw new Error(`Could not inspect the parent of release target ${targetSha}: ${getCliErrorMessage(error)}`, { cause: error });
    }

    return isVersionOnlyPackageCommit(parentSha, targetSha, { runCommand }) ? parentSha : null;
}

/** @param {string} parentSha @param {TCommandRunner} runCommand @returns {{id: number, parentSha: string, url: string, verifiedByParent: true}} */
function verifyByParent(parentSha, runCommand) {
    const parentRun = findLatestMatchingRun(parentSha, runCommand);
    if (!parentRun) {
        throw new Error(
            `No ci.yml run appeared for release parent ${parentSha}. Every push to main runs it; ` +
                'check the Actions page for that commit before releasing.',
        );
    }
    if (parentRun.status !== 'completed') {
        throw new Error(
            `Release parent ${parentSha} has ci.yml ${describeRun(parentRun)} in ` + `${parentRun.status} state; wait for it to finish.`,
        );
    }
    if (parentRun.conclusion !== 'success') {
        throw new Error(
            `Release parent ${parentSha} ci.yml ${describeRun(parentRun)} concluded ` +
                `'${parentRun.conclusion}'. ` +
                (parentRun.conclusion === 'cancelled'
                    ? `A cancelled run has no verdict; re-run it with \`gh run rerun ${parentRun.id}\` and dispatch the release again.`
                    : 'Fix the failure with a new green commit and version.'),
        );
    }

    let gatesConclusion;
    try {
        gatesConclusion = readGatesOkConclusion(parentRun.id, runCommand);
    } catch (error) {
        throw new Error(
            `Release parent ${parentSha} ${describeRun(parentRun)} succeeded but the gates_ok lookup failed: ${getCliErrorMessage(error)}`,
            { cause: error },
        );
    }
    if (gatesConclusion !== 'success') {
        throw new Error(
            `Release parent ${parentSha} ${describeRun(parentRun)} did not contain a successful gates_ok ` +
                `aggregate (saw '${gatesConclusion ?? 'no gates_ok job'}').`,
        );
    }

    return {
        id: parentRun.id,
        parentSha,
        url: parentRun.html_url ?? '',
        verifiedByParent: true,
    };
}

/**
 * Waits for the exact-SHA ci.yml run to reach a successful terminal
 * state. Throws distinct errors for: no run appearing, a known run exceeding
 * the completion deadline, a cancelled run (main moved on or a newer push
 * superseded it), a failed run (with its actual conclusion, promptly), and a
 * missing or failed gates_ok. A poll always immediately precedes a deadline
 * decision, so a run that turns terminal at the boundary is still observed.
 */
/**
 * Resolves with {id, url} of the ci.yml run once the target is vouched for.
 * A version-only release commit is judged by its parent's run at once,
 * without waiting for a run that [skip ci] guarantees will never appear. Any
 * other target needs its own exact-SHA run.
 */
/** @param {string} targetSha @param {IWaitOptions} [options] @returns {Promise<{id: number, url: string}>} */
export async function waitForExactShaCiGates(
    targetSha,
    {
        stable = false,
        appearanceTimeoutMs = EXACT_SHA_CI_APPEARANCE_TIMEOUT_MS,
        completionTimeoutMs = EXACT_SHA_CI_COMPLETION_TIMEOUT_MS,
        pollIntervalMs = EXACT_SHA_CI_POLL_INTERVAL_MS,
        nowFn = Date.now,
        sleepFn = (milliseconds) => delay(milliseconds),
        runCommand = defaultCommandRunner,
        // Only .write is part of the contract; keep the option narrow so test
        // harnesses can satisfy it without impersonating process.stderr.
        stderr = { write: (chunk) => process.stderr.write(chunk) },
        failOnLookupError = false,
    } = {},
) {
    const versionOnlyParentSha = readVersionOnlyParent(targetSha, runCommand);
    if (versionOnlyParentSha !== null) {
        return verifyByParent(versionOnlyParentSha, runCommand);
    }

    const startedAt = nowFn();
    let knownRun = null;

    while (true) {
        try {
            const latestRun = findLatestMatchingRun(targetSha, runCommand, stable);
            if (latestRun) {
                knownRun = latestRun;
            }
        } catch (error) {
            if (failOnLookupError) {
                throw error;
            }
            // Transient API failures must not abort the wait; the deadlines
            // below keep the loop bounded and fail-closed.
            stderr.write(
                `Transient CI lookup failure for ${targetSha}; retrying: ${
                    error instanceof Error ? getCliErrorMessage(error).split('\n')[0] : String(error)
                }\n`,
            );
        }

        if (knownRun && knownRun.status === 'completed') {
            if (knownRun.conclusion === 'cancelled') {
                throw new Error(
                    `Exact-SHA CI ${describeRun(knownRun)} for ${targetSha} was cancelled, so it has no ` +
                        'verdict. Release from the current main tip, or re-run it with ' +
                        `\`gh run rerun ${knownRun.id}\`.`,
                );
            }
            if (knownRun.conclusion !== 'success') {
                throw new Error(`Exact-SHA CI ${describeRun(knownRun)} for ${targetSha} concluded '${knownRun.conclusion}'.`);
            }
            if (stable && knownRun.event === 'workflow_dispatch') {
                requireDispatchPolicy(targetSha, runCommand);
            }
            // The run's verdict is final, so a failed gates_ok read is the same
            // transient API failure as a failed run lookup: keep polling inside
            // the completion deadline, which still fails closed.
            let gatesLookupError = null;
            let gatesConclusion;
            try {
                gatesConclusion = readGatesOkConclusion(knownRun.id, runCommand);
            } catch (error) {
                if (failOnLookupError) {
                    throw error;
                }
                gatesLookupError = error instanceof Error ? getCliErrorMessage(error).split('\n')[0] : String(error);
            }
            if (gatesLookupError === null && gatesConclusion !== 'success') {
                throw new Error(
                    `Exact-SHA CI ${describeRun(knownRun)} did not contain a successful gates_ok aggregate ` +
                        `(saw '${gatesConclusion ?? 'no gates_ok job'}').`,
                );
            }
            if (gatesLookupError === null) {
                return {
                    id: knownRun.id,
                    url: knownRun.html_url ?? '',
                };
            }
            if (nowFn() - startedAt >= completionTimeoutMs) {
                throw new Error(
                    `Exact-SHA CI ${describeRun(knownRun)} succeeded but the gates_ok lookup kept failing: ` + gatesLookupError,
                );
            }
            stderr.write(`Transient gates_ok lookup failure for ${describeRun(knownRun)}; retrying: ${gatesLookupError}\n`);
            await sleepFn(pollIntervalMs);
            continue;
        }

        const elapsedMs = nowFn() - startedAt;
        if (!knownRun && elapsedMs >= appearanceTimeoutMs) {
            throw new Error(
                `No ci.yml ${stable ? 'main push or dispatch' : 'push'} run appeared for release target ${targetSha} within ` +
                    `${Math.round(appearanceTimeoutMs / 1_000)}s, and it is not a version-only package.json commit ` +
                    'whose parent could vouch for it. Every push to main runs ci.yml; check the Actions ' +
                    'page for that commit, or release a version-only commit over a green parent.',
            );
        }
        if (knownRun && elapsedMs >= completionTimeoutMs) {
            throw new Error(
                `Exact-SHA CI ${describeRun(knownRun)} did not reach a terminal state within ` +
                    `${Math.round(completionTimeoutMs / 60_000)} minutes; the wait budget must stay ` +
                    'ahead of the blocking CI job timeouts (see issue #109).',
            );
        }

        stderr.write(
            knownRun
                ? `Waiting for ci.yml ${describeRun(knownRun)} (status: ${knownRun.status}, ` +
                      `${Math.round(elapsedMs / 60_000)}m elapsed).\n`
                : `Waiting for a ci.yml run to appear for ${targetSha} (${Math.round(elapsedMs / 1_000)}s elapsed).\n`,
        );
        await sleepFn(pollIntervalMs);
    }
}

/**
 * Agents run this after every push with whatever they have at hand: HEAD, a
 * short SHA, a branch name. Resolve that to the full commit SHA the Actions
 * API indexes runs by, and say plainly when it does not resolve, instead of
 * rejecting the spelling. A full SHA is passed through without asking git,
 * because the release workflow calls this from a checkout that need not
 * contain the object yet.
 */
/** @param {string} argument @param {TCommandRunner} [runCommand] @returns {string} */
export function resolveTargetSha(argument, runCommand = defaultCommandRunner) {
    if (/^[0-9a-f]{40}$/u.test(argument)) {
        return argument;
    }

    let resolved;
    try {
        resolved = runCommand('git', ['rev-parse', '--verify', `${argument}^{commit}`]);
    } catch (error) {
        throw new Error(
            `Could not resolve '${argument}' to a commit: ${getCliErrorMessage(error).split('\n')[0]}. ` +
                'Pass a commit this checkout contains, such as HEAD or a short SHA.',
            { cause: error },
        );
    }

    const sha = String(resolved ?? '').trim();
    if (!/^[0-9a-f]{40}$/u.test(sha)) {
        throw new Error(
            `Resolving '${argument}' produced '${sha}', which is not a commit SHA. ` +
                'Pass a commit this checkout contains, such as HEAD or a short SHA.',
        );
    }
    return sha;
}

const isDirectCliRun = process.argv[1] && path.resolve(process.argv[1]) === path.resolve(fileURLToPath(import.meta.url));

if (isDirectCliRun) {
    const argv = process.argv.slice(2);
    const noticeIfMissing = argv.includes('--notice-if-no-main-run');
    const failOnLookupError = argv.includes('--fail-on-lookup-error');
    const requestedTarget = argv.find((argument) => !argument.startsWith('--')) ?? 'HEAD';
    /** @param {string} argument @returns {string} */
    const resolveCliTarget = (argument) => {
        try {
            return resolveTargetSha(argument);
        } catch (error) {
            process.stderr.write(`${getCliErrorMessage(error)}\n`);
            process.stderr.write('Usage: wait-for-exact-sha-ci.mjs [<commit-ish>]\n');
            return process.exit(1);
        }
    };
    const targetSha = resolveCliTarget(requestedTarget);
    const stable = process.env.EVB_RELEASE_CHANNEL === 'stable';
    if (noticeIfMissing) {
        try {
            const matchingRun = findLatestMatchingRun(targetSha, defaultCommandRunner, stable);
            if (!matchingRun) {
                process.stdout.write(
                    `::notice::No ci.yml push run on main exists for dry-run commit ${targetSha}; exact-SHA gate lookup succeeded.\n`,
                );
                process.exit(0);
            }
        } catch (error) {
            process.stderr.write(`::error::Exact-SHA CI lookup failed: ${getCliErrorMessage(error)}\n`);
            process.exit(1);
        }
    }
    waitForExactShaCiGates(targetSha, { failOnLookupError, stable })
        .then(({ id }) => {
            process.stdout.write(`::notice::Release target ${targetSha} passed exact-SHA CI run ${id}.\n`);
        })
        .catch((error) => {
            process.stderr.write(`::error::${getCliErrorMessage(error)}\n`);
            process.exit(1);
        });
}
