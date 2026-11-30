import {getCliErrorMessage} from '../lib/cli-error.mjs';
import {existsSync, mkdtempSync, rmSync} from 'node:fs';
import {execFile, execFileSync} from 'node:child_process';
import {tmpdir} from 'node:os';
import path from 'node:path';
import {fileURLToPath} from 'node:url';
import {promisify} from 'node:util';
import {hashFile} from './release-hash.mjs';
import {DRILL_TAG_PATTERN, RELEASE_TAG_PATTERN} from './releaseTag.mjs';

const execFileAsync = promisify(execFile);
const UPLOAD_CONCURRENCY = 4;
const SHA256_DIGEST_PATTERN = /^sha256:([a-f\d]{64})$/iu;

/** @typedef {(args: string[]) => string} TGitHubCliRunner */
/** @typedef {(args: string[]) => Promise<string>} TAsyncGitHubCliRunner */
/** @typedef {{assets?: Array<{digest?: unknown, name?: unknown}>}} IReleasePayload */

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
    const {stdout} = await execFileAsync('gh', args, {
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

/** @param {string} repo @param {string} tag @param {string} assetName @param {string} temporaryRoot @param {TAsyncGitHubCliRunner} runAsync @returns {Promise<string>} */
async function downloadReleaseAsset(repo, tag, assetName, temporaryRoot, runAsync) {
    const remotePath = path.join(temporaryRoot, assetName);
    if (existsSync(remotePath)) {
        rmSync(remotePath, {force: true});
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
        Array.from({length: width}, async () => {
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

/**
 * @param {{assetPaths?: string[], concurrency?: number, drill?: boolean, repo?: string, runAsync?: TAsyncGitHubCliRunner, tag?: string | undefined}} options
 */
export async function ensureGithubReleaseAssets({
    assetPaths,
    concurrency = UPLOAD_CONCURRENCY,
    drill = false,
    repo = process.env.GH_REPO,
    runAsync = runGhAsync,
    tag,
} = {}) {
    if (!repo) {
        throw new Error('GH_REPO is required when checking immutable release assets.');
    }
    const tagPattern = drill ? DRILL_TAG_PATTERN : RELEASE_TAG_PATTERN;
    if (!tag || !tagPattern.test(tag) || !Array.isArray(assetPaths) || assetPaths.length === 0) {
        throw new Error('Usage: ensure-github-release-assets.mjs <tag> <asset> [asset...]');
    }

    for (const assetPath of assetPaths) {
        if (!existsSync(assetPath)) {
            throw new Error(`Release asset is missing locally: ${assetPath}`);
        }
    }

    const existingDigests = await getReleaseAssetDigests(repo, tag, runAsync);
    const existingAssets = assetPaths.filter((assetPath) => existingDigests.has(path.basename(assetPath)));
    const newAssets = assetPaths.filter((assetPath) => !existingDigests.has(path.basename(assetPath)));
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
                await runAsync(['release', 'upload', tag, assetPath, '--repo', repo]);
            });
            const uploadedDigests = await getReleaseAssetDigests(repo, tag, runAsync);
            await runWithConcurrency(newAssets, concurrency, async (assetPath) => {
                const assetName = path.basename(assetPath);
                if (!uploadedDigests.has(assetName)) {
                    throw new Error(`Uploaded GitHub release asset ${assetName} was not listed after upload.`);
                }
                await verifyAsset(assetPath, uploadedDigests.get(assetName), 'Uploaded and verified immutable release asset');
            });
        }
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
        const drill = assetPaths.at(-1) === '--drill';
        if (drill) {
            assetPaths.pop();
        }
        await ensureGithubReleaseAssets({
            assetPaths,
            drill,
            tag,
        });
    } catch (error) {
        console.error(getCliErrorMessage(error));
        process.exitCode = 1;
    }
}
