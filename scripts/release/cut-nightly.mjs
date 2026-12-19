#!/usr/bin/env node
import { pathToFileURL } from 'node:url';
import { ANDROID_NIGHTLY_SLOT_COUNT, androidNightlyVersionCode } from './androidVersionCode.mjs';
import { listWorkflowRuns } from './github-workflow-run.mjs';
import { assertNoReleaseInFlight, bumpReleaseVersion, readLatestStableTag, releaseVersionParts, run } from './cut-release.mjs';
import { compareSemverTags, parseNightlyTag } from './releaseTag.mjs';
import {
    completedNightlyPublication,
    publishedNightlies,
    readNightlyReleases,
    requireAncestor,
    requireGreenPush,
    taggedCommit,
    withdrawnTags,
} from './nightly-releases.mjs';

/** @typedef {typeof run} TRun */

// Stable's shipped Android parser fixes the code at ten times its patch
// frontier. The nine intervening integers cannot reset at midnight, or be
// reclaimed when a release is withdrawn, deleted or only partly delivered.
/** @param {string} base @param {Iterable<string>} tags */
export function nextSequence(base, tags) {
    let max = 0;
    for (const tag of tags) {
        const parsed = parseNightlyTag(tag);
        if (parsed?.baseVersion === base) {
            max = Math.max(max, parsed.sequence);
        }
    }
    if (max >= ANDROID_NIGHTLY_SLOT_COUNT) {
        throw new Error('Nightly slots exhausted for ' + base + '; cut Stable before another Nightly.');
    }
    return max + 1;
}

// A failed run can leave signed packages even before the durable tag and draft.
// Count every attempted live dispatch on protected main; drills have a different
// title. The current run (including its own retry) does not reserve against itself,
// and a later dispatch cannot take a slot from an earlier one: when two sessions
// dispatch the same tag, the earliest run keeps it and the others fail.
/** @param {TRun} run @param {string} base @param {string} currentRun */
function attemptedTags(run, base, currentRun) {
    const result = run('gh', [
        'api',
        '--paginate',
        'repos/{owner}/{repo}/actions/workflows/release.yml/runs?per_page=100',
        '--jq',
        '.workflow_runs[] | select(.event == "workflow_dispatch" and .head_branch == "main" and (.display_title | startswith("Nightly v' +
            base +
            '-nightly."))) | [.id, .display_title[8:]] | @tsv',
    ]);
    const tags = [];
    for (const row of result.split('\n').filter(Boolean)) {
        const [id, tag] = row.split('\t');
        if (!id || !/^[1-9]\d*$/u.test(id) || !tag) {
            throw new Error('Invalid Nightly dispatch reservation');
        }
        const parsed = parseNightlyTag(tag);
        const earlier = !currentRun || BigInt(id) < BigInt(currentRun);
        if (earlier && parsed?.baseVersion === base && parsed.sequence <= ANDROID_NIGHTLY_SLOT_COUNT) {
            tags.push(tag);
        }
    }
    return tags;
}

/** @param {TRun} runCommand @param {string} [currentRun] */
function inventory(runCommand, currentRun = '') {
    runCommand('git', ['fetch', '--tags', 'origin', 'main']);
    const { lastTag } = readLatestStableTag(runCommand);
    if (!lastTag) {
        throw new Error('Cannot plan a nightly before the first stable release.');
    }
    if (runCommand('gh', ['api', 'repos/{owner}/{repo}/releases/latest', '--jq', '.tag_name']) !== lastTag) {
        throw new Error('Stable has a pending, conflicting or incomplete release; reconcile it before Nightly.');
    }
    const base = bumpReleaseVersion(releaseVersionParts(lastTag), 'patch');
    const releases = readNightlyReleases(runCommand);
    const published = publishedNightlies(releases);
    const withdrawn = withdrawnTags();
    const latest = published.find((item) => !withdrawn.has(item.tag))?.tag;
    const remoteTags = runCommand('git', ['ls-remote', '--tags', '--refs', 'origin', 'refs/tags/v*-nightly.*'])
        .split('\n')
        .filter(Boolean)
        .map((row) => {
            const match = /^[0-9a-f]{40}\s+refs\/tags\/(.+)$/u.exec(row);
            if (!match?.[1]) {
                throw new Error('Malformed remote nightly ref');
            }
            return match[1];
        });
    const attempts = attemptedTags(runCommand, base, currentRun);
    const used = new Set([...remoteTags, ...releases.map((item) => item.tag), ...withdrawn, ...attempts]);
    return { lastTag, latest, newest: published[0]?.tag, withdrawn, used, releases, remoteTags, base };
}

// Planning selects the exact green origin/main tip. A build takes long enough
// for main to move on, so publication, like Stable's, needs only a candidate
// that is still on main and includes the latest Stable and Nightly.
/** @param {string} sha @param {ReturnType<typeof inventory>} state @param {TRun} runCommand */
function requireAncestry(sha, { lastTag, latest }, runCommand) {
    let onMain = /^[0-9a-f]{40}$/u.test(sha);
    if (onMain) {
        try {
            runCommand('git', ['merge-base', '--is-ancestor', sha, 'origin/main']);
        } catch {
            onMain = false;
        }
    }
    if (!onMain) {
        throw new Error('Nightly requires a candidate on origin/main.');
    }
    requireAncestor(lastTag, sha, runCommand);
    if (latest) {
        requireAncestor(latest, sha, runCommand);
    }
}

