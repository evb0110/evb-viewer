import { getCliErrorMessage } from '../lib/cli-error.mjs';
import { existsSync, mkdtempSync, rmSync, statSync } from 'node:fs';
import { execFile, execFileSync } from 'node:child_process';
import { tmpdir } from 'node:os';
import path from 'node:path';
import { setTimeout as delay } from 'node:timers/promises';
import { fileURLToPath } from 'node:url';
import { promisify } from 'node:util';
import { assertReleaseRecordSize } from './desktopReleaseFiles.mjs';
import { hashFile } from './release-hash.mjs';
import { isReleaseTagForChannel, parseReleaseChannel } from './releaseTag.mjs';

const execFileAsync = promisify(execFile);
export const UPLOAD_CONCURRENCY = 8;
const UPLOAD_ATTEMPTS = 3;
const DEFAULT_UPLOAD_RETRY_DELAY_MS = 2_000;
const SHA256_DIGEST_PATTERN = /^sha256:([a-f\d]{64})$/iu;
const TRANSIENT_GH_UPLOAD_ERROR_PATTERN =
    /\b(?:429|500|502|503|504|ECONNRESET|ETIMEDOUT|EPIPE|ECONNREFUSED|EAI_AGAIN|EHOSTUNREACH|EOF)\b|connection reset|timed out|TLS handshake|secondary rate limit|unexpected EOF/iu;
const ALREADY_EXISTS_UPLOAD_ERROR_PATTERN = /already_exists|asset (?:with|under) the same name already exists|HTTP 422/iu;

/** @typedef {(args: string[]) => string} TGitHubCliRunner */
/** @typedef {(args: string[]) => Promise<string>} TAsyncGitHubCliRunner */
/** @typedef {{assets?: Array<{digest?: unknown, name?: unknown, state?: unknown}>, databaseId?: unknown}} IReleasePayload */

/** @param {string[]} args @returns {string} */
function runGh(args) {
    return String(
        execFileSync('gh', args, {
            encoding: 'utf8',
            stdio: ['ignore', 'pipe', 'inherit'],
        }),
    );
}

/** @param {string[]} args @returns {Promise<string>} */
async function runGhAsync(args) {
    const { stdout } = await execFileAsync('gh', args, {
        encoding: 'utf8',
        maxBuffer: 16 * 1024 * 1024,
    });
    return String(stdout);
}

/** @param {unknown} digest @returns {string | null} */
export function parseSha256Digest(digest) {
    if (typeof digest !== 'string') {
        return null;
    }
    const match = SHA256_DIGEST_PATTERN.exec(digest.trim());
    return match?.[1]?.toLowerCase() ?? null;
}

/** @param {string} localPath @param {string} remotePath @returns {Promise<string>} */
export async function assertImmutableAsset(localPath, remotePath) {
    const [localHash, remoteHash] = await Promise.all([hashFile(localPath), hashFile(remotePath)]);
    if (localHash !== remoteHash) {
        throw new Error(`Immutable release asset mismatch for ${path.basename(localPath)}: local=${localHash} remote=${remoteHash}`);
    }
    return localHash;
}

/** @param {string} localPath @param {string} remoteSha256 @returns {Promise<string>} */
export async function assertImmutableAssetDigest(localPath, remoteSha256) {
    const localHash = (await hashFile(localPath)).toLowerCase();
    const expectedHash = remoteSha256.toLowerCase();
    if (localHash !== expectedHash) {
        throw new Error(`Immutable release asset mismatch for ${path.basename(localPath)}: local=${localHash} remote=${expectedHash}`);
    }
    return localHash;
}

/** @param {string} repo @param {string} tag @param {TGitHubCliRunner} [run] @returns {Set<string>} */
export function getReleaseAssetNames(repo, tag, run = runGh) {
    /** @type {IReleasePayload} */
    const release = JSON.parse(run(['release', 'view', tag, '--repo', repo, '--json', 'assets']));
    return new Set((release.assets ?? []).flatMap((asset) => (typeof asset.name === 'string' ? [asset.name] : [])));
}

