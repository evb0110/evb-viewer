#!/usr/bin/env node

import { execFileSync } from 'node:child_process';
import { fileURLToPath } from 'node:url';
import path from 'node:path';
import { isAtOrAfterCreatedAfter, listWorkflowRuns, waitForWorkflowRunStart } from './github-workflow-run.mjs';
import { ACTIVE_RELEASE_RUN_STATUSES } from './live-release-freeze.mjs';
import {
    findLatestMatchingRun,
    listMainPushRuns,
    listSuccessfulMainPushRuns,
    readGatesOkConclusion,
    RELEASE_BRANCH,
    waitForExactShaCiGates,
} from './wait-for-exact-sha-ci.mjs';
import {
    assertNightlyAncestry,
    completedNightlyPublication,
    readNightlyReleases,
    publishedNightlies,
    requireGreenPush,
    taggedCommit,
    withdrawnTags,
} from './nightly-releases.mjs';
import { isPrivateDrillVersion, parseNightlyTag, RELEASE_TAG_PATTERN } from './releaseTag.mjs';

/** @type {Set<'patch'|'minor'|'major'>} */
const LEVELS = new Set(['patch', 'minor', 'major']);
export { ACTIVE_RELEASE_RUN_STATUSES };
const DEFAULT_MAX_WAIT_ATTEMPTS = 5;
const KNOWN_FLAGS = new Set(['--preflight', '--wait', '--plan-json', '--candidate', '--assert-candidate', '--from-nightly']);
const SHA_PATTERN = /^[0-9a-f]{40}$/u;
const VERSION_PATTERN = /^(?:0|[1-9]\d*)\.(?:0|[1-9]\d*)\.(?:0|[1-9]\d*)$/u;
const USAGE =
    'Usage: pnpm run release:cut -- <patch|minor|major|--from-nightly> [--preflight] [--wait] [--plan-json] [--candidate] | --assert-candidate <sha> <version>';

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

/** @param {number[]} left @param {number[]} right */
function compareVersionParts(left, right) {
    return (left[0] ?? 0) - (right[0] ?? 0) || (left[1] ?? 0) - (right[1] ?? 0) || (left[2] ?? 0) - (right[2] ?? 0);
}

/** @param {typeof run} runCommand */
function readStableTags(runCommand) {
    return runCommand('git', ['tag', '--list', 'v[0-9]*'])
        .split('\n')
        .filter(Boolean)
        .filter((tag) => RELEASE_TAG_PATTERN.test(tag))
        .sort((a, b) => compareVersionParts(releaseVersionParts(a), releaseVersionParts(b)));
}

/** @param {typeof run} runCommand */
export function readLatestStableTag(runCommand) {
    const tags = readStableTags(runCommand);
    const lastTag = tags.at(-1) ?? null;
    const lastTagSha = lastTag ? runCommand('git', ['rev-parse', `${lastTag}^{commit}`]) : null;
    return {
        lastTag,
        lastTagSha,
    };
}

/** @param {typeof run} runCommand */
function readMainReleaseTip(runCommand) {
    runCommand('git', ['fetch', '--tags', 'origin', 'main']);
    const mainSha = runCommand('git', ['rev-parse', 'origin/main']);
    const { lastTag, lastTagSha } = readLatestStableTag(runCommand);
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
    return {
        lastTag,
        lastTagSha,
        mainSha,
    };
}

