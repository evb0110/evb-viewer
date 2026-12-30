#!/usr/bin/env node
// EVB Viewer Nightly and Next share the protected Nightly environment.
// Each has its own tags and release attempts, independent of Electron.
import assert from 'node:assert/strict';
import { execFileSync } from 'node:child_process';
import { mkdtempSync, readdirSync, readFileSync, rmSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { setTimeout as delay } from 'node:timers/promises';
import { pathToFileURL } from 'node:url';
import { stripVTControlCharacters } from 'node:util';
import { assertNoReleaseInFlight, bumpReleaseVersion, readLatestStableTag, releaseVersionParts, run } from './cut-release.mjs';
import { isTransientGitHubCliError } from './github-workflow-run.mjs';
import { ACTIVE_RELEASE_RUN_STATUSES, assertNoLiveReleaseInFlight } from './live-release-freeze.mjs';
import { assertReleaseRecordSize } from './desktopReleaseFiles.mjs';
import { nativeInstallerNames, nativeTargets } from './nativeArtifacts.ts';
import { requireAncestor, requireGreenPush, withdrawnTags } from './nightly-releases.mjs';
import { compareSemverTags, parseNightlyTag } from './releaseTag.mjs';
import { resolvePolicyModeAtCommit, waitForExactShaCiGates } from './wait-for-exact-sha-ci.mjs';
import { selectReleaseGateRequirements } from '../ci/lanes.ts';

const API = 'repos/{owner}/{repo}';
const VALIDATE_JOB_NAME = 'Validate release target and credentials';
/** @typedef {'next' | 'native'} TProduct */
/** @typedef {import('./nativeArtifacts.ts').TNativePlatforms} TPlatforms */
const titles = { next: 'Next', native: 'Native Nightly' };
const products = { next: 'EVB Viewer Next', native: 'EVB Viewer Nightly' };
const BREAKPOINT_WORKFLOW = 'platform-breakpoint.yml';
const BREAKPOINT_GATE_JOB_NAME = 'breakpoint_ok';
const DEFAULT_WAIT_POLL_MS = 5_000;
const DEFAULT_GATE_TIMEOUT_MS = 10 * 60_000;
const DEFAULT_DRAFT_TIMEOUT_MS = 90 * 60_000;
const SHA_RE = /^[a-f0-9]{40}$/u;
const SHA256_DIGEST_RE = /^sha256:[a-f0-9]{64}$/u;
const USAGE =
    'Usage: node scripts/release/cut-next.mjs [--native-nightly] --plan | --assert-no-live-release-in-flight | --assert-candidate <sha> <version> | --build [--sha <sha>] [--platforms mac|all] | --publish <version>';

/** @typedef {{name: string, size: number, digest: string}} INextReleaseFile */
/** @typedef {{tag: string, sha: string, version: string, releaseId: number, platforms: TPlatforms, files: INextReleaseFile[]}} INextReleaseManifest */

/** @param {unknown} value @returns {value is Record<string, unknown>} */
function isPlainObject(value) {
    return typeof value === 'object' && value !== null && !Array.isArray(value);
}

/** @param {unknown} value @returns {value is number} */
function isPositiveInt(value) {
    return typeof value === 'number' && Number.isSafeInteger(value) && value >= 1;
}

/** @param {string} raw @param {string} label @returns {unknown} */
function parseJson(raw, label) {
    try {
        return JSON.parse(raw);
    } catch (error) {
        throw new Error(`Malformed JSON for ${label}`, { cause: error });
    }
}

/** @param {unknown} error */
export function isGitHubNotFoundError(error) {
    const detail =
        error instanceof Error
            ? [
                  error.message,
                  'stderr' in error ? String(error.stderr ?? '') : '',
                  'stdout' in error ? String(error.stdout ?? '') : '',
              ].join('\n')
            : String(error);
    return /\b404\b|Not Found/iu.test(detail);
}

/** @param {string} left @param {string} right */
function compareStrings(left, right) {
    return left < right ? -1 : left > right ? 1 : 0;
}

/** @param {string} version @param {TProduct} [product] */
export function parseNextVersion(version, product = 'next') {
    const parsed = typeof version === 'string' ? parseNightlyTag('v' + version) : null;
    if (!parsed || parsed.baseVersion === '0.0.1') {
        throw new Error(`Invalid Next release version: ${version}`);
    }
    return { version, tag: product + '-v' + version };
}

/** @param {TPlatforms} platforms */
export function nightlyNotes(platforms) {
    const systems = platforms === 'mac' ? 'Apple silicon Macs' : 'macOS, Windows and Linux';
    return `Experimental build for ${systems}. Replaces EVB Viewer and shares its profile. Back up your work before installing.`;
}

/** @param {string} version @param {TProduct} [product] @param {TPlatforms} [platforms] @returns {string[]} */
export function expectedNextAssetNames(version, product = 'next', platforms = 'all') {
    const names = [];
    for (const target of Object.values(nativeTargets(platforms))) {
        const { primary, other } = nativeInstallerNames(target, version, product === 'native' ? 'native-nightly' : 'nightly');
        names.push(primary, ...other);
    }
    return names.sort(compareStrings);
}

/**
 * Validates and extracts the commit SHA from a GitHub `git/ref/tags/<tag>` response.
 * @param {string} tag
 * @param {typeof run} [execute]
 * @returns {string}
 */
export function readRemoteTagSha(tag, execute = run) {
    const payload = parseJson(execute('gh', ['api', `${API}/git/ref/tags/${tag}`]), `GitHub tag ref ${tag}`);
    if (!isPlainObject(payload) || !isPlainObject(payload.object)) {
        throw new Error(`Unexpected GitHub tag ref payload for ${tag}`);
    }
    if (payload.ref !== undefined && payload.ref !== `refs/tags/${tag}`) {
        throw new Error(`Unexpected GitHub ref name for ${tag}: ${String(payload.ref)}`);
    }
    if (payload.object.type !== 'commit' || typeof payload.object.sha !== 'string' || !SHA_RE.test(payload.object.sha)) {
        throw new Error(`GitHub tag ${tag} does not point directly to a commit SHA`);
    }
    return payload.object.sha;
}

/** @param {unknown} value @param {string} label @returns {INextReleaseFile} */
function parseManifestFile(value, label) {
    if (!isPlainObject(value)) {
        throw new Error(`Invalid ${label} entry`);
    }
    const keys = Object.keys(value).sort(compareStrings);
    if (keys.join(',') !== 'digest,name,size') {
        throw new Error(`Unexpected keys in ${label} entry`);
    }
    const { name, size, digest } = value;
    if (typeof name !== 'string' || !name || !isPositiveInt(size) || typeof digest !== 'string' || !SHA256_DIGEST_RE.test(digest)) {
        throw new Error(`Malformed ${label} entry`);
    }
    return { name, size, digest };
}

/**
 * Parses and validates the JSON manifest uploaded as artifact `next-release-<version>`.
 * @param {string} raw
 * @param {TProduct} [product]
 * @returns {INextReleaseManifest}
 */
export function parseNextManifest(raw, product = 'next') {
    const parsed = parseJson(raw, 'Next release manifest');
    if (!isPlainObject(parsed)) {
        throw new Error('Next release manifest must be a JSON object');
    }
    const keys = Object.keys(parsed).sort(compareStrings);
    const platforms = product === 'native' ? parsed.platforms : 'all';
    if (platforms !== 'mac' && platforms !== 'all') {
        throw new Error('Unknown native Nightly platforms');
    }
    if (keys.join(',') !== (product === 'native' ? 'files,platforms,releaseId,sha,tag,version' : 'files,releaseId,sha,tag,version')) {
        throw new Error('Unexpected keys in Next release manifest');
    }
    if (typeof parsed.version !== 'string') {
        throw new Error('Invalid version in Next release manifest');
    }
    const { version, tag } = parseNextVersion(parsed.version, product);
    if (parsed.tag !== tag) {
        throw new Error(`Next release manifest tag ${String(parsed.tag)} does not match ${tag}`);
    }
    if (typeof parsed.sha !== 'string' || !SHA_RE.test(parsed.sha)) {
        throw new Error('Invalid commit SHA in Next release manifest');
    }
    if (!isPositiveInt(parsed.releaseId)) {
        throw new Error('Invalid releaseId in Next release manifest');
    }
    if (!Array.isArray(parsed.files)) {
        throw new Error('Next release manifest files must be an array');
    }
    const files = parsed.files
        .map((entry) => parseManifestFile(entry, 'Next release manifest file'))
        .sort((a, b) => compareStrings(a.name, b.name));
    assert.deepEqual(
        files.map((file) => file.name),
        expectedNextAssetNames(version, product, platforms),
        'Next release manifest asset names do not match nativeInstallerNames',
    );
    return { tag, platforms, sha: parsed.sha, version, releaseId: parsed.releaseId, files };
}

/**
 * Shared verifier for both draft and published Next releases.
 * Confirms release ID, tag, draft/prerelease flags, all nine uploaded assets
 * (name, size, sha256 digest, state=uploaded) against nativeInstallerNames,
 * and the remote Git tag commit SHA.
 * @param {{
 *   execute?: typeof run,
 *   tag: string,
 *   sha: string,
 *   version: string,
 *   releaseId: number,
 *   files: INextReleaseFile[],
 *   draft: boolean,
 *   product?: TProduct,
 *   platforms?: TPlatforms,
 * }} params
 */
export function verifyNextRelease({ execute = run, tag, sha, version, releaseId, files, draft, product = 'next', platforms = 'all' }) {
    const expected = parseNextVersion(version, product);
    assert.equal(tag, expected.tag, 'Next release tag mismatch');
    assert.match(sha, SHA_RE, 'Invalid Next release commit SHA');
    assert.ok(isPositiveInt(releaseId), 'Invalid Next release ID');
    assert.equal(typeof draft, 'boolean', 'Expected boolean draft state');

    const expectedFiles = files
        .map((file) => parseManifestFile(file, 'expected Next asset'))
        .sort((a, b) => compareStrings(a.name, b.name));
    assert.deepEqual(
        expectedFiles.map((file) => file.name),
        expectedNextAssetNames(version, product, platforms),
        'Expected Next asset names do not match nativeInstallerNames',
    );

    const remoteRaw = execute('gh', ['api', `${API}/releases/${releaseId}`]);
    assertReleaseRecordSize(`GitHub release ${releaseId} record`, remoteRaw);
    const remote = parseJson(remoteRaw, `GitHub release ${releaseId}`);
    if (
        !isPlainObject(remote) ||
        !isPositiveInt(remote.id) ||
        typeof remote.tag_name !== 'string' ||
        typeof remote.draft !== 'boolean' ||
        typeof remote.prerelease !== 'boolean' ||
        !Array.isArray(remote.assets)
    ) {
        throw new Error(`Unexpected GitHub release payload for ${tag}`);
    }

    if (product === 'native') {
        assert.equal(remote.target_commitish, sha, 'Native Nightly draft targets another commit');
    }
    const remoteAssets = remote.assets
        .map((asset) => {
            if (
                !isPlainObject(asset) ||
                typeof asset.name !== 'string' ||
                !isPositiveInt(asset.size) ||
                (asset.digest !== null && typeof asset.digest !== 'string') ||
                typeof asset.state !== 'string'
            ) {
                throw new Error(`Unexpected GitHub release asset payload for ${tag}`);
            }
            return { name: asset.name, size: asset.size, digest: asset.digest, state: asset.state };
        })
        .sort((a, b) => compareStrings(a.name, b.name));

    assert.deepEqual(
        {
            id: remote.id,
            tag_name: remote.tag_name,
            draft: remote.draft,
            prerelease: remote.prerelease,
            assets: remoteAssets,
        },
        {
            id: releaseId,
            tag_name: tag,
            draft,
            prerelease: true,
            assets: expectedFiles.map((file) => ({ ...file, state: 'uploaded' })),
        },
        'Unexpected Next release or asset digest',
    );
    assert.equal(readRemoteTagSha(tag, execute), sha, 'Next tag moved');
}

/**
 * @param {typeof run} execute
 * @param {TProduct} product
 * @param {string} currentRun
 * @param {string} [ignoredTag]
 */
function inventory(execute, product, currentRun, ignoredTag = '') {
    execute('git', ['fetch', '--tags', 'origin', 'main']);
    const { lastTag } = readLatestStableTag(execute);
    if (!lastTag) {
        throw new Error('No release version to base Next on');
    }
    const base = bumpReleaseVersion(releaseVersionParts(lastTag), 'patch');
    const title = titles[product];
    const allTags = execute('git', ['tag', '--list', product + '-v*'])
        .split('\n')
        .filter(Boolean);
    const tags = ignoredTag ? allTags.filter((tag) => tag !== ignoredTag) : allTags;
    // A draft may have no Git ref. Also reserve failed signing attempts, even if
    // no draft was created. Only the first dispatch can use a given version.
    const releases = execute('gh', [
        'api',
        '--paginate',
        `${API}/releases?per_page=100`,
        '--jq',
        `.[] | select(.tag_name | startswith("${product}-v")) | .tag_name`,
    ]).split('\n');
    const attempts = execute('gh', [
        'api',
        '--paginate',
        `${API}/actions/workflows/release.yml/runs?per_page=100`,
        '--jq',
        `.workflow_runs[] | select(.event == "workflow_dispatch" and .head_branch == "main" and (.display_title | startswith("${title} v"))) | [.id, .display_title[${title.length + 1}:]] | @tsv`,
    ]);
    const used = new Set([...tags, ...releases, ...withdrawnTags()]);
    for (const row of attempts.split('\n').filter(Boolean)) {
        const [id, tag] = row.split('\t');
        if (!id || !/^[1-9]\d*$/u.test(id) || !tag) {
            throw new Error('Malformed Next reservation');
        }
        if (!currentRun || BigInt(id) < BigInt(currentRun)) {
            used.add(product + '-' + tag);
        }
    }
    return { base, lastTag, allTags, tags, used };
}

/** @param {string} base @param {string} day @param {Iterable<string>} used @param {TProduct} [product] */
export function nextVersion(base, day, used, product = 'next') {
    const prefix = 'v' + base + '-nightly.' + day + '.';
    let sequence = 1;
    for (const name of used) {
        if (!name.startsWith(product + '-v')) {
            continue;
        }
        const tag = name.slice(product.length + 1);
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
 *   product?: TProduct,
 * }} [options]
 */
export function planNext({ execute = run, date = new Date(), candidate, product = 'next', allowReservedTag = false } = {}) {
    if (!candidate) {
        assertNoReleaseInFlight({ runCommand: execute, channel: 'nightly' });
    } else if (!/^[1-9]\d*$/u.test(candidate.runId) || !SHA_RE.test(candidate.sha)) {
        throw new Error('Expected a hosted Next candidate');
    }
    const candidateTag = candidate && allowReservedTag ? product + '-v' + candidate.version : '';
    const { base, lastTag, allTags, tags, used } = inventory(execute, product, candidate?.runId ?? '', candidateTag);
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
    const offset = product.length + 1;
    const previous = tags
        .filter((tag) => parseNightlyTag(tag.slice(offset)))
        .sort((a, b) => compareSemverTags(b.slice(offset), a.slice(offset)))[0];
    if (previous) {
        requireAncestor(previous, sha, execute);
    }
    const today = date.toISOString().slice(0, 10).replaceAll('-', '');
    const day = candidate ? parseNightlyTag('v' + candidate.version)?.date : today;
    if (!day || day > today) {
        throw new Error('Invalid Next release date');
    }
    const version = nextVersion(base, day, used, product);
    if (candidate && candidate.version !== version) {
        throw new Error('Unexpected or already reserved Next version. Expected ' + version);
    }
    // A native Nightly stays private until publish verifies the same commit's push CI.
    const ci = product === 'native' ? undefined : requireGreenPush(sha, execute).id;
    return { sha, version, tag: product + '-v' + version, ci };
}

/**
 * Lists open PRs targeting `main` that touch `.github/` and have auto-merge
 * enabled, so `cut-next.mjs --build` can warn the operator before dispatch
 * (already-green PRs will not re-run the `Publication Policy` guard).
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
    const prs = parseJson(payload, 'open PR list');
    if (!Array.isArray(prs)) {
        return [];
    }
    return prs
        .filter(
            (pr) =>
                isPlainObject(pr) &&
                pr.autoMergeRequest != null &&
                Array.isArray(pr.files) &&
                pr.files.some((file) => isPlainObject(file) && typeof file.path === 'string' && file.path.startsWith('.github/')),
        )
        .map((pr) => ({ number: Number(pr.number), url: String(pr.url ?? '') }));
}

export { assertNoLiveReleaseInFlight };

/**
 * Parses a GitHub workflow runs response array.
 * @param {string} raw
 * @param {string} label
 */
function parseWorkflowRuns(raw, label) {
    const payload = parseJson(raw, label);
    if (!isPlainObject(payload) || !Array.isArray(payload.workflow_runs)) {
        throw new Error(`Unexpected GitHub API response while listing ${label}`);
    }
    return payload.workflow_runs.map((item) => {
        if (!isPlainObject(item) || !isPositiveInt(item.id)) {
            throw new Error(`Malformed workflow run entry in ${label}`);
        }
        return {
            id: item.id,
            status: typeof item.status === 'string' ? item.status : '',
            conclusion: typeof item.conclusion === 'string' ? item.conclusion : null,
            head_branch: typeof item.head_branch === 'string' ? item.head_branch : '',
            head_sha: typeof item.head_sha === 'string' ? item.head_sha : '',
            event: typeof item.event === 'string' ? item.event : '',
            display_title: typeof item.display_title === 'string' ? item.display_title : '',
            path: typeof item.path === 'string' ? item.path : '',
            html_url: typeof item.html_url === 'string' ? item.html_url : '',
            run_number: typeof item.run_number === 'number' ? item.run_number : 0,
        };
    });
}

/**
 * Parses a GitHub workflow run jobs response array.
 * @param {string} raw
 * @param {string} label
 */
function parseWorkflowJobs(raw, label) {
    const payload = parseJson(raw, label);
    if (!isPlainObject(payload) || !Array.isArray(payload.jobs)) {
        throw new Error(`Unexpected GitHub API response while reading ${label}`);
    }
    return payload.jobs.map((item) => {
        if (!isPlainObject(item) || typeof item.name !== 'string' || typeof item.status !== 'string') {
            throw new Error(`Malformed job entry in ${label}`);
        }
        return {
            id: isPositiveInt(item.id) ? item.id : 0,
            name: item.name,
            status: item.status,
            conclusion: typeof item.conclusion === 'string' ? item.conclusion : null,
        };
    });
}

/**
 * Lists `platform-breakpoint.yml` runs on `main` for exact `sha`, newest first.
 * @param {string} sha
 * @param {typeof run} runCommand
 */
function listBreakpointRunsForSha(sha, runCommand) {
    const payload = runCommand('gh', [
        'api',
        '-H',
        'Accept: application/vnd.github+json',
        `${API}/actions/workflows/${BREAKPOINT_WORKFLOW}/runs?head_sha=${sha}&branch=main&per_page=20`,
    ]);
    return parseWorkflowRuns(payload, 'platform-breakpoint runs')
        .filter((item) => item.head_branch === 'main' && item.head_sha === sha)
        .sort((left, right) => (right.run_number || right.id) - (left.run_number || left.id));
}

/**
 * Reads all jobs of a `platform-breakpoint.yml` run.
 * @param {number} runId
 * @param {typeof run} runCommand
 */
function readBreakpointJobs(runId, runCommand) {
    return parseWorkflowJobs(
        runCommand('gh', ['api', '-H', 'Accept: application/vnd.github+json', `${API}/actions/runs/${runId}/jobs?per_page=100`]),
        'platform-breakpoint jobs',
    );
}

/** @param {ReturnType<typeof parseWorkflowJobs>} jobs */
function isFullBreakpointGreen(jobs) {
    const gate = jobs.find((item) => item.name === BREAKPOINT_GATE_JOB_NAME);
    return gate?.status === 'completed' && gate.conclusion === 'success' && jobs.every((item) => item.conclusion !== 'skipped');
}

/**
 * Starts `platform-breakpoint.yml` on `main` for `sha` if none is already green
 * or running, and returns immediately without waiting for completion.
 * @param {{
 *   runCommand?: typeof run | undefined,
 *   sha: string,
 *   platform?: TPlatforms | undefined,
 *   stderr?: {write: (chunk: string) => unknown} | undefined,
 * }} options
 */
export function startPlatformBreakpointIfNeeded({
    runCommand = run,
    sha,
    platform = 'all',
    stderr = { write: (chunk) => process.stderr.write(chunk) },
}) {
    const runs = listBreakpointRunsForSha(sha, runCommand);
    for (const candidate of runs) {
        if (candidate.status !== 'completed') {
            continue;
        }
        if (platform === 'mac') {
            if (hasMacEvidence(readBreakpointJobs(candidate.id, runCommand))) {
                stderr.write(`Reusing green macOS platform-breakpoint run ${candidate.id} for ${sha}.\n`);
                return { breakpointRunId: candidate.id, breakpointUrl: candidate.html_url, breakpointStatus: 'green' };
            }
        } else if (candidate.conclusion === 'success' && isFullBreakpointGreen(readBreakpointJobs(candidate.id, runCommand))) {
            stderr.write(`Reusing green platform-breakpoint run ${candidate.id} for ${sha}.\n`);
            return { breakpointRunId: candidate.id, breakpointUrl: candidate.html_url, breakpointStatus: 'green' };
        }
    }
    const active = runs.find(
        (candidate) =>
            ACTIVE_RELEASE_RUN_STATUSES.has(candidate.status) &&
            (platform === 'mac' || readBreakpointJobs(candidate.id, runCommand).every((job) => job.conclusion !== 'skipped')),
    );
    if (active) {
        stderr.write(`Platform breakpoint run ${active.id} is already running for ${sha}.\n`);
        return { breakpointRunId: active.id, breakpointUrl: active.html_url, breakpointStatus: 'running' };
    }
    stderr.write(`Starting ${BREAKPOINT_WORKFLOW} (${platform}) on main for candidate ${sha} (runs in parallel with release build)...\n`);
    runCommand('gh', ['workflow', 'run', BREAKPOINT_WORKFLOW, '--ref', 'main', ...(platform === 'mac' ? ['-f', 'platform=mac'] : [])]);
    return { breakpointStatus: 'dispatched' };
}

/**
 * Requires a completed full green `platform-breakpoint.yml` run on `main` for exact `sha`
 * with a green `breakpoint_ok` job and no skipped platform jobs.
 * @param {string} sha
 * @param {typeof run} [runCommand]
 */
export function requireGreenBreakpoint(sha, runCommand = run) {
    const runs = listBreakpointRunsForSha(sha, runCommand);
    for (const candidate of runs) {
        if (candidate.status === 'completed' && candidate.conclusion === 'success') {
            if (isFullBreakpointGreen(readBreakpointJobs(candidate.id, runCommand))) {
                return candidate;
            }
        }
    }
    throw new Error(`No green ${BREAKPOINT_WORKFLOW} ${BREAKPOINT_GATE_JOB_NAME} run on main for ${sha}`);
}

// The breakpoint jobs with macOS Clippy, package dry-run and all desktop tests.
const MAC_EVIDENCE_JOB_NAMES = [
    'Desktop Native & Package Dry-Run (macOS)',
    ...[1, 2, 3].map((part) => `Desktop Native Tests (macOS, part-${part})`),
];
/** @param {ReturnType<typeof parseWorkflowJobs>} jobs */
const hasMacEvidence = (jobs) =>
    MAC_EVIDENCE_JOB_NAMES.every((name) => jobs.some((job) => job.name === name && job.conclusion === 'success'));
const RUST_TEST_JOB_RE = /^(?:Desktop (?:Native|Engine)\b|Rust \()/u;
// release.yml runs it on the signed package beside the draft. GitHub adds the matrix values to the name.
const MAC_CHECK_JOB_NAME = 'Start, open and save in the signed Nightly';
const SAVE_JOB_RE = /^(?:Native PDF Save Integration|Windows Atomic PDF Replacement)$/u;
// Saving and recovery code is mostly shared, so its tests count on every system.
const SAVE_TEST_RE = /(?:^|::| )(?:store|workspace|output)::|sav(?:e|ing)|recover|draft|checkpoint|restor|publication|atomic/iu;
const BOOKKEEPING_JOB_RE = /^(?:gates_ok|breakpoint_ok|Select Breakpoint Lanes|Sync )/u;

/** @param {number} jobId */
function readJobLog(jobId) {
    // Test logs exceed the default 1 MiB output limit.
    return execFileSync('gh', ['api', `${API}/actions/jobs/${jobId}/logs`], {
        encoding: 'utf8',
        maxBuffer: 256 * 1024 * 1024,
        stdio: ['ignore', 'pipe', 'pipe'],
    });
}

/**
 * Names the Rust tests that a libtest or cargo-nextest log reports as failed.
 * `stopped` means that the names may be incomplete: a test program crashed, or
 * the log counts more failures than it names. `unfinished` says how many tests
 * nextest ran before it stopped at a failure.
 * @param {string} log
 */
export function readFailedTests(log) {
    const failed = new Set();
    let nextest = false;
    let stopped = /process didn't exit successfully: .*\((?:signal|exit code: 0x)/u.test(log);
    let unfinished = '';
    let started = false;
    /** @type {Set<string>} */
    const nextestFailed = new Set();
    /** @type {string[] | null} */
    let listed = null;
    for (const raw of log.split('\n')) {
        const line = stripVTControlCharacters(raw)
            .replace(/^(?:.*\t)?\uFEFF?\d{4}-\d\d-\d\dT[\d:.]+Z ?/u, '')
            .trim();
        started ||= /^running [1-9]\d* tests?$/u.test(line);
        // Parallel tests can print between the name and its verdict, so the last name on the line owns it.
        const verdict = /.*\btest (\S+)(?: - should panic)? \.\.\. FAILED$/u.exec(line);
        if (verdict) {
            failed.add(verdict[1]);
        }
        // The list before the result is complete, also when a verdict was torn from its name.
        if (line === 'failures:') {
            listed = [];
        } else if (listed && /^[\w:]+$/u.test(line)) {
            listed.push(line);
        }
        const result = /^test result: (?:ok|FAILED)\. \d+ passed; (\d+) failed;/u.exec(line);
        if (result) {
            const names = listed ?? [];
            stopped ||= names.length < Number(result[1]);
            if (Number(result[1]) > 0) {
                names.forEach((name) => failed.add(name));
            }
            listed = null;
        }
        nextest ||= /^Starting \d+ tests? across /u.test(line);
        const status =
            /^(?:TRY \d+ )?(?:FAIL|SIG[A-Z0-9]+|ABORT|TIMEOUT|LEAK-FAIL|XFAIL)\s+\[[^\]]*\]\s+(?:\([^)]*\)\s+)?(\S+)\s+(\S+)$/u.exec(line);
        if (status) {
            nextestFailed.add(`${status[1]} ${status[2]}`);
            // Nextest repeats the test's own libtest output.
            failed.delete(status[2]);
        }
        const summary = /^Summary \[[^\]]*\]\s+(\d+)(?:\/(\d+))? tests? run: (.*)$/u.exec(line);
        if (summary) {
            nextest = false;
            const count = [...(summary[3] ?? '').matchAll(/(\d+) (?:exec failed|failed|timed out)/gu)].reduce(
                (sum, match) => sum + Number(match[1]),
                0,
            );
            stopped ||= nextestFailed.size < count;
            if (summary[2] && summary[1] !== summary[2]) {
                unfinished = `${summary[1]} of ${summary[2]} tests ran`;
            }
        }
    }
    for (const name of nextestFailed) {
        failed.delete(name.slice(name.indexOf(' ') + 1));
        failed.add(name);
    }
    // Nextest that started and printed no summary was killed.
    stopped ||= nextest || (failed.size === 0 && started);
    return { failed: [...failed].sort(compareStrings), stopped, unfinished };
}

