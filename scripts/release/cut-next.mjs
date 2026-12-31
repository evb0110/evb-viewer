#!/usr/bin/env node
// Cut an EVB Viewer Nightly in the protected Nightly environment.
import assert from 'node:assert/strict';
import { mkdtempSync, readdirSync, readFileSync, rmSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { setTimeout as delay } from 'node:timers/promises';
import { pathToFileURL } from 'node:url';
import { assertNoReleaseInFlight, bumpReleaseVersion, readLatestStableTag, releaseVersionParts, run } from './cut-release.mjs';
import { isTransientGitHubCliError } from './github-workflow-run.mjs';
import { ACTIVE_RELEASE_RUN_STATUSES, assertNoLiveReleaseInFlight } from './live-release-freeze.mjs';
import { assertReleaseRecordSize } from './desktopReleaseFiles.mjs';
import { nativeInstallerNames, nativeTargets } from './nativeArtifacts.ts';
import { requireAncestor, withdrawnTags } from './nightly-releases.mjs';
import { compareSemverTags, parseNightlyTag } from './releaseTag.mjs';
import { requireNightlyCi, resolvePolicyModeAtCommit } from './wait-for-exact-sha-ci.mjs';
import { selectReleaseGateRequirements } from '../ci/lanes.ts';

const API = 'repos/{owner}/{repo}';
const VALIDATE_JOB_NAME = 'Validate release target and credentials';
/** @typedef {import('./nativeArtifacts.ts').TNativePlatforms} TPlatforms */
const BREAKPOINT_WORKFLOW = 'platform-breakpoint.yml';
const BREAKPOINT_GATE_JOB_NAME = 'breakpoint_ok';
const DEFAULT_WAIT_POLL_MS = 5_000;
const DEFAULT_GATE_TIMEOUT_MS = 10 * 60_000;
const DEFAULT_DRAFT_TIMEOUT_MS = 90 * 60_000;
const SHA_RE = /^[a-f0-9]{40}$/u;
const SHA256_DIGEST_RE = /^sha256:[a-f0-9]{64}$/u;
const USAGE =
    'Usage: node scripts/release/cut-next.mjs --assert-no-live-release-in-flight | --native-nightly (--plan | --assert-candidate <sha> <version> | --build [--sha <sha> | --platforms mac|all] | --publish <version>)';

/** @typedef {{name: string, size: number, digest: string}} INightlyReleaseFile */
/** @typedef {{tag: string, sha: string, version: string, releaseId: number, platforms: TPlatforms, files: INightlyReleaseFile[]}} INightlyReleaseManifest */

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

/** @param {string} version */
export function parseNightlyVersion(version) {
    const parsed = typeof version === 'string' ? parseNightlyTag('v' + version) : null;
    if (!parsed || parsed.baseVersion === '0.0.1') {
        throw new Error(`Invalid Nightly release version: ${version}`);
    }
    return { version, tag: 'native-v' + version };
}

/** @param {TPlatforms} platforms */
export function nightlyNotes(platforms) {
    const systems = platforms === 'mac' ? 'Apple silicon Macs' : 'macOS, Windows and Linux';
    return `Experimental build for ${systems}. Replaces EVB Viewer and shares its profile. Back up your work before installing.`;
}

/** @param {string} version @param {TPlatforms} [platforms] @returns {string[]} */
export function expectedNightlyAssetNames(version, platforms = 'all') {
    const names = [];
    for (const target of Object.values(nativeTargets(platforms))) {
        const { primary, other } = nativeInstallerNames(target, version, 'native-nightly');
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

/** @param {unknown} value @param {string} label @returns {INightlyReleaseFile} */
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
 * Parses and validates the JSON manifest uploaded as artifact `native-release-<version>`.
 * @param {string} raw
 * @returns {INightlyReleaseManifest}
 */
export function parseNightlyManifest(raw) {
    const parsed = parseJson(raw, 'Nightly release manifest');
    if (!isPlainObject(parsed)) {
        throw new Error('Nightly release manifest must be a JSON object');
    }
    const keys = Object.keys(parsed).sort(compareStrings);
    const platforms = parsed.platforms;
    if (platforms !== 'mac' && platforms !== 'all') {
        throw new Error('Unknown native Nightly platforms');
    }
    if (keys.join(',') !== 'files,platforms,releaseId,sha,tag,version') {
        throw new Error('Unexpected keys in Nightly release manifest');
    }
    if (typeof parsed.version !== 'string') {
        throw new Error('Invalid version in Nightly release manifest');
    }
    const { version, tag } = parseNightlyVersion(parsed.version);
    if (parsed.tag !== tag) {
        throw new Error(`Nightly release manifest tag ${String(parsed.tag)} does not match ${tag}`);
    }
    if (typeof parsed.sha !== 'string' || !SHA_RE.test(parsed.sha)) {
        throw new Error('Invalid commit SHA in Nightly release manifest');
    }
    if (!isPositiveInt(parsed.releaseId)) {
        throw new Error('Invalid releaseId in Nightly release manifest');
    }
    if (!Array.isArray(parsed.files)) {
        throw new Error('Nightly release manifest files must be an array');
    }
    const files = parsed.files
        .map((entry) => parseManifestFile(entry, 'Nightly release manifest file'))
        .sort((a, b) => compareStrings(a.name, b.name));
    assert.deepEqual(
        files.map((file) => file.name),
        expectedNightlyAssetNames(version, platforms),
        'Nightly release manifest asset names do not match nativeInstallerNames',
    );
    return { tag, platforms, sha: parsed.sha, version, releaseId: parsed.releaseId, files };
}

/**
 * Shared verifier for both draft and published Nightly releases.
 * Confirms release ID, tag, draft/prerelease flags, all nine uploaded assets
 * (name, size, sha256 digest, state=uploaded) against nativeInstallerNames,
 * and the remote Git tag commit SHA.
 * @param {{
 *   execute?: typeof run,
 *   tag: string,
 *   sha: string,
 *   version: string,
 *   releaseId: number,
 *   files: INightlyReleaseFile[],
 *   draft: boolean,
 *   platforms?: TPlatforms,
 * }} params
 */
export function verifyNightlyRelease({ execute = run, tag, sha, version, releaseId, files, draft, platforms = 'all' }) {
    const expected = parseNightlyVersion(version);
    assert.equal(tag, expected.tag, 'Nightly release tag mismatch');
    assert.match(sha, SHA_RE, 'Invalid Nightly release commit SHA');
    assert.ok(isPositiveInt(releaseId), 'Invalid Nightly release ID');
    assert.equal(typeof draft, 'boolean', 'Expected boolean draft state');

    const expectedFiles = files
        .map((file) => parseManifestFile(file, 'expected Nightly asset'))
        .sort((a, b) => compareStrings(a.name, b.name));
    assert.deepEqual(
        expectedFiles.map((file) => file.name),
        expectedNightlyAssetNames(version, platforms),
        'Expected Nightly asset names do not match nativeInstallerNames',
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

    assert.equal(remote.target_commitish, sha, 'Native Nightly draft targets another commit');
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
        'Unexpected Nightly release or asset digest',
    );
    assert.equal(readRemoteTagSha(tag, execute), sha, 'Nightly tag moved');
}

/**
 * @param {typeof run} execute
 * @param {string} currentRun
 * @param {string} [ignoredTag]
 */
function inventory(execute, currentRun, ignoredTag = '') {
    execute('git', ['fetch', '--tags', 'origin', 'main']);
    const { lastTag } = readLatestStableTag(execute);
    if (!lastTag) {
        throw new Error('No release version to base Nightly on');
    }
    const base = bumpReleaseVersion(releaseVersionParts(lastTag), 'patch');
    const title = 'Native Nightly';
    const allTags = execute('git', ['tag', '--list', 'native-v*']).split('\n').filter(Boolean);
    const tags = ignoredTag ? allTags.filter((tag) => tag !== ignoredTag) : allTags;
    // A draft may have no Git ref. Also reserve failed signing attempts, even if
    // no draft was created. Only the first dispatch can use a given version.
    const releases = execute('gh', [
        'api',
        '--paginate',
        `${API}/releases?per_page=100`,
        '--jq',
        `.[] | select(.tag_name | startswith("native-v")) | .tag_name`,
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
            throw new Error('Malformed Nightly reservation');
        }
        if (!currentRun || BigInt(id) < BigInt(currentRun)) {
            used.add('native-' + tag);
        }
    }
    return { base, lastTag, allTags, tags, used };
}

/** @param {string} base @param {string} day @param {Iterable<string>} used */
export function nextVersion(base, day, used) {
    const prefix = 'v' + base + '-nightly.' + day + '.';
    let sequence = 1;
    for (const name of used) {
        if (!name.startsWith('native-v')) {
            continue;
        }
        const tag = name.slice('native-'.length);
        const prior = parseNightlyTag(tag);
        if (!prior) {
            continue;
        }
        if (tag.startsWith(prefix)) {
            sequence = Math.max(sequence, prior.sequence + 1);
        } else if (compareSemverTags(tag, prefix + '1') >= 0) {
            throw new Error('Nightly release must be newer than ' + name);
        }
    }
    const tag = prefix + sequence;
    if (!parseNightlyTag(tag) || base === '0.0.1') {
        throw new Error('Invalid or exhausted Nightly release date');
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
export function planNightly({ execute = run, date = new Date(), candidate, allowReservedTag = false } = {}) {
    if (!candidate) {
        assertNoReleaseInFlight({ runCommand: execute, channel: 'nightly' });
    } else if (!/^[1-9]\d*$/u.test(candidate.runId) || !SHA_RE.test(candidate.sha)) {
        throw new Error('Expected a hosted Nightly candidate');
    }
    const candidateTag = candidate && allowReservedTag ? 'native-v' + candidate.version : '';
    const { base, lastTag, allTags, tags, used } = inventory(execute, candidate?.runId ?? '', candidateTag);
    const sha = candidate?.sha ?? execute('git', ['rev-parse', 'origin/main']);
    if (candidateTag && allTags.includes(candidateTag)) {
        const taggedSha = execute('git', ['rev-parse', '--verify', candidateTag + '^{commit}']);
        if (taggedSha !== sha) {
            throw new Error(`Existing Nightly tag ${candidateTag} points to ${taggedSha}, expected ${sha}`);
        }
    }
    // The gate additionally pins the exact workflow head. During packaging
    // other commits can land on main without invalidating these signed bytes.
    execute('git', ['merge-base', '--is-ancestor', sha, 'origin/main']);
    requireAncestor(lastTag, sha, execute);
    const offset = 'native-'.length;
    const previous = tags
        .filter((tag) => parseNightlyTag(tag.slice(offset)))
        .sort((a, b) => compareSemverTags(b.slice(offset), a.slice(offset)))[0];
    if (previous) {
        requireAncestor(previous, sha, execute);
    }
    const today = date.toISOString().slice(0, 10).replaceAll('-', '');
    const day = candidate ? parseNightlyTag('v' + candidate.version)?.date : today;
    if (!day || day > today) {
        throw new Error('Invalid Nightly release date');
    }
    const version = nextVersion(base, day, used);
    if (candidate && candidate.version !== version) {
        throw new Error('Unexpected or already reserved Nightly version. Expected ' + version);
    }
    return { sha, version, tag: 'native-v' + version };
}

/**
 * Lists open PRs targeting `main` that touch `.github/` and have auto-merge
 * enabled, so `cut-next.mjs --native-nightly --build` can warn the operator before dispatch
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
 * Reads jobs of a breakpoint or release run.
 * @param {number} runId
 * @param {typeof run} runCommand
 */
function readWorkflowJobs(runId, runCommand) {
    return parseWorkflowJobs(
        runCommand('gh', ['api', '-H', 'Accept: application/vnd.github+json', `${API}/actions/runs/${runId}/jobs?per_page=100`]),
        'workflow jobs',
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
            if (hasMacEvidence(readWorkflowJobs(candidate.id, runCommand))) {
                stderr.write(`Reusing green macOS platform-breakpoint run ${candidate.id} for ${sha}.\n`);
                return { breakpointRunId: candidate.id, breakpointUrl: candidate.html_url, breakpointStatus: 'green' };
            }
        } else if (candidate.conclusion === 'success' && isFullBreakpointGreen(readWorkflowJobs(candidate.id, runCommand))) {
            stderr.write(`Reusing green platform-breakpoint run ${candidate.id} for ${sha}.\n`);
            return { breakpointRunId: candidate.id, breakpointUrl: candidate.html_url, breakpointStatus: 'green' };
        }
    }
    const active = runs.find(
        (candidate) =>
            ACTIVE_RELEASE_RUN_STATUSES.has(candidate.status) &&
            (platform === 'mac' || readWorkflowJobs(candidate.id, runCommand).every((job) => job.conclusion !== 'skipped')),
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
            if (isFullBreakpointGreen(readWorkflowJobs(candidate.id, runCommand))) {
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
// release.yml runs it on the signed package beside the draft. GitHub adds the matrix values to the name.
const MAC_CHECK_JOB_NAME = 'Start, open and save in the signed Nightly';
const SAVE_JOB_RE = /^(?:Native PDF Save Integration|Windows Atomic PDF Replacement)$/u;
const BOOKKEEPING_JOB_RE = /^(?:gates_ok|breakpoint_ok|Select Breakpoint Lanes|Sync )/u;

/**
 * The publication gate of a Mac-only native Nightly. Publishing needs:
 *   1. The signed start/open/save check in `release.yml` (`buildRunId`).
 *   2. The macOS jobs of `platform-breakpoint.yml` on `main` for `sha`.
 *   3. The Linux gate (`gates_ok`, including `Desktop Engine Tests (Linux)` when
 *      desktop or engine sources changed) of `ci.yml` push CI on `main` for `sha`.
 * A red save lane blocks on every system. All other red or skipped
 * lanes are returned as release notes.
 * @param {string} sha
 * @param {number} buildRunId
 * @param {typeof run} runCommand
 * @param {import('./wait-for-exact-sha-ci.mjs').ICiJob[]} pushJobs
 */
function requireMacNightlyEvidence(sha, buildRunId, runCommand, pushJobs) {
    if (!readWorkflowJobs(buildRunId, runCommand).some((job) => job.name.startsWith(MAC_CHECK_JOB_NAME) && job.conclusion === 'success')) {
        throw new Error(`Build run ${buildRunId} has no green job '${MAC_CHECK_JOB_NAME}'`);
    }
    const breakpointJobs = listBreakpointRunsForSha(sha, runCommand)
        .map((item) => readWorkflowJobs(item.id, runCommand))
        .find(hasMacEvidence);
    if (!breakpointJobs) {
        throw new Error(`No green ${BREAKPOINT_WORKFLOW} jobs '${MAC_EVIDENCE_JOB_NAMES.join("', '")}' on main for ${sha}`);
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
        failures.push(job.name);
        if (SAVE_JOB_RE.test(job.name)) {
            blockers.push(job.name);
        }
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
 * Polls `release.yml` until both the dispatched Nightly run's validation gate
 * (`Validate release target and credentials`) and tag reservation job
 * (`Reserve EVB Viewer Nightly tag`) succeed.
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
export async function waitForNightlyValidationGate({
    runCommand = run,
    version,
    sha,
    pollIntervalMs = DEFAULT_WAIT_POLL_MS,
    timeoutMs = DEFAULT_GATE_TIMEOUT_MS,
    nowFn = Date.now,
    sleepFn = (milliseconds) => delay(milliseconds),
    stderr = { write: (chunk) => process.stderr.write(chunk) },
}) {
    const expectedTitle = 'Native Nightly v' + version;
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
            const runs = parseWorkflowRuns(payload, 'dispatched Nightly release runs');
            const match = runs
                .filter((item) => item.head_sha === sha && item.display_title === expectedTitle)
                .sort((left, right) => left.id - right.id)
                .at(-1);
            if (match) {
                releaseRun = { id: match.id, html_url: match.html_url };
                stderr.write(`Dispatched Native Nightly release run ${releaseRun.id} (${releaseRun.html_url || expectedTitle}).\n`);
            }
        }

        if (releaseRun) {
            const jobsPayload = runCommand('gh', [
                'api',
                '-H',
                'Accept: application/vnd.github+json',
                `${API}/actions/runs/${releaseRun.id}/jobs?per_page=100`,
            ]);
            const jobs = parseWorkflowJobs(jobsPayload, 'Nightly release jobs');
            const gateJob = jobs.find((item) => item.name === VALIDATE_JOB_NAME);
            if (gateJob?.status === 'completed' && gateJob.conclusion !== 'success') {
                throw new Error(`Nightly release run ${releaseRun.id} validation gate concluded '${gateJob.conclusion ?? 'unknown'}'.`);
            }
            const reserveJob = jobs.find((item) => item.name === 'Reserve EVB Viewer Nightly tag');
            if (gateJob?.status === 'completed' && gateJob.conclusion === 'success' && reserveJob?.status === 'completed') {
                if (reserveJob.conclusion !== 'success') {
                    throw new Error(
                        `Nightly release run ${releaseRun.id} tag reservation job concluded '${reserveJob.conclusion ?? 'unknown'}'.`,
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
                    ? `Nightly release run ${releaseRun.id} validation/tag-reservation gate did not complete within ${Math.round(timeoutMs / 60_000)}m.`
                    : `Dispatched Nightly release run for ${expectedTitle} (${sha}) did not appear within ${Math.round(timeoutMs / 60_000)}m.`,
            );
        }
        await sleepFn(pollIntervalMs);
    }
}

/**
 * Polls `release.yml` until `Verify and draft EVB Viewer Nightly` (`draft_nightly`)
 * succeeds, failing fast if any required job fails or cancels. Used as Phase 2
 * of the two-phase Nightly freeze so `.github/` changes stay frozen until the
 * draft release is created and verified.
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
export async function waitForNightlyDraft({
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
    const draftJobName = 'Verify and draft EVB Viewer Nightly';
    const runLabel = `Native Nightly release run ${releaseRunId}${releaseUrl ? ` (${releaseUrl})` : ''}`;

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
            jobs = parseWorkflowJobs(jobsPayload, 'Nightly release jobs');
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
                    const runInfo = parseJson(runPayload, 'Nightly release run status');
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
 * Dispatch the build and breakpoint together. Publication checks CI on the tagged commit.
 * - Phase 1: once `Validate release target and credentials` and `Reserve EVB Viewer Nightly tag`
 *   succeed, prints `APP MERGES OK: ... .github/ changes stay frozen until the draft is ready.`
 * - Phase 2: waits until `Verify and draft EVB Viewer Nightly` (`draft_nightly`)
 *   succeeds, then prints `FREEZE OVER` (or throws non-zero on failure).
 * @param {{
 *   execute?: typeof run | undefined,
 *   date?: Date | undefined,
 *   targetSha?: string | undefined,
 *   platforms?: TPlatforms,
 *   pollIntervalMs?: number | undefined,
 *   gateTimeoutMs?: number | undefined,
 *   draftTimeoutMs?: number | undefined,
 *   nowFn?: (() => number) | undefined,
 *   sleepFn?: ((milliseconds: number) => Promise<unknown>) | undefined,
 *   stderr?: {write: (chunk: string) => unknown} | undefined,
 * }} [options]
 */
export async function buildNightly({
    execute = run,
    date = new Date(),
    targetSha,
    platforms = 'mac',
    pollIntervalMs = DEFAULT_WAIT_POLL_MS,
    gateTimeoutMs = DEFAULT_GATE_TIMEOUT_MS,
    draftTimeoutMs = DEFAULT_DRAFT_TIMEOUT_MS,
    nowFn = Date.now,
    sleepFn = (milliseconds) => delay(milliseconds),
    stderr = { write: (chunk) => process.stderr.write(chunk) },
} = {}) {
    const plan = planNightly({ execute, date });
    const { sha } = plan;
    if (targetSha !== undefined && targetSha !== sha) {
        throw new Error(`origin/main is at ${sha}, not requested candidate ${targetSha}; freeze main before cutting Native Nightly.`);
    }

    /** @type {{breakpointRunId?: number, breakpointUrl?: string, breakpointStatus?: string}} */
    let breakpointInfo = {};
    let mode = /** @type {'desktop-focus' | 'full'} */ ('full');
    try {
        mode = resolvePolicyModeAtCommit(sha, execute);
    } catch {
        mode = 'full';
    }
    const releaseRequirements = selectReleaseGateRequirements('nightly', mode);
    if (releaseRequirements.requirePlatformBreakpoint) {
        breakpointInfo = startPlatformBreakpointIfNeeded({
            runCommand: execute,
            sha,
            platform: platforms,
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
        'native_nightly=true',
        '-f',
        'platforms=' + platforms,
        '-f',
        'candidate_sha=' + plan.sha,
        '-f',
        'version=' + plan.version,
    ]);

    const gate = await waitForNightlyValidationGate({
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

    const draft = await waitForNightlyDraft({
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
 * Lists all GitHub releases whose `tag_name` starts with `native-v`.
 * @param {typeof run} execute
 */
function readNightlyReleases(execute) {
    const raw = execute('gh', [
        'api',
        '--paginate',
        `${API}/releases?per_page=100`,
        '--jq',
        `.[] | select(.tag_name | startswith("native-v")) | {id, tag_name, draft, prerelease} | @json`,
    ]);
    return raw
        .split('\n')
        .filter(Boolean)
        .map((line) => {
            const item = parseJson(line, 'Nightly release inventory row');
            if (
                !isPlainObject(item) ||
                !isPositiveInt(item.id) ||
                typeof item.tag_name !== 'string' ||
                typeof item.draft !== 'boolean' ||
                typeof item.prerelease !== 'boolean'
            ) {
                throw new Error('Malformed GitHub Nightly release record');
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
 * `main` at `sha` for `Native Nightly v<version>`.
 * @param {string} version
 * @param {string} sha
 * @param {typeof run} execute
 */
function findNightlyBuildRun(version, sha, execute) {
    const expectedTitle = 'Native Nightly v' + version;
    const raw = execute('gh', [
        'api',
        '-H',
        'Accept: application/vnd.github+json',
        `${API}/actions/workflows/release.yml/runs?head_sha=${sha}&branch=main&event=workflow_dispatch&per_page=100`,
    ]);
    const matching = parseWorkflowRuns(raw, 'Nightly build runs').filter(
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
 * Downloads and validates the `native-release-<version>` JSON artifact produced
 * by `buildRunId`.
 * @param {number} buildRunId
 * @param {string} version
 * @param {typeof run} execute
 * @returns {INightlyReleaseManifest}
 */
function readNightlyBuildManifest(buildRunId, version, execute) {
    const artifactName = 'native-release-' + version;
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
    const dir = mkdtempSync(join(tmpdir(), 'evb-nightly-publish-'));
    try {
        execute('gh', ['run', 'download', String(buildRunId), '--name', artifactName, '--dir', dir]);
        const expectedFile = artifactName + '.json';
        const entries = readdirSync(dir);
        assert.deepEqual(entries, [expectedFile], `Unexpected contents in artifact ${artifactName}`);
        return parseNightlyManifest(readFileSync(join(dir, expectedFile), 'utf8'));
    } finally {
        rmSync(dir, { recursive: true, force: true });
    }
}

/**
 * Publishes an already-built Nightly draft release locally by flipping `draft=false`
 * after verifying every security, CI, breakpoint, inventory, and digest gate.
 * A second call on an already published version verifies it, makes no changes,
 * and reports that it is already published.
 * @param {string} version
 * @param {{
 *   execute?: typeof run | undefined,
 *   envText?: string | undefined,
 *   stderr?: {write: (chunk: string) => unknown} | undefined,
 * }} [options]
 */
export function publishNightlyRelease(
    version,
    {
        execute = run,
        envText = process.env.NUXT_RELEASE_WITHDRAWN_TAGS ?? '',
        stderr = { write: (chunk) => process.stderr.write(chunk) },
    } = {},
) {
    const { tag } = parseNightlyVersion(version);
    const withdrawn = readWithdrawnTags(execute, envText);
    if (withdrawn.has(tag)) {
        throw new Error(`Nightly release ${tag} is withdrawn and cannot be published`);
    }

    const sha = readRemoteTagSha(tag, execute);
    const nightlyReleases = readNightlyReleases(execute);
    const matches = nightlyReleases.filter((item) => item.tag_name === tag);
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

    const buildRun = findNightlyBuildRun(version, sha, execute);
    if (!buildRun) {
        throw new Error(`Missing build run for ${tag}`);
    }
    const manifest = readNightlyBuildManifest(buildRun.id, version, execute);
    if (manifest.tag !== tag || manifest.version !== version || manifest.sha !== sha || manifest.releaseId !== release.id) {
        throw new Error(
            `Manifest from run ${buildRun.id} does not match ${tag} (expected sha=${sha} releaseId=${release.id}, saw sha=${manifest.sha} releaseId=${manifest.releaseId})`,
        );
    }

    if (!release.draft) {
        verifyNightlyRelease({ execute, ...manifest, draft: false });
        stderr.write(`Nightly release ${tag} (release ${release.id}) is already published; no changes made.\n`);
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

    for (const other of nightlyReleases) {
        if (other.draft) {
            continue;
        }
        const otherVersion = other.tag_name.slice('native-'.length);
        if (!parseNightlyTag(otherVersion)) {
            continue;
        }
        if (compareSemverTags('v' + version, otherVersion) <= 0) {
            throw new Error(`Nightly release ${tag} must be higher than already published ${other.tag_name}`);
        }
    }

    const macOnly = manifest.platforms === 'mac';
    const { jobs } = requireNightlyCi(sha, execute, macOnly);
    const notes = macOnly ? requireMacNightlyEvidence(sha, buildRun.id, execute, jobs) : '';
    if (!macOnly) {
        requireGreenBreakpoint(sha, execute);
    }
    verifyNightlyRelease({ execute, ...manifest, draft: true });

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
    verifyNightlyRelease({ execute, ...manifest, draft: false });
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
    const [command, ...argv] = process.argv.slice(2);
    const [mode, arg1, arg2] = argv;
    if (command === '--assert-no-live-release-in-flight' && !argv.length) {
        assertNoLiveReleaseInFlight();
    } else if (command !== '--native-nightly') {
        throw new Error(USAGE);
    } else if (mode === '--plan' && argv.length === 1) {
        console.log(JSON.stringify(planNightly()));
    } else if (mode === '--assert-candidate' && arg1 && arg2 && argv.length === 3) {
        console.log(JSON.stringify(planNightly({ candidate: { sha: arg1, version: arg2, runId: process.env.GITHUB_RUN_ID ?? '' } })));
    } else if (mode === '--build') {
        /** @type {string | undefined} */
        let targetSha;
        /** @type {TPlatforms} */
        let platforms = 'mac';
        if (argv.length === 3 && arg1 === '--platforms' && (arg2 === 'mac' || arg2 === 'all')) {
            platforms = arg2;
        } else if (argv.length === 3 && arg1 === '--sha' && arg2) {
            targetSha = arg2;
        } else if (argv.length !== 1) {
            throw new Error(USAGE);
        }
        const result = await buildNightly({ targetSha, platforms });
        console.log(JSON.stringify(result));
    } else if (mode === '--publish' && arg1 && argv.length === 2) {
        const result = publishNightlyRelease(arg1);
        console.log(JSON.stringify(result));
    } else {
        throw new Error(USAGE);
    }
}
