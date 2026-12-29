import { parseNightlyTag, compareSemverTags } from './releaseTag.mjs';
import { findLatestMatchingRun, readGatesOkConclusion } from './wait-for-exact-sha-ci.mjs';

/** @typedef {(command:string, args:string[]) => string} TRun */
/** @typedef {{tag:string, id:number, draft:boolean, prerelease:boolean}} IRelease */

const RELEASE_PROJECTION = '{tag:.tag_name,id,draft,prerelease}';

// Project before collecting pages. The repository has hundreds of multi-asset
// releases; asking for entire documents exceeds execFileSync's stdout budget.
/** @param {TRun} run @returns {IRelease[]} */
export function readNightlyReleases(run) {
    const result = run('gh', [
        'api',
        '--hostname',
        'github.com',
        '--paginate',
        'repos/{owner}/{repo}/releases?per_page=100',
        '--jq',
        '.[] | select(.tag_name | contains("-nightly.")) | ' + RELEASE_PROJECTION + ' | @json',
    ]);
    return result
        .split('\n')
        .filter(Boolean)
        .map((line) => {
            const release = JSON.parse(line);
            if (
                !Number.isSafeInteger(release.id) ||
                release.id < 1 ||
                typeof release.tag !== 'string' ||
                typeof release.draft !== 'boolean' ||
                typeof release.prerelease !== 'boolean'
            ) {
                throw new Error('Invalid GitHub release record.');
            }
            return release;
        })
        .filter(({ tag }) => parseNightlyTag(tag))
        .sort((a, b) => compareSemverTags(b.tag, a.tag));
}

/** @param {IRelease[]} releases */
export function publishedNightlies(releases) {
    return releases.filter(({ draft, prerelease }) => !draft && prerelease);
}

/** @param {string} [text] */
export function withdrawnTags(text = process.env.NUXT_RELEASE_WITHDRAWN_TAGS ?? '') {
    return new Set(text.split(/[,\s]+/u).filter(Boolean));
}

/** @param {string} tag @param {TRun} run */
export function taggedCommit(tag, run) {
    return run('git', ['rev-parse', 'refs/tags/' + tag + '^{commit}']);
}

/** @param {string} tag @param {string} sha @param {TRun} run */
export function requireAncestor(tag, sha, run) {
    const commit = taggedCommit(tag, run);
    try {
        run('git', ['merge-base', '--is-ancestor', commit, sha]);
    } catch {
        throw new Error('Candidate ' + sha + ' does not include ' + tag + ' (' + commit + ').');
    }
}

/** @param {string} version @param {string} sha @param {TRun} run */
export function assertNightlyAncestry(version, sha, run) {
    // Fresh git fetch --tags by the caller. Do not make a GitHub API request
    // for versions which have never had a nightly.
    if (
        !run('git', ['tag', '--list', 'v' + version + '-nightly.*'])
            .split('\n')
            .some((tag) => parseNightlyTag(tag))
    ) {
        return;
    }
    const latest = publishedNightlies(readNightlyReleases(run)).find(({ tag }) => parseNightlyTag(tag)?.baseVersion === version);
    if (latest) {
        requireAncestor(latest.tag, sha, run);
    }
}

/** @param {string} sha @param {TRun} run */
export function requireGreenPush(sha, run) {
    const ci = findLatestMatchingRun(sha, run);
    if (!ci || ci.conclusion !== 'success' || readGatesOkConclusion(ci.id, run) !== 'success') {
        throw new Error('No green exact-SHA ci.yml gates_ok push verdict on main for ' + sha);
    }
    return ci;
}