/**
 * The publication gate of a Mac-only native Nightly. Publishing needs:
 *   1. The signed start/open/save check in `release.yml` (`buildRunId`).
 *   2. The macOS jobs of `platform-breakpoint.yml` on `main` for `sha`.
 *   3. The Linux gate (`gates_ok`, including `Desktop Engine Tests (Linux)` when
 *      desktop or engine sources changed) of `ci.yml` push CI on `main` for `sha`.
 * A save or recovery failure blocks on every system. All other red or skipped
 * lanes are returned as release notes.
 * @param {string} sha
 * @param {number} buildRunId
 * @param {typeof run} runCommand
 * @param {(jobId: number) => string} [readLog]
 */
export function requireMacNightlyEvidence(sha, buildRunId, runCommand, readLog = readJobLog) {
    /** @param {number} runId @param {string} label */
    const readJobs = (runId, label) =>
        parseWorkflowJobs(
            runCommand('gh', ['api', '-H', 'Accept: application/vnd.github+json', `${API}/actions/runs/${runId}/jobs?per_page=100`]),
            label,
        );
    if (!readJobs(buildRunId, 'build jobs').some((job) => job.name.startsWith(MAC_CHECK_JOB_NAME) && job.conclusion === 'success')) {
        throw new Error(`Build run ${buildRunId} has no green job '${MAC_CHECK_JOB_NAME}'`);
    }
    const breakpointJobs = listBreakpointRunsForSha(sha, runCommand)
        .map((item) => readJobs(item.id, 'platform-breakpoint jobs'))
        .find(hasMacEvidence);
    if (!breakpointJobs) {
        throw new Error(`No green ${BREAKPOINT_WORKFLOW} jobs '${MAC_EVIDENCE_JOB_NAMES.join("', '")}' on main for ${sha}`);
    }
    const push = parseWorkflowRuns(
        runCommand('gh', [
            'api',
            '-H',
            'Accept: application/vnd.github+json',
            `${API}/actions/workflows/ci.yml/runs?head_sha=${sha}&branch=main&event=push&per_page=20`,
        ]),
        'push CI runs',
    )
        .filter((item) => item.head_branch === 'main' && item.head_sha === sha && item.event === 'push')
        .sort((left, right) => right.id - left.id)[0];
    const pushJobs = push ? readJobs(push.id, 'push CI jobs') : [];
    if (!pushJobs.some((job) => job.name === 'gates_ok' && job.conclusion === 'success')) {
        throw new Error(`No green push CI job 'gates_ok' on main for ${sha}`);
    }

    /** @type {string[]} */
    const failures = [];
    /** @type {string[]} */
    const missing = [];
    /** @type {string[]} */
    const blockers = [];
    for (const job of [...breakpointJobs, ...pushJobs]) {
        if (BOOKKEEPING_JOB_RE.test(job.name) || job.conclusion === 'success') {
            continue;
        }
        if (job.status !== 'completed' || job.conclusion === 'cancelled' || job.conclusion === 'skipped') {
            missing.push(job.name);
            continue;
        }
        const { failed, stopped, unfinished } = readFailedTests(readLog(job.id));
        const names = failed.length > 0 ? `: ${failed.join(', ')}` : '';
        failures.push(job.name + names + (unfinished && ` (${unfinished})`));
        if (SAVE_JOB_RE.test(job.name)) {
            blockers.push(job.name);
        }
        if (stopped && RUST_TEST_JOB_RE.test(job.name)) {
            blockers.push(`${job.name}: its tests crashed, or failed without naming every test`);
        }
        blockers.push(...failed.filter((name) => SAVE_TEST_RE.test(name)).map((name) => `${job.name}: ${name}`));
    }
    if (blockers.length > 0) {
        throw new Error(`Save or recovery checks are not green for ${sha}:\n${[...new Set(blockers)].join('\n')}`);
    }
    /** @param {string} title @param {string[]} items */
    const section = (title, items) =>
        items.length === 0 ? '' : `\n\n${title}\n${[...new Set(items)].map((item) => `- ${item}`).join('\n')}`;
    return `Checked on this commit: Linux gate and Linux engine tests, macOS desktop tests and package dry-run, and starting, opening and saving in the signed app.${section('Failed on this commit:', failures)}${section('Not run on this commit:', missing)}`;
}