/** @param {string} repo @param {string} tag @param {TAsyncGitHubCliRunner} [runAsync] @returns {Promise<Map<string, string | null>>} */
export async function getReleaseAssetDigests(repo, tag, runAsync = runGhAsync) {
    /** @type {IReleasePayload} */
    const release = JSON.parse(await runAsync(['release', 'view', tag, '--repo', repo, '--json', 'assets']));
    /** @type {Map<string, string | null>} */
    const digests = new Map();
    for (const asset of release.assets ?? []) {
        if (typeof asset.name === 'string') {
            digests.set(asset.name, parseSha256Digest(asset.digest));
        }
    }
    return digests;
}

/**
 * A draft that is used again may hold files of an earlier try. They would be
 * published with this release, so nothing goes on until a person removed them.
 * @param {string} repo @param {string} tag @param {string[]} localNames @param {TAsyncGitHubCliRunner} runAsync
 * @returns {Promise<{digests: Map<string, string | null>, releaseId: number | null}>}
 */
async function readOwnReleaseAssets(repo, tag, localNames, runAsync) {
    /** @type {IReleasePayload} */
    const release = JSON.parse(await runAsync(['release', 'view', tag, '--repo', repo, '--json', 'assets,databaseId']));
    const assets = (release.assets ?? []).flatMap(({ name, digest, state }) => (typeof name === 'string' ? [{ name, digest, state }] : []));
    const foreign = assets.filter(({ name }) => !localNames.includes(name)).map(({ name }) => name);
    if (foreign.length) {
        throw new Error(
            `GitHub release ${tag} has files that are not part of this release: ${foreign.join(', ')}. ` +
                'Find out where they come from, delete them from the draft, then run the failed job again.',
        );
    }
    const unfinished = assets.filter(({ state }) => typeof state === 'string' && state !== 'uploaded').map(({ name }) => name);
    if (unfinished.length) {
        throw new Error(
            `GitHub release ${tag} has files that were not completely uploaded: ${unfinished.join(', ')}. ` +
                'Delete them from the draft, then run the failed job again.',
        );
    }
    const releaseId =
        typeof release.databaseId === 'number' && Number.isSafeInteger(release.databaseId) && release.databaseId > 0
            ? release.databaseId
            : null;
    return { digests: new Map(assets.map(({ name, digest }) => [name, parseSha256Digest(digest)])), releaseId };
}

/** @param {string} repo @param {string} tag @param {number | null} releaseId @param {TAsyncGitHubCliRunner} runAsync */
async function assertGithubReleaseRecordWithinLimit(repo, tag, releaseId, runAsync) {
    if (releaseId === null) {
        throw new Error(`GitHub release ${tag} did not return a databaseId for release record size verification.`);
    }
    const raw = await runAsync(['api', `repos/${repo}/releases/${releaseId}`]);
    assertReleaseRecordSize(`GitHub release ${tag} record`, raw);
}

/** @param {string} repo @param {string} tag @param {string} assetName @param {string} temporaryRoot @param {TAsyncGitHubCliRunner} runAsync @returns {Promise<string>} */
async function downloadReleaseAsset(repo, tag, assetName, temporaryRoot, runAsync) {
    const remotePath = path.join(temporaryRoot, assetName);
    if (existsSync(remotePath)) {
        rmSync(remotePath, { force: true });
    }
    await runAsync(['release', 'download', tag, '--repo', repo, '--pattern', assetName, '--dir', temporaryRoot]);
    if (!existsSync(remotePath)) {
        throw new Error(`GitHub release asset ${assetName} was listed but could not be downloaded for comparison.`);
    }
    return remotePath;
}

/**
 * @template T
 * @param {T[]} items
 * @param {number} concurrency
 * @param {(item: T) => Promise<void>} worker
 */
async function runWithConcurrency(items, concurrency, worker) {
    let nextIndex = 0;
    /** @type {unknown} */
    let firstError;
    let hasError = false;
    const width = Math.max(1, Math.min(concurrency, items.length));
    await Promise.allSettled(
        Array.from({ length: width }, async () => {
            while (!hasError && nextIndex < items.length) {
                const index = nextIndex;
                nextIndex += 1;
                const item = items[index];
                if (item !== undefined) {
                    try {
                        await worker(item);
                    } catch (error) {
                        if (!hasError) {
                            hasError = true;
                            firstError = error;
                        }
                        return;
                    }
                }
            }
        }),
    );
    if (hasError) {
        throw firstError;
    }
}