/** @param {{runCommand?: typeof run, listWorkflowRunsFn?: typeof listWorkflowRuns}} [options] */
export function assertNoReleaseInFlight({ runCommand = run, listWorkflowRunsFn = listWorkflowRuns } = {}) {
    const runs = listWorkflowRunsFn('release.yml', { runCommand, limit: 100 });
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
    const { lastTag, lastTagSha } = readLatestStableTag(runCommand);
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

/**
 * Selects the newest first-parent commit on origin/main after the latest stable
 * tag whose ci.yml push run is either completed with green gates_ok or already
 * in_progress. Queued/pending/waiting runs are never selected because coalescing
 * on main can still cancel them before they start.
 * @param {ICandidateOptions} [options]
 */
export function selectOverlappableCandidate({
    runCommand = run,
    listRuns = listMainPushRuns,
    findRun = findLatestMatchingRun,
    gates = readGatesOkConclusion,
} = {}) {
    const main = runCommand('git', ['rev-parse', 'origin/main']);
    const { lastTag, lastTagSha } = readLatestStableTag(runCommand);
    if (lastTagSha && main === lastTagSha) {
        throw new Error(`origin/main (${main}) is already tagged as ${lastTag}; nothing newer to release.`);
    }
    const revRange = lastTagSha ? `${lastTagSha}..${main}` : main;
    const firstParentCommits = runCommand('git', ['rev-list', '--first-parent', '--max-count=30', revRange])
        .split('\n')
        .map((line) => line.trim())
        .filter(Boolean);

    /** @type {Map<string, import('./wait-for-exact-sha-ci.mjs').IWorkflowRun>} */
    const latestRunBySha = new Map();
    for (const runInfo of listRuns(runCommand)) {
        const sha = runInfo.head_sha;
        if (!sha) {
            continue;
        }
        const existing = latestRunBySha.get(sha);
        if (!existing || (runInfo.run_number ?? 0) > (existing.run_number ?? 0)) {
            latestRunBySha.set(sha, runInfo);
        }
    }
    const tipRun = findRun(main, runCommand);
    if (tipRun?.head_sha === main) {
        const existing = latestRunBySha.get(main);
        if (!existing || (tipRun.run_number ?? 0) >= (existing.run_number ?? 0)) {
            latestRunBySha.set(main, tipRun);
        }
    }

    for (const sha of firstParentCommits) {
        const runInfo = latestRunBySha.get(sha);
        if (!runInfo) {
            continue;
        }
        if (runInfo.status === 'in_progress') {
            return {
                sha,
                run: runInfo,
                lastTag,
                ciStatus: /** @type {'in_progress'} */ ('in_progress'),
            };
        }
        if (runInfo.status === 'completed' && runInfo.conclusion === 'success' && gates(runInfo.id, runCommand) === 'success') {
            return {
                sha,
                run: runInfo,
                lastTag,
                ciStatus: /** @type {'success'} */ ('success'),
            };
        }
    }

    throw new Error(
        `No newer first-parent commit on origin/main has a green or in_progress ci.yml push run${lastTag ? ` after ${lastTag}` : ''}.`,
    );
}

/**
 * Dispatches release.yml on protected main and returns the created workflow run ID
 * and URL. Prefers the REST API's `return_run_details=true` response and falls back
 * to locating the newest matching `workflow_dispatch` run created after dispatch.
 * @param {{repo: string, candidateSha: string, version: string, channel?: 'stable' | 'nightly', desktop?: 'electron' | 'native'}} params
 * @param {{
 *   runCommand?: typeof run,
 *   listWorkflowRunsFn?: typeof listWorkflowRuns,
 *   waitForWorkflowRunStartFn?: typeof waitForWorkflowRunStart,
 *   nowFn?: () => number,
 * }} [options]
 * @returns {Promise<{workflowRunId: number, runUrl: string}>}
 */
export async function dispatchReleaseWorkflow(
    { repo, candidateSha, version, channel = 'stable', desktop = 'electron' },
    { runCommand = run, listWorkflowRunsFn = listWorkflowRuns, waitForWorkflowRunStartFn = waitForWorkflowRunStart, nowFn = Date.now } = {},
) {
    const dispatchedAt = new Date(nowFn()).toISOString();
    let apiOutput = '';
    try {
        apiOutput = runCommand('gh', [
            'api',
            '-X',
            'POST',
            `repos/${repo}/actions/workflows/release.yml/dispatches`,
            '-f',
            'ref=main',
            '-f',
            `inputs[candidate_sha]=${candidateSha}`,
            '-f',
            `inputs[version]=${version}`,
            '-f',
            `inputs[channel]=${channel}`,
            ...(desktop === 'native' ? ['-f', 'inputs[desktop]=native'] : []),
            '-F',
            'return_run_details=true',
        ]);
    } catch (error) {
        const message = error instanceof Error ? error.message : String(error);
        if (!/422|return_run_details|Unprocessable/iu.test(message)) {
            throw error;
        }
        runCommand('gh', [
            'workflow',
            'run',
            'release.yml',
            '--repo',
            repo,
            '--ref',
            'main',
            '-f',
            `candidate_sha=${candidateSha}`,
            '-f',
            `version=${version}`,
            '-f',
            `channel=${channel}`,
            ...(desktop === 'native' ? ['-f', 'desktop=native'] : []),
        ]);
    }

    if (apiOutput) {
        try {
            const parsed = JSON.parse(apiOutput);
            const runId = Number(parsed?.workflow_run_id);
            if (Number.isInteger(runId) && runId > 0) {
                const runUrl =
                    typeof parsed?.html_url === 'string' && parsed.html_url
                        ? parsed.html_url
                        : `https://github.com/${repo}/actions/runs/${runId}`;
                return {
                    workflowRunId: runId,
                    runUrl,
                };
            }
        } catch {
            // Non-JSON or empty response; fall back to listing recent runs.
        }
    }

    const expectedTitle = `${channel === 'nightly' ? 'Nightly' : 'Release'} v${version}`;
    const findDispatchedRun = () =>
        listWorkflowRunsFn('release.yml', { runCommand, limit: 20 }).find(
            (runInfo) =>
                runInfo.event === 'workflow_dispatch' &&
                runInfo.displayTitle === expectedTitle &&
                isAtOrAfterCreatedAfter(runInfo, dispatchedAt) &&
                typeof runInfo.databaseId === 'number' &&
                runInfo.databaseId > 0,
        ) ?? null;

    const immediate = findDispatchedRun();
    if (immediate && typeof immediate.databaseId === 'number') {
        return {
            workflowRunId: immediate.databaseId,
            runUrl: immediate.url || `https://github.com/${repo}/actions/runs/${immediate.databaseId}`,
        };
    }

    const started = await waitForWorkflowRunStartFn({
        createdAfter: dispatchedAt,
        displayTitles: [expectedTitle],
        findWorkflowRunFn: () => findDispatchedRun(),
        label: expectedTitle,
        nowFn,
        workflow: 'release.yml',
    });
    if (typeof started.databaseId !== 'number' || started.databaseId <= 0) {
        throw new Error(`Dispatched ${expectedTitle} (${started.url}), but its workflow run ID was missing.`);
    }
    return {
        workflowRunId: started.databaseId,
        runUrl: started.url || `https://github.com/${repo}/actions/runs/${started.databaseId}`,
    };
}

/** @param {'patch'|'minor'|'major'} level @param {ICandidateOptions} [options] */
export function planRelease(level, { runCommand = run, ...candidateOptions } = {}) {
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
    assertNightlyAncestry(nextVersion, sha, runCommand);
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
 * Plans the current origin/main tip as a release candidate without looking up
 * or waiting for CI. Finalize requires the exact-SHA CI verdict before creating
 * the tag or publishing.
 * @param {'patch'|'minor'|'major'} level
 * @param {{runCommand?: typeof run, listWorkflowRunsFn?: typeof listWorkflowRuns}} [options]
 */
export function planReleaseCandidate(level, { runCommand = run, listWorkflowRunsFn = listWorkflowRuns } = {}) {
    if (!LEVELS.has(level)) {
        throw new Error('Expected release level: patch, minor, or major');
    }
    assertNoReleaseInFlight({
        runCommand,
        listWorkflowRunsFn,
    });
    const { mainSha, lastTag } = readMainReleaseTip(runCommand);
    const current = releaseVersionParts(lastTag);
    const nextVersion = bumpReleaseVersion(current, level);
    assertNightlyAncestry(nextVersion, mainSha, runCommand);
    return {
        candidateSha: mainSha,
        currentVersion: current.join('.'),
        nextVersion,
        tag: `v${nextVersion}`,
    };
}

/**
 * Validates a release candidate dispatched to release.yml before its tag exists.
 * If v<version> already exists (re-dispatch after partial finalize), its peeled
 * commit must equal candidateSha. Otherwise version must be strictly greater
 * than the latest stable tag and that tag's commit must be an ancestor of
 * candidateSha.
 * @param {{candidateSha: string, version: string}} candidate
 * @param {{runCommand?: typeof run}} [options]
 */
export function assertReleaseCandidate({ candidateSha, version }, { runCommand = run } = {}) {
    if (!SHA_PATTERN.test(candidateSha)) {
        throw new Error(`Invalid release candidate SHA: ${candidateSha}`);
    }
    if (!VERSION_PATTERN.test(version) || isPrivateDrillVersion(version)) {
        throw new Error(`Invalid release candidate version: ${version}`);
    }
    runCommand('git', ['fetch', '--tags', 'origin']);
    const tag = `v${version}`;
    const tags = readStableTags(runCommand);
    assertNightlyAncestry(version, candidateSha, runCommand);
    if (tags.includes(tag)) {
        const existingSha = runCommand('git', ['rev-parse', `refs/tags/${tag}^{commit}`]);
        if (existingSha !== candidateSha) {
            throw new Error(`Release tag ${tag} already exists at ${existingSha}, not candidate ${candidateSha}.`);
        }
        return {
            candidateSha,
            existingTag: true,
            tag,
            version,
        };
    }

    const lastTag = tags.at(-1) ?? null;
    const lastTagSha = lastTag ? runCommand('git', ['rev-parse', `${lastTag}^{commit}`]) : null;
    if (!lastTag || !lastTagSha) {
        throw new Error('No stable release tag exists to validate the candidate version against.');
    }
    if (compareVersionParts(releaseVersionParts(tag), releaseVersionParts(lastTag)) <= 0) {
        throw new Error(`Candidate version ${version} must be greater than the latest stable release tag ${lastTag}.`);
    }
    if (candidateSha === lastTagSha) {
        throw new Error(`Candidate ${candidateSha} is already tagged as ${lastTag}; nothing newer to release.`);
    }
    if (RELEASE_BRANCH !== 'main') {
        // A native release tagged on main is newer but never an ancestor here.
        return { candidateSha, existingTag: false, tag, version };
    }
    try {
        runCommand('git', ['merge-base', '--is-ancestor', lastTagSha, candidateSha]);
    } catch {
        throw new Error(`Last release tag ${lastTag} (${lastTagSha}) is not an ancestor of candidate ${candidateSha}.`);
    }
    return {
        candidateSha,
        existingTag: false,
        tag,
        version,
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
        const { mainSha } = readMainReleaseTip(runCommand);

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
        const { lastTag: freshLastTag, lastTagSha: freshLastTagSha } = readLatestStableTag(runCommand);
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
        assertNightlyAncestry(nextVersion, mainSha, runCommand);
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

/**
 * @param {string[]} argv
 * @returns {{mode: 'assert-candidate', candidateSha: string, version: string} | {mode: 'cut', level: 'patch'|'minor'|'major', preflight: boolean, wait: boolean, planJson: boolean, candidate: boolean, fromNightly?:boolean}}
 */
export function parseCutReleaseArgs(argv) {
    const args = argv[0] === '--' ? argv.slice(1) : argv;
    /** @type {string[]} */
    const positional = [];
    /** @type {string[]} */
    const flags = [];
    for (const argument of args) {
        if (argument.startsWith('--')) {
            if (!KNOWN_FLAGS.has(argument)) {
                throw new Error(USAGE);
            }
            flags.push(argument);
            continue;
        }
        positional.push(argument);
    }
    if (flags.includes('--assert-candidate')) {
        if (flags.length !== 1 || positional.length !== 2) {
            throw new Error(USAGE);
        }
        const [candidateSha, version] = positional;
        if (!candidateSha || !version) {
            throw new Error(USAGE);
        }
        return {
            mode: 'assert-candidate',
            candidateSha,
            version,
        };
    }
    const fromNightly = flags.includes('--from-nightly');
    if (fromNightly) {
        if (
            flags.some((flag) => !['--from-nightly', '--plan-json', '--preflight'].includes(flag)) ||
            positional.length > 1 ||
            (positional.length === 1 && positional[0] !== 'patch')
        ) {
            throw new Error(USAGE);
        }
        if (!positional.length) {
            positional.push('patch');
        }
    }
    const level = positional[0];
    if (positional.length !== 1 || !LEVELS.has(/** @type {'patch'|'minor'|'major'} */ (level))) {
        throw new Error(USAGE);
    }
    const preflight = flags.includes('--preflight');
    const wait = flags.includes('--wait');
    const planJson = flags.includes('--plan-json');
    const candidate = flags.includes('--candidate');
    if (candidate && (!planJson || wait || preflight)) {
        throw new Error(USAGE);
    }
    return {
        mode: 'cut',
        ...(fromNightly ? { fromNightly: true } : {}),
        level: /** @type {'patch'|'minor'|'major'} */ (level),
        preflight,
        wait,
        planJson,
        candidate,
    };
}

/** @param {typeof run} runCommand */
export function planFromNightly(runCommand) {
    const { lastTag } = readMainReleaseTip(runCommand);
    const latest = publishedNightlies(readNightlyReleases(runCommand))[0];
    const nextVersion = bumpReleaseVersion(releaseVersionParts(lastTag), 'patch');
    if (!latest || withdrawnTags().has(latest.tag) || parseNightlyTag(latest.tag)?.baseVersion !== nextVersion) {
        throw new Error('The latest published nightly is unavailable, withdrawn, or no longer on the next stable patch.');
    }
    const candidateSha = taggedCommit(latest.tag, runCommand);
    runCommand('git', ['merge-base', '--is-ancestor', candidateSha, 'origin/main']);
    assertReleaseCandidate({ candidateSha, version: nextVersion }, { runCommand });
    const ci = requireGreenPush(candidateSha, runCommand);
    const nightlyRun = completedNightlyPublication(latest.tag, runCommand);
    if (!nightlyRun) {
        throw new Error(
            'The latest published nightly ' + latest.tag + ' has no completed mirror release. Repair that nightly before promoting.',
        );
    }
    return {
        candidateSha,
        nightlySourceTag: latest.tag,
        nightlyReleaseRunId: nightlyRun.databaseId,
        nightlyReleaseRunUrl: nightlyRun.url,
        nextVersion,
        currentVersion: lastTag.slice(1),
        tag: 'v' + nextVersion,
        candidateCiRunId: ci.id,
        candidateCiRunUrl: ci.html_url ?? '',
    };
}

/** @param {string[]} argv */
export async function main(
    argv = process.argv.slice(2),
    {
        runCommand = run,
        planReleaseFn = planRelease,
        planReleaseWithWaitFn = planReleaseWithWait,
        planReleaseCandidateFn = planReleaseCandidate,
        assertReleaseCandidateFn = assertReleaseCandidate,
        assertNoReleaseInFlightFn = assertNoReleaseInFlight,
    } = {},
) {
    const parsed = parseCutReleaseArgs(argv);
    if (parsed.mode === 'assert-candidate') {
        assertReleaseCandidateFn(
            {
                candidateSha: parsed.candidateSha,
                version: parsed.version,
            },
            { runCommand },
        );
        return;
    }
    const { level, preflight, wait, planJson, candidate } = parsed;
    if (candidate) {
        const plan = planReleaseCandidateFn(level, { runCommand });
        process.stdout.write(`${JSON.stringify(plan)}\n`);
        return;
    }
    if (!preflight && !wait) {
        assertNoReleaseInFlightFn({ runCommand });
    }
    const plan = parsed.fromNightly
        ? planFromNightly(runCommand)
        : wait
          ? await planReleaseWithWaitFn(level, { runCommand })
          : planReleaseFn(level, { runCommand });
    if (planJson) {
        if (preflight) {
            assertNoReleaseInFlightFn({ runCommand });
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
    const repo = runCommand('gh', ['repo', 'view', '--json', 'nameWithOwner', '--jq', '.nameWithOwner']);
    if (!repo) {
        throw new Error('Could not determine GitHub repository nameWithOwner via `gh repo view`.');
    }
    // Dispatch from protected main with candidate_sha + version (matching
    // .github/workflows/cut-release.yml) so Android release signing stays
    // eligible and finalize creates the tag only after all packages succeed.
    runCommand('gh', [
        'workflow',
        'run',
        'release.yml',
        '--repo',
        repo,
        '--ref',
        'main',
        '-f',
        `candidate_sha=${plan.candidateSha}`,
        '-f',
        `version=${plan.nextVersion}`,
        '-f',
        'channel=stable',
    ]);
    const runUrl = `https://github.com/${repo}/actions/workflows/release.yml`;
    process.stdout.write(
        `Dispatched release.yml on main for ${plan.candidateSha} as ${plan.tag}. Release workflow: ${runUrl}\nCI: ${plan.candidateCiRunUrl}\n`,
    );
}

if (process.argv[1] && path.resolve(process.argv[1]) === path.resolve(fileURLToPath(import.meta.url))) {
    try {
        await main();
    } catch (error) {
        process.stderr.write(`${error instanceof Error ? error.message : String(error)}\n`);
        process.exitCode = 1;
    }
}
