#!/usr/bin/env node
// Next shares the protected Nightly environment, but has its own tags,
// release attempts and updater. Never consume an Android or Electron slot.
import { pathToFileURL } from 'node:url';
import { assertNoReleaseInFlight, bumpReleaseVersion, readLatestStableTag, releaseVersionParts, run } from './cut-release.mjs';
import { requireAncestor, requireGreenPush, withdrawnTags } from './nightly-releases.mjs';
import { compareSemverTags, parseNightlyTag } from './releaseTag.mjs';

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

if (process.argv[1] && import.meta.url === pathToFileURL(process.argv[1]).href) {
    const [mode, sha, version] = process.argv.slice(2);
    if (mode === '--plan' && process.argv.length === 3) {
        console.log(JSON.stringify(planNext()));
    } else if (mode === '--assert-candidate' && sha && version && process.argv.length === 5) {
        console.log(JSON.stringify(planNext({ candidate: { sha, version, runId: process.env.GITHUB_RUN_ID ?? '' } })));
    } else {
        throw new Error('Usage: node scripts/release/cut-next.mjs --plan | --assert-candidate <sha> <version>');
    }
}