/** @param {unknown} error @returns {string} */
function errorDetail(error) {
    if (error && typeof error === 'object') {
        const stderr = 'stderr' in error && typeof error.stderr === 'string' ? error.stderr : '';
        const message = 'message' in error && typeof error.message === 'string' ? error.message : String(error);
        return `${message}\n${stderr}`;
    }
    return String(error);
}

/** @param {unknown} error @returns {boolean} */
function isTransientGhUploadError(error) {
    return TRANSIENT_GH_UPLOAD_ERROR_PATTERN.test(errorDetail(error));
}

/** @param {unknown} error @returns {boolean} */
function isAlreadyExistsUploadError(error) {
    return ALREADY_EXISTS_UPLOAD_ERROR_PATTERN.test(errorDetail(error));
}

/**
 * Deduplicates identical resolved paths (for example when `artifacts/*` already
 * includes `SHA256SUMS` and a caller also passes `artifacts/SHA256SUMS`), while
 * rejecting two distinct files that share a release asset basename.
 *
 * @param {string[]} assetPaths
 * @returns {string[]}
 */
function normalizeAssetPaths(assetPaths) {
    /** @type {Map<string, string>} */
    const byBasename = new Map();
    /** @type {string[]} */
    const uniquePaths = [];
    for (const assetPath of assetPaths) {
        const resolvedPath = path.resolve(assetPath);
        const assetName = path.basename(resolvedPath);
        const previous = byBasename.get(assetName);
        if (previous !== undefined) {
            if (previous === resolvedPath) {
                continue;
            }
            throw new Error(`Duplicate GitHub release asset basename ${assetName}: ${previous} and ${resolvedPath}`);
        }
        byBasename.set(assetName, resolvedPath);
        uniquePaths.push(assetPath);
    }
    return uniquePaths;
}

/** @param {string} filePath @returns {number} */
function safeAssetSize(filePath) {
    try {
        return statSync(filePath).size;
    } catch {
        return 0;
    }
}

/**
 * Uploads one asset via `gh release upload` with bounded retries for transient
 * network/5xx/429 failures. If an interrupted attempt already created the asset
 * on GitHub, returns cleanly so the mandatory post-upload SHA-256 verification
 * validates its exact bytes.
 *
 * @param {{assetPath: string, repo: string, retryDelayMs: number, runAsync: TAsyncGitHubCliRunner, tag: string}} params
 * @returns {Promise<void>}
 */
async function uploadReleaseAssetWithRetry({ assetPath, repo, retryDelayMs, runAsync, tag }) {
    const assetName = path.basename(assetPath);
    for (let attempt = 1; attempt <= UPLOAD_ATTEMPTS; attempt += 1) {
        try {
            await runAsync(['release', 'upload', tag, assetPath, '--repo', repo]);
            return;
        } catch (error) {
            if (isAlreadyExistsUploadError(error)) {
                const digests = await getReleaseAssetDigests(repo, tag, runAsync);
                if (digests.has(assetName)) {
                    return;
                }
            }
            if (!isTransientGhUploadError(error)) {
                throw error;
            }
            const digests = await getReleaseAssetDigests(repo, tag, runAsync).catch(() => null);
            if (digests?.has(assetName)) {
                return;
            }
            if (attempt === UPLOAD_ATTEMPTS) {
                throw error;
            }
            console.warn(
                `GitHub release upload of ${assetName} failed (${getCliErrorMessage(error)}); ` +
                    `retrying (${attempt + 1}/${UPLOAD_ATTEMPTS}).`,
            );
            if (retryDelayMs > 0) {
                await delay(retryDelayMs * attempt);
            }
        }
    }
}

/**
 * Leaves a release that holds exactly these files with exactly these bytes.
 * With `verifyOnly` it changes nothing and fails instead.
 * @param {{verifyOnly?: boolean, assetPaths?: string[], channel?: string | undefined, concurrency?: number, drill?: boolean, repo?: string, runAsync?: TAsyncGitHubCliRunner, tag?: string | undefined, uploadRetryDelayMs?: number | undefined}} options
 */