/**
 * Polls `release.yml` until both the dispatched Next run's validation gate
 * (`Validate release target and credentials`) and tag reservation job
 * (`Reserve EVB Viewer Next tag`) succeed.
 * @param {{
 *   runCommand?: typeof run | undefined,
 *   product?: TProduct,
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
    product = 'next',
    runCommand = run,
    version,
    sha,
    pollIntervalMs = DEFAULT_WAIT_POLL_MS,
    timeoutMs = DEFAULT_GATE_TIMEOUT_MS,
    nowFn = Date.now,
    sleepFn = (milliseconds) => delay(milliseconds),
    stderr = { write: (chunk) => process.stderr.write(chunk) },
}) {
    const expectedTitle = titles[product] + ' v' + version;
    const startedAt = nowFn();
    /** @type {{id: number, html_url: string} | null} */
    let releaseRun = null;

    while (true) {
        if (!releaseRun) {
            const payload = runCommand('gh', [
                'api',
                '-H',
                'Accept: application/vnd.github+json',
                `${API}/actions/workflows/release.yml/runs?event=workflow_dispatch&branch=main&per_page=20`,
            ]);
            const runs = parseWorkflowRuns(payload, 'dispatched Next release runs');
            const match = runs
                .filter((item) => item.head_sha === sha && item.display_title === expectedTitle)
                .sort((left, right) => left.id - right.id)
                .at(-1);
            if (match) {
                releaseRun = { id: match.id, html_url: match.html_url };
                stderr.write(`Dispatched ${titles[product]} release run ${releaseRun.id} (${releaseRun.html_url || expectedTitle}).\n`);
            }
        }

        if (releaseRun) {
            const jobsPayload = runCommand('gh', [
                'api',
                '-H',
                'Accept: application/vnd.github+json',
                `${API}/actions/runs/${releaseRun.id}/jobs?per_page=100`,
            ]);
            const jobs = parseWorkflowJobs(jobsPayload, 'Next release jobs');
            const gateJob = jobs.find((item) => item.name === VALIDATE_JOB_NAME);
            if (gateJob?.status === 'completed' && gateJob.conclusion !== 'success') {
                throw new Error(`Next release run ${releaseRun.id} validation gate concluded '${gateJob.conclusion ?? 'unknown'}'.`);
            }
            const reserveJob = jobs.find((item) => item.name === `Reserve ${products[product]} tag`);
            if (gateJob?.status === 'completed' && gateJob.conclusion === 'success' && reserveJob?.status === 'completed') {
                if (reserveJob.conclusion !== 'success') {
                    throw new Error(
                        `Next release run ${releaseRun.id} tag reservation job concluded '${reserveJob.conclusion ?? 'unknown'}'.`,
                    );
                }
                return {
                    releaseRunId: releaseRun.id,
                    releaseUrl: releaseRun.html_url,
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
 * Polls `release.yml` until `Verify and draft EVB Viewer Next` (`draft_next`)
 * succeeds, failing fast if any required job fails or cancels. Used as Phase 2
 * of the two-phase Next freeze so `.github/` changes stay frozen until the
 * draft release is created and verified.
 * @param {{
 *   runCommand?: typeof run | undefined,
 *   product?: TProduct,
 *   releaseRunId: number,
 *   releaseUrl?: string | undefined,
 *   pollIntervalMs?: number | undefined,
 *   timeoutMs?: number | undefined,
 *   nowFn?: (() => number) | undefined,
 *   sleepFn?: ((milliseconds: number) => Promise<unknown>) | undefined,
 *   stderr?: {write: (chunk: string) => unknown} | undefined,
 * }} options
 */
export async function waitForNextDraft({
    product = 'next',
    runCommand = run,
    releaseRunId,
    releaseUrl = '',
    pollIntervalMs = DEFAULT_WAIT_POLL_MS,
    timeoutMs = DEFAULT_DRAFT_TIMEOUT_MS,
    nowFn = Date.now,
    sleepFn = (milliseconds) => delay(milliseconds),
    stderr = { write: (chunk) => process.stderr.write(chunk) },
}) {
    const startedAt = nowFn();
    const draftJobName = `Verify and draft ${products[product]}`;
    const runLabel = `${titles[product]} release run ${releaseRunId}${releaseUrl ? ` (${releaseUrl})` : ''}`;

    while (true) {
        /** @type {Array<{name: string, status: string, conclusion: string | null}>} */
        let jobs = [];
        let pollFailed = false;
        try {
            const jobsPayload = runCommand('gh', [
                'api',
                '-H',
                'Accept: application/vnd.github+json',
                `${API}/actions/runs/${releaseRunId}/jobs?per_page=100`,
            ]);
            jobs = parseWorkflowJobs(jobsPayload, 'Next release jobs');
        } catch (error) {
            if (!isTransientGitHubCliError(error)) {
                throw error;
            }
            pollFailed = true;
            stderr.write(`Transient GitHub API error polling ${runLabel}; retrying...\n`);
        }

        if (!pollFailed) {
            const draftJob = jobs.find((item) => item.name === draftJobName);
            if (draftJob?.status === 'completed') {
                if (draftJob.conclusion === 'success') {
                    return {
                        draftConclusion: 'success',
                        draftReady: true,
                    };
                }
                throw new Error(`${runLabel} draft job (${draftJobName}) concluded '${draftJob.conclusion ?? 'unknown'}'.`);
            }

            const failedJob = jobs.find(
                (item) =>
                    item.status === 'completed' &&
                    item.conclusion != null &&
                    item.conclusion !== 'success' &&
                    item.conclusion !== 'skipped',
            );
            if (failedJob) {
                throw new Error(`${runLabel} job '${failedJob.name}' concluded '${failedJob.conclusion}' before draft.`);
            }

            if (jobs.length > 0 && !draftJob && jobs.every((item) => item.status === 'completed')) {
                try {
                    const runPayload = runCommand('gh', [
                        'api',
                        '-H',
                        'Accept: application/vnd.github+json',
                        `${API}/actions/runs/${releaseRunId}`,
                    ]);
                    const runInfo = parseJson(runPayload, 'Next release run status');
                    if (isPlainObject(runInfo) && runInfo.status === 'completed') {
                        throw new Error(
                            `${runLabel} completed with conclusion '${String(runInfo.conclusion ?? 'unknown')}' without running ${draftJobName}.`,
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
            throw new Error(`${runLabel} draft job (${draftJobName}) did not complete within ${Math.round(timeoutMs / 60_000)}m.`);
        }
        await sleepFn(pollIntervalMs);
    }
}

/**
 * Waits for `origin/main` (or an explicit pinned head SHA) to obtain a green
 * exact-SHA `ci.yml` `gates_ok` push verdict, verifies `origin/main` did not
 * move, runs `planNext()`, starts `platform-breakpoint.yml` in parallel if
 * none is green or running on that SHA, dispatches `release.yml`, and enforces
 * the two-phase Next freeze:
 * - Phase 1: once `Validate release target and credentials` and `Reserve EVB Viewer Next tag`
 *   succeed, prints `APP MERGES OK: ... .github/ changes stay frozen until the draft is ready.`
 * - Phase 2: waits until `Verify and draft EVB Viewer Next` (`draft_next`)
 *   succeeds, then prints `FREEZE OVER` (or throws non-zero on failure).
 * @param {{
 *   execute?: typeof run | undefined,
 *   date?: Date | undefined,
 *   targetSha?: string | undefined,
 *   product?: TProduct,
 *   platforms?: TPlatforms,
 *   pollIntervalMs?: number | undefined,
 *   gateTimeoutMs?: number | undefined,
 *   draftTimeoutMs?: number | undefined,
 *   nowFn?: (() => number) | undefined,
 *   sleepFn?: ((milliseconds: number) => Promise<unknown>) | undefined,
 *   stderr?: {write: (chunk: string) => unknown} | undefined,
 * }} [options]
 */
export async function buildNext({
    execute = run,
    date = new Date(),
    targetSha,
    product = 'next',
    platforms = 'mac',
    pollIntervalMs = DEFAULT_WAIT_POLL_MS,
    gateTimeoutMs = DEFAULT_GATE_TIMEOUT_MS,
    draftTimeoutMs = DEFAULT_DRAFT_TIMEOUT_MS,
    nowFn = Date.now,
    sleepFn = (milliseconds) => delay(milliseconds),
    stderr = { write: (chunk) => process.stderr.write(chunk) },
} = {}) {
    assertNoReleaseInFlight({ runCommand: execute, channel: 'nightly' });
    execute('git', ['fetch', '--tags', 'origin', 'main']);
    const headSha = execute('git', ['rev-parse', 'origin/main']);
    const sha = targetSha ?? headSha;
    if (!SHA_RE.test(sha)) {
        throw new Error('Expected a 40-character lowercase hex SHA for --sha');
    }
    if (sha !== headSha) {
        throw new Error(`origin/main is at ${headSha}, not requested candidate ${sha}; freeze main before cutting ${titles[product]}.`);
    }

    if (product === 'next') {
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
    }
    const plan = planNext({ execute, date, product });
    if (plan.sha !== sha) {
        throw new Error(`origin/main moved from ${sha} to ${plan.sha} during planning; aborting before dispatch.`);
    }

    /** @type {{breakpointRunId?: number, breakpointUrl?: string, breakpointStatus?: string}} */
    let breakpointInfo = {};
    let mode = /** @type {'desktop-focus' | 'full'} */ ('full');
    try {
        mode = resolvePolicyModeAtCommit(sha, execute);
    } catch {
        mode = 'full';
    }
    const releaseRequirements = selectReleaseGateRequirements('nightly-next', mode);
    if (releaseRequirements.requirePlatformBreakpoint) {
        breakpointInfo = startPlatformBreakpointIfNeeded({
            runCommand: execute,
            sha,
            platform: product === 'native' && platforms === 'mac' ? 'mac' : 'all',
            stderr,
        });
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
            `WARNING: Open PR(s) touching .github/ have auto-merge enabled (pause auto-merge so they cannot merge before the draft is ready): ${list}\n`,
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
        ...(product === 'native' ? ['native_nightly=true', '-f', 'platforms=' + platforms] : ['publish_next=true']),
        '-f',
        'candidate_sha=' + plan.sha,
        '-f',
        'version=' + plan.version,
    ]);

    const gate = await waitForNextValidationGate({
        product,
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
        `APP MERGES OK: ${plan.tag} validated and reserved on ${plan.sha} (release run ${gate.releaseRunId}); .github/ changes stay frozen until the draft is ready.\n`,
    );

    const draft = await waitForNextDraft({
        product,
        runCommand: execute,
        releaseRunId: gate.releaseRunId,
        releaseUrl: gate.releaseUrl,
        pollIntervalMs,
        timeoutMs: draftTimeoutMs,
        nowFn,
        sleepFn,
        stderr,
    });
    stderr.write(`FREEZE OVER: ${plan.tag} draft ready on ${plan.sha} (release run ${gate.releaseRunId}).\n`);
    return { ...plan, ...breakpointInfo, dispatched: true, appMergesOk: true, freezeOver: true, ...gate, ...draft };
}

/**
 * Lists all GitHub releases whose `tag_name` starts with `next-v`.
 * @param {typeof run} execute
 * @param {TProduct} product
 */
function readNextReleases(execute, product) {
    const raw = execute('gh', [
        'api',
        '--paginate',
        `${API}/releases?per_page=100`,
        '--jq',
        `.[] | select(.tag_name | startswith("${product}-v")) | {id, tag_name, draft, prerelease} | @json`,
    ]);
    return raw
        .split('\n')
        .filter(Boolean)
        .map((line) => {
            const item = parseJson(line, 'Next release inventory row');
            if (
                !isPlainObject(item) ||
                !isPositiveInt(item.id) ||
                typeof item.tag_name !== 'string' ||
                typeof item.draft !== 'boolean' ||
                typeof item.prerelease !== 'boolean'
            ) {
                throw new Error('Malformed GitHub Next release record');
            }
            return { id: item.id, tag_name: item.tag_name, draft: item.draft, prerelease: item.prerelease };
        });
}

/**
 * Merges withdrawn tags from environment and the repository variable
 * `NUXT_RELEASE_WITHDRAWN_TAGS` (404 means unset).
 * @param {typeof run} execute
 * @param {string} [envText]
 */
function readWithdrawnTags(execute, envText = process.env.NUXT_RELEASE_WITHDRAWN_TAGS ?? '') {
    const tags = withdrawnTags(envText);
    try {
        const raw = execute('gh', ['api', `${API}/actions/variables/NUXT_RELEASE_WITHDRAWN_TAGS`]);
        const parsed = parseJson(raw, 'NUXT_RELEASE_WITHDRAWN_TAGS variable');
        if (!isPlainObject(parsed) || typeof parsed.value !== 'string') {
            throw new Error('Unexpected GitHub variable payload for NUXT_RELEASE_WITHDRAWN_TAGS');
        }
        for (const tag of withdrawnTags(parsed.value)) {
            tags.add(tag);
        }
    } catch (error) {
        if (!isGitHubNotFoundError(error)) {
            throw error;
        }
    }
    return tags;
}

/**
 * Locates the unique successful `release.yml` `workflow_dispatch` build run on
 * `main` at `sha` for `Next v<version>`.
 * @param {string} version
 * @param {string} sha
 * @param {typeof run} execute
 * @param {TProduct} product
 */
function findNextBuildRun(version, sha, execute, product) {
    const expectedTitle = titles[product] + ' v' + version;
    const raw = execute('gh', [
        'api',
        '-H',
        'Accept: application/vnd.github+json',
        `${API}/actions/workflows/release.yml/runs?head_sha=${sha}&branch=main&event=workflow_dispatch&per_page=100`,
    ]);
    const matching = parseWorkflowRuns(raw, 'Next build runs').filter(
        (item) =>
            item.path === '.github/workflows/release.yml' &&
            item.event === 'workflow_dispatch' &&
            item.head_branch === 'main' &&
            item.head_sha === sha &&
            item.display_title === expectedTitle,
    );
    if (matching.length === 0) {
        throw new Error(`No release.yml workflow_dispatch run on main found for ${expectedTitle} at ${sha}`);
    }
    const successful = matching.filter((item) => item.status === 'completed' && item.conclusion === 'success');
    if (successful.length !== 1) {
        throw new Error(
            successful.length === 0
                ? `Build run for ${expectedTitle} at ${sha} did not succeed (saw ${matching.map((r) => `${r.id}:${r.status}/${r.conclusion ?? 'none'}`).join(', ')})`
                : `Expected one successful release.yml run for ${expectedTitle} at ${sha}, found ${successful.length}`,
        );
    }
    return successful[0];
}

/**
 * Downloads and validates the `next-release-<version>` JSON artifact produced
 * by `buildRunId`.
 * @param {number} buildRunId
 * @param {string} version
 * @param {typeof run} execute
 * @param {TProduct} [product]
 * @returns {INextReleaseManifest}
 */
function readNextBuildManifest(buildRunId, version, execute, product = 'next') {
    const artifactName = product + '-release-' + version;
    const rawArtifacts = execute('gh', [
        'api',
        '-H',
        'Accept: application/vnd.github+json',
        `${API}/actions/runs/${buildRunId}/artifacts?per_page=100`,
    ]);
    const parsed = parseJson(rawArtifacts, `artifacts for run ${buildRunId}`);
    if (!isPlainObject(parsed) || !Array.isArray(parsed.artifacts)) {
        throw new Error(`Unexpected GitHub API response while listing artifacts for run ${buildRunId}`);
    }
    const matches = parsed.artifacts.filter((item) => {
        if (!isPlainObject(item) || !isPositiveInt(item.id) || typeof item.name !== 'string' || typeof item.expired !== 'boolean') {
            throw new Error(`Malformed artifact entry on run ${buildRunId}`);
        }
        return item.name === artifactName && !item.expired;
    });
    if (matches.length !== 1) {
        throw new Error(`Expected one non-expired ${artifactName} artifact on run ${buildRunId}, found ${matches.length}`);
    }
    const dir = mkdtempSync(join(tmpdir(), 'evb-next-publish-'));
    try {
        execute('gh', ['run', 'download', String(buildRunId), '--name', artifactName, '--dir', dir]);
        const expectedFile = artifactName + '.json';
        const entries = readdirSync(dir);
        assert.deepEqual(entries, [expectedFile], `Unexpected contents in artifact ${artifactName}`);
        return parseNextManifest(readFileSync(join(dir, expectedFile), 'utf8'), product);
    } finally {
        rmSync(dir, { recursive: true, force: true });
    }
}

/**
 * Publishes an already-built Next draft release locally by flipping `draft=false`
 * after verifying every security, CI, breakpoint, inventory, and digest gate.
 * A second call on an already published version verifies it, makes no changes,
 * and reports that it is already published.
 * @param {string} version
 * @param {{
 *   execute?: typeof run | undefined,
 *   product?: TProduct,
 *   envText?: string | undefined,
 *   stderr?: {write: (chunk: string) => unknown} | undefined,
 *   readLog?: typeof readJobLog,
 * }} [options]
 */
export function publishNextRelease(
    version,
    {
        execute = run,
        product = 'next',
        envText = process.env.NUXT_RELEASE_WITHDRAWN_TAGS ?? '',
        stderr = { write: (chunk) => process.stderr.write(chunk) },
        readLog = readJobLog,
    } = {},
) {
    const { tag } = parseNextVersion(version, product);
    const withdrawn = readWithdrawnTags(execute, envText);
    if (withdrawn.has(tag)) {
        throw new Error(`Next release ${tag} is withdrawn and cannot be published`);
    }

    const sha = readRemoteTagSha(tag, execute);
    const nextReleases = readNextReleases(execute, product);
    const matches = nextReleases.filter((item) => item.tag_name === tag);
    if (matches.length !== 1) {
        throw new Error(`Expected exactly one GitHub release for ${tag}, found ${matches.length}`);
    }
    const release = matches[0];
    if (!release) {
        throw new Error(`Missing GitHub release for ${tag}`);
    }
    if (!release.prerelease) {
        throw new Error(`GitHub release ${tag} (id ${release.id}) is not a prerelease`);
    }

    const buildRun = findNextBuildRun(version, sha, execute, product);
    if (!buildRun) {
        throw new Error(`Missing build run for ${tag}`);
    }
    const manifest = readNextBuildManifest(buildRun.id, version, execute, product);
    if (manifest.tag !== tag || manifest.version !== version || manifest.sha !== sha || manifest.releaseId !== release.id) {
        throw new Error(
            `Manifest from run ${buildRun.id} does not match ${tag} (expected sha=${sha} releaseId=${release.id}, saw sha=${manifest.sha} releaseId=${manifest.releaseId})`,
        );
    }

    if (!release.draft) {
        verifyNextRelease({ execute, product, ...manifest, draft: false });
        stderr.write(`Next release ${tag} (release ${release.id}) is already published; no changes made.\n`);
        return {
            tag,
            version,
            sha,
            releaseId: release.id,
            buildRunId: buildRun.id,
            files: manifest.files,
            alreadyPublished: true,
            published: false,
        };
    }

    assertNoLiveReleaseInFlight({ runCommand: execute });

    for (const other of nextReleases) {
        if (other.draft) {
            continue;
        }
        const otherElectronShaped = other.tag_name.slice(product.length + 1);
        if (!parseNightlyTag(otherElectronShaped)) {
            continue;
        }
        if (compareSemverTags('v' + version, otherElectronShaped) <= 0) {
            throw new Error(`Next release ${tag} must be higher than already published ${other.tag_name}`);
        }
    }

    const macOnly = product === 'native' && manifest.platforms === 'mac';
    const notes = macOnly ? requireMacNightlyEvidence(sha, buildRun.id, execute, readLog) : '';
    if (!macOnly) {
        requireGreenPush(sha, execute);
        requireGreenBreakpoint(sha, execute);
    }
    verifyNextRelease({ execute, product, ...manifest, draft: true });

    execute('gh', [
        'api',
        '--method',
        'PATCH',
        `${API}/releases/${release.id}`,
        '-F',
        'draft=false',
        '-F',
        'prerelease=true',
        '-f',
        'make_latest=false',
        ...(notes ? ['-f', `body=${nightlyNotes('mac')}\n\n${notes}`] : []),
    ]);
    verifyNextRelease({ execute, product, ...manifest, draft: false });
    stderr.write(`Published ${tag} (release ${release.id}) on ${sha}.\n`);
    return {
        tag,
        version,
        sha,
        releaseId: release.id,
        buildRunId: buildRun.id,
        files: manifest.files,
        alreadyPublished: false,
        published: true,
    };
}

if (process.argv[1] && import.meta.url === pathToFileURL(process.argv[1]).href) {
    const argv = process.argv.slice(2);
    const product = argv[0] === '--native-nightly' ? 'native' : 'next';
    if (product === 'native') {
        argv.shift();
    }
    const [mode, arg1, arg2] = argv;
    if (mode === '--plan' && argv.length === 1) {
        console.log(JSON.stringify(planNext({ product })));
    } else if (mode === '--assert-no-live-release-in-flight' && argv.length === 1) {
        assertNoLiveReleaseInFlight();
    } else if (mode === '--assert-candidate' && arg1 && arg2 && argv.length === 3) {
        console.log(JSON.stringify(planNext({ product, candidate: { sha: arg1, version: arg2, runId: process.env.GITHUB_RUN_ID ?? '' } })));
    } else if (mode === '--build') {
        /** @type {string | undefined} */
        let targetSha;
        /** @type {TPlatforms} */
        let platforms = 'mac';
        if (argv.length === 3 && product === 'native' && arg1 === '--platforms' && (arg2 === 'mac' || arg2 === 'all')) {
            platforms = arg2;
        } else if (argv.length === 3 && arg1 === '--sha' && arg2) {
            targetSha = arg2;
        } else if (argv.length !== 1) {
            throw new Error(USAGE);
        }
        const result = await buildNext({ targetSha, product, platforms });
        console.log(JSON.stringify(result));
    } else if (mode === '--publish' && arg1 && argv.length === 2) {
        const result = publishNextRelease(arg1, { product });
        console.log(JSON.stringify(result));
    } else {
        throw new Error(USAGE);
    }
}