/** @param {string} tag @param {Set<string>} used */
function assertAndroidFrontier(tag, used) {
    const code = androidNightlyVersionCode(tag);
    const baseTag = tag.split('-')[0] ?? '';
    const slots = new Set();
    for (const other of used) {
        const prior = parseNightlyTag(other);
        if (!prior || other === tag || compareSemverTags('v' + prior.baseVersion, baseTag) < 0) {
            continue;
        }
        const priorCode = androidNightlyVersionCode(other);
        if (slots.has(priorCode) || priorCode >= code || compareSemverTags(other, tag) >= 0) {
            throw new Error('Nightly would reuse or regress the Android version code or chronological order of ' + other);
        }
        slots.add(priorCode);
    }
}

/** @param {{ifChanged?: boolean, runCommand?: TRun, date?: Date}} [options] */
export function planNightly({ ifChanged = false, runCommand = run, date = new Date() } = {}) {
    const runs = listWorkflowRuns('release.yml', { runCommand, limit: 100 });
    assertNoReleaseInFlight({ runCommand, listWorkflowRunsFn: () => runs });
    const state = inventory(runCommand);
    const { latest, lastTag, base, used } = state;
    const sha = runCommand('git', ['rev-parse', 'origin/main']);
    requireAncestry(sha, state, runCommand);
    const ci = requireGreenPush(sha, runCommand);
    const skip = Boolean(
        ifChanged &&
        latest &&
        // A withdrawn pointer cannot silently fall back to a previously
        // completed release at the same commit. Reserve a fresh slot instead.
        latest === state.newest &&
        taggedCommit(latest, runCommand) === sha &&
        compareSemverTags(lastTag, latest) <= 0 &&
        completedNightlyPublication(latest, runCommand, runs),
    );
    if (skip) {
        return { skip: true, candidateSha: sha, tag: latest };
    }
    const day = date.toISOString().slice(0, 10).replaceAll('-', '');
    const nextVersion = base + '-nightly.' + day + '.' + nextSequence(base, used);
    const tag = 'v' + nextVersion;
    assertAndroidFrontier(tag, used);
    return { skip: false, candidateSha: sha, candidateCiRunId: ci.id, nextVersion, tag };
}

/** @param {string} sha @param {string} version @param {TRun} [runCommand] */
export function assertNightlyCandidate(sha, version, runCommand = run) {
    const tag = 'v' + version;
    const parsed = parseNightlyTag(tag);
    if (!parsed) {
        throw new Error('Invalid nightly version: ' + version);
    }
    const state = inventory(runCommand, process.env.GITHUB_RUN_ID ?? '');
    const { base, used, latest, lastTag, remoteTags, withdrawn, releases } = state;
    if (parsed.baseVersion !== base || withdrawn.has(tag) || (latest && compareSemverTags(tag, latest) < 0)) {
        throw new Error('Nightly candidate is stale or withdrawn: ' + tag);
    }
    requireAncestry(sha, state, runCommand);
    const existing = releases.find((item) => item.tag === tag);
    if (used.has(tag)) {
        if (!remoteTags.includes(tag) || taggedCommit(tag, runCommand) !== sha || (existing && !existing.prerelease)) {
            throw new Error('Nightly tag or draft already reserved for another candidate: ' + tag);
        }
    } else if (parsed.sequence !== nextSequence(base, used)) {
        throw new Error('Unexpected nightly sequence for ' + base);
    }
    assertAndroidFrontier(tag, used);
    requireGreenPush(sha, runCommand);
    return publishedNightlies(releases).find((item) => item.tag !== tag && !withdrawn.has(item.tag))?.tag ?? lastTag;
}

/** @param {string[]} argv @param {TRun} [runCommand] */
export function main(argv, runCommand = run) {
    const args = argv[0] === '--' ? argv.slice(1) : argv;
    if (args[0] === '--assert-candidate' && args.length === 3 && args[1] && args[2]) {
        process.stdout.write(assertNightlyCandidate(args[1], args[2], runCommand) + '\n');
        return;
    }
    if (args.some((arg) => !['--preflight', '--plan-json', '--if-changed', '--dry-run'].includes(arg))) {
        throw new Error(
            'Usage: release:nightly [--preflight] [--plan-json] [--if-changed] [--dry-run] | --assert-candidate <sha> <version>',
        );
    }
    const plan = planNightly({ ifChanged: args.includes('--if-changed'), runCommand });
    if (plan.skip || args.includes('--plan-json') || args.includes('--preflight')) {
        process.stdout.write(JSON.stringify(plan) + '\n');
        return;
    }
    const fields = ['-f', 'channel=nightly', '-f', 'candidate_sha=' + plan.candidateSha, '-f', 'version=' + plan.nextVersion];
    if (args.includes('--dry-run')) {
        fields.push('-f', 'dry_run=true', '-f', 'android=true');
    }
    const result = runCommand('gh', ['workflow', 'run', 'release.yml', '--ref', 'main', ...fields]);
    process.stdout.write(
        (args.includes('--dry-run') ? 'Dispatched Nightly drill ' : 'Dispatched Nightly ') +
            plan.tag +
            ' on main for ' +
            plan.candidateSha +
            '\n' +
            result +
            '\n',
    );
}

if (process.argv[1] && import.meta.url === pathToFileURL(process.argv[1]).href) {
    try {
        main(process.argv.slice(2));
    } catch (error) {
        process.stderr.write((error instanceof Error ? error.message : String(error)) + '\n');
        process.exitCode = 1;
    }
}