export async function ensureGithubReleaseAssets({
    assetPaths,
    channel = process.env.EVB_RELEASE_CHANNEL ?? 'stable',
    concurrency = UPLOAD_CONCURRENCY,
    drill = false,
    repo = process.env.GH_REPO,
    runAsync = runGhAsync,
    tag,
    uploadRetryDelayMs = DEFAULT_UPLOAD_RETRY_DELAY_MS,
    verifyOnly = false,
} = {}) {
    if (!repo) {
        throw new Error('GH_REPO is required when checking immutable release assets.');
    }
    if (
        !tag ||
        !isReleaseTagForChannel(tag, parseReleaseChannel(channel), drill) ||
        !Array.isArray(assetPaths) ||
        assetPaths.length === 0
    ) {
        throw new Error('Usage: ensure-github-release-assets.mjs <tag> <asset> [asset...]');
    }

    const normalizedAssetPaths = normalizeAssetPaths(assetPaths);
    for (const assetPath of normalizedAssetPaths) {
        if (!existsSync(assetPath)) {
            throw new Error(`Release asset is missing locally: ${assetPath}`);
        }
    }

    const localNames = normalizedAssetPaths.map((assetPath) => path.basename(assetPath));
    const initialRelease = await readOwnReleaseAssets(repo, tag, localNames, runAsync);
    const existingDigests = initialRelease.digests;
    let releaseId = initialRelease.releaseId;
    const existingAssets = normalizedAssetPaths.filter((assetPath) => existingDigests.has(path.basename(assetPath)));
    // Dispatch largest installers first (LPT) so 156 MB / 146 MB assets never
    // wait behind small metadata files at the tail of the upload pool.
    const newAssets = normalizedAssetPaths
        .filter((assetPath) => !existingDigests.has(path.basename(assetPath)))
        .sort((left, right) => safeAssetSize(right) - safeAssetSize(left));
    if (verifyOnly && newAssets.length > 0) {
        throw new Error(`GitHub release ${tag} is missing ${newAssets.map((assetPath) => path.basename(assetPath)).join(', ')}`);
    }
    const temporaryRoot = mkdtempSync(path.join(tmpdir(), 'evb-release-asset-'));
    try {
        /** @param {string} assetPath @param {string | null | undefined} digest @param {string} message */
        const verifyAsset = async (assetPath, digest, message) => {
            const assetName = path.basename(assetPath);
            if (digest) {
                await assertImmutableAssetDigest(assetPath, digest);
            } else {
                const remotePath = await downloadReleaseAsset(repo, tag, assetName, temporaryRoot, runAsync);
                await assertImmutableAsset(assetPath, remotePath);
            }
            console.log(`${message}: ${assetName}`);
        };

        await runWithConcurrency(existingAssets, concurrency, async (assetPath) => {
            const assetName = path.basename(assetPath);
            await verifyAsset(assetPath, existingDigests.get(assetName), 'Immutable release asset already matches');
        });

        if (newAssets.length > 0) {
            await runWithConcurrency(newAssets, concurrency, async (assetPath) => {
                await uploadReleaseAssetWithRetry({
                    assetPath,
                    repo,
                    retryDelayMs: uploadRetryDelayMs,
                    runAsync,
                    tag,
                });
            });
            const uploadedRelease = await readOwnReleaseAssets(repo, tag, localNames, runAsync);
            const uploadedDigests = uploadedRelease.digests;
            releaseId = uploadedRelease.releaseId ?? releaseId;
            await runWithConcurrency(newAssets, concurrency, async (assetPath) => {
                const assetName = path.basename(assetPath);
                if (!uploadedDigests.has(assetName)) {
                    throw new Error(`Uploaded GitHub release asset ${assetName} was not listed after upload.`);
                }
                await verifyAsset(assetPath, uploadedDigests.get(assetName), 'Uploaded and verified immutable release asset');
            });
        }
        await assertGithubReleaseRecordWithinLimit(repo, tag, releaseId, runAsync);
    } finally {
        rmSync(temporaryRoot, {
            force: true,
            recursive: true,
        });
    }
}

const isMain = process.argv[1] && path.resolve(process.argv[1]) === path.resolve(fileURLToPath(import.meta.url));

if (isMain) {
    try {
        const [tag, ...assetPaths] = process.argv.slice(2);
        await ensureGithubReleaseAssets({
            assetPaths: assetPaths.filter((argument) => !argument.startsWith('--')),
            drill: assetPaths.includes('--drill'),
            tag,
            verifyOnly: assetPaths.includes('--verify-only'),
        });
    } catch (error) {
        console.error(getCliErrorMessage(error));
        process.exitCode = 1;
    }
}
