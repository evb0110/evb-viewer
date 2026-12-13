import { getCliErrorMessage } from '../lib/cli-error.mjs';
import { createHash } from 'node:crypto';
import { open, readdir, readFile, stat } from 'node:fs/promises';
import { basename, join } from 'node:path';
import { setTimeout as delay } from 'node:timers/promises';
import { pathToFileURL } from 'node:url';
import {
    AbortMultipartUploadCommand,
    CompleteMultipartUploadCommand,
    CreateMultipartUploadCommand,
    DeleteObjectCommand,
    DeleteObjectsCommand,
    GetObjectCommand,
    HeadObjectCommand,
    ListObjectsV2Command,
    PutObjectCommand,
    S3Client,
    UploadPartCommand,
} from './s3-sigv4-client.mjs';
import { hashFile } from './release-hash.mjs';
import {
    androidAssetNames,
    readVerifiedAndroidBlob,
    verifyAndroidBlobBytes,
    verifySignedAndroidManifest,
} from './androidReleaseArtifacts.mjs';
import { DRILL_TAG_PATTERN, RELEASE_TAG_PATTERN } from './releaseTag.mjs';

const RELEASE_PREFIX = 'evb-viewer/releases/';
const CHANNEL_KEY = 'evb-viewer/channels/stable.json';
const DRILL_PREFIX = 'evb-viewer/drill/';
const MIRROR_PREFIX_PATTERN = /^evb-viewer\/[a-z0-9./-]+\/$/u;
const MIRROR_CHANNEL_KEY_PATTERN = /^evb-viewer\/[a-z0-9./-]+$/u;
const RETAINED_RELEASE_COUNT = 4;

// Every upload request now carries at most one part, so a single request
// never has more than a few seconds of legitimate work; the total bound only
// has to outlast a slow part, not a whole installer.
export const MIRROR_TRANSFER_TIMEOUTS = Object.freeze({
    connectionTimeout: 10_000,
    socketTimeout: 60_000,
    requestTimeout: 2 * 60_000,
});
// Yandex Object Storage rejects multipart parts below 5 MiB except the last.
export const MULTIPART_PART_BYTES = 8 * 1024 * 1024;
export const FILE_UPLOAD_CONCURRENCY = 6;
// Objects at or above 1 MiB are verified on ingest via ContentMD5 + part/composite
// ETag + HeadObject instead of downloading 790 MB back across continents. Small
// control-plane files (< 1 MiB) keep full GetObject byte read-back with explicit
// stream deadlines.
export const LARGE_ASSET_READ_BACK_THRESHOLD_BYTES = 1024 * 1024;
export const MIRROR_BODY_READ_TIMEOUTS = Object.freeze({
    idleTimeoutMs: 20_000,
    totalTimeoutMs: 180_000,
});
const MULTIPART_CONCURRENCY = 4;
// Internal Store packaging input stays on GitHub Releases (consumed by
// store-appx.yml via restore-store-inputs.mjs) and is not served to desktop
// auto-updaters from the public S3 mirror.
export const MIRROR_EXCLUDED_ASSETS = Object.freeze(new Set(['release-shared-build.tar']));
const IMMUTABLE_CACHE_CONTROL = 'public, max-age=31536000, immutable';
const UPLOAD_ATTEMPTS = 3;
const TRANSIENT_TRANSFER_ERROR_CODES = new Set([
    'ECONNRESET',
    'ETIMEDOUT',
    'EPIPE',
    'ECONNREFUSED',
    'EAI_AGAIN',
    'EHOSTUNREACH',
    'UND_ERR_SOCKET',
    'UND_ERR_CONNECT_TIMEOUT',
    'UND_ERR_HEADERS_TIMEOUT',
    'UND_ERR_BODY_TIMEOUT',
    'UND_ERR_ABORTED',
    'UND_ERR_CLOSED',
]);

/** @typedef {Pick<S3Client, 'send'>} TMirrorClient */
/** @typedef {{name: string, size: number, sha256: string}} IMirrorAsset */
/** @typedef {{schemaVersion: number, release: {tag: string}, assets: IMirrorAsset[]}} IMirrorManifest */
/** @typedef {{channelKey: string, releasePrefix: string}} IMirrorPaths */
/** @typedef {{sha256: string, size: number}} IObjectDigest */
/** @typedef {{body: string, etag?: string | undefined, sha256: string, size: number, tag: string}} IStableChannel */
/** @typedef {{schemaVersion: 1, releaseTag: string, artifactIdentity: string, previousChannel: IStableChannel | null, activatedChannel: IStableChannel | null, promotion: 'pending' | 'public'}} IReleaseTransaction */
/** @typedef {{Key?: string | undefined, ETag?: string | undefined, Size?: number | undefined}} IMirrorObject */
/** @typedef {{idleTimeoutMs?: number | undefined, totalTimeoutMs?: number | undefined}} IBodyReadTimeouts */
/** @typedef {{artifactDirectory?: string | undefined, drill?: boolean | undefined, releaseTag?: string | undefined, publishChannel?: boolean | undefined, activateOnly?: boolean | undefined, durableTransaction?: boolean | undefined, environment?: NodeJS.ProcessEnv | undefined, client?: TMirrorClient | undefined, uploadRetryDelayMs?: number | undefined, partBytes?: number | undefined, fileConcurrency?: number | undefined, readBackThresholdBytes?: number | undefined, bodyReadTimeouts?: IBodyReadTimeouts | undefined}} IPublishMirrorOptions */
/** @typedef {{drill?: boolean | undefined, files?: string[] | undefined, releaseTag?: string | undefined, environment?: NodeJS.ProcessEnv | undefined, client?: TMirrorClient | undefined, uploadRetryDelayMs?: number | undefined, partBytes?: number | undefined}} IPublishSupplementalMirrorOptions */
/** @typedef {{environment?: NodeJS.ProcessEnv | undefined, prefix?: string | undefined, client?: TMirrorClient | undefined}} ICleanupMirrorOptions */
/** @typedef {{[Symbol.asyncIterator]?: () => AsyncIterator<unknown>, transformToByteArray?: () => Promise<Uint8Array>, transformToString?: () => Promise<string>}} IMirrorBody */
/** @typedef {{[Symbol.asyncIterator]: () => AsyncIterator<unknown>}} IAsyncMirrorBody */
/** @typedef {{name?: unknown, code?: unknown, $metadata?: {httpStatusCode?: unknown}, stableChannelMutationAttempted?: unknown}} IMirrorError */
/** @typedef {{expectedEtag: string, putEtag?: string | undefined}} IUploadReceipt */

/** @param {unknown} error @returns {error is IMirrorError} */
function isMirrorError(error) {
    return typeof error === 'object' && error !== null;
}

/** @param {IPublishMirrorOptions} options @returns {Promise<{assets: IMirrorAsset[], manifest: string, prunedTags: string[]}>} */
export async function publishReleaseMirror({
    artifactDirectory,
    drill = false,
    releaseTag,
    publishChannel = true,
    activateOnly = false,
    durableTransaction = false,
    environment = process.env,
    client: providedClient,
    uploadRetryDelayMs = 5_000,
    partBytes = MULTIPART_PART_BYTES,
    fileConcurrency = FILE_UPLOAD_CONCURRENCY,
    readBackThresholdBytes = LARGE_ASSET_READ_BACK_THRESHOLD_BYTES,
    bodyReadTimeouts = MIRROR_BODY_READ_TIMEOUTS,
}) {
    if (activateOnly && !publishChannel) {
        throw new Error('Cannot combine --stage and --activate-only');
    }
    if (!releaseTag || (!activateOnly && !artifactDirectory)) {
        throw new Error('Usage: publish-release-mirror.mjs <artifact-directory> <release-tag>');
    }
    const mirrorPaths = resolveMirrorPaths(environment, { drill });
    const releaseTagPattern = drill ? DRILL_TAG_PATTERN : RELEASE_TAG_PATTERN;
    if (!releaseTagPattern.test(releaseTag)) {
        throw new Error(`Invalid release tag: ${releaseTag}`);
    }

    const { bucket, client } = createMirrorClient(environment, providedClient);
    const releaseTagPrefix = `${mirrorPaths.releasePrefix}${releaseTag}/`;

    /** @type {IMirrorAsset[]} */
    let assets;
    /** @type {string} */
    let manifest;

    if (activateOnly) {
        const staged = await loadStagedReleaseManifest(client, bucket, releaseTagPrefix, releaseTag, {
            artifactDirectory,
            bodyReadTimeouts,
            retryDelayMs: uploadRetryDelayMs,
        });
        assets = staged.assets;
        manifest = staged.manifest;
    } else {
        const directory = /** @type {string} */ (artifactDirectory);
        const regularFiles = await listLocalReleaseFiles(directory);
        const androidNames = androidAssetNames(releaseTag);
        if (regularFiles.some(({ name }) => name === androidNames.apk || name === androidNames.manifest)) {
            const ota = verifySignedAndroidManifest(
                await readFile(join(directory, androidNames.manifest)),
                await readFile(join(directory, androidNames.signature), 'utf8'),
                {
                    tag: releaseTag,
                    trustedKeys: requireEnvironment(environment, 'EVB_ANDROID_TRUSTED_OTA_KEYS'),
                    certificate: requireEnvironment(environment, 'EVB_ANDROID_SIGNING_CERT_SHA256'),
                },
            );
            await stageAndroidWebBlobs({
                client,
                bucket,
                files: ota.files,
                releasePrefix: mirrorPaths.releasePrefix,
                localDirectory: environment.EVB_ANDROID_WEB_BLOBS,
                options: { bodyReadTimeouts, partBytes, readBackThresholdBytes, retryDelayMs: uploadRetryDelayMs },
            });
        }

        // One upfront prefix listing replaces N per-file HeadObject pre-checks on
        // fresh releases while still routing pre-existing keys through verification.
        const existingReleaseKeys = await listExistingKeySet(client, bucket, releaseTagPrefix);

        assets = new Array(regularFiles.length);
        // Dispatch largest installers first (LPT) so 156 MB / 146 MB assets never
        // start at the tail, while writing by original sorted index so manifest.json
        // and prepareReleaseTransaction's artifactIdentity stay 100% deterministic.
        const uploadOrder = regularFiles
            .map((file, index) => ({ file, index }))
            .sort((left, right) => right.file.size - left.file.size || left.index - right.index);

        const workerCount = Math.max(1, Math.min(fileConcurrency, uploadOrder.length));
        let nextOrderIndex = 0;
        let failed = false;
        const worker = async () => {
            while (!failed && nextOrderIndex < uploadOrder.length) {
                const orderIndex = nextOrderIndex;
                nextOrderIndex += 1;
                const entry = uploadOrder[orderIndex];
                if (!entry) {
                    continue;
                }
                const key = `${releaseTagPrefix}${entry.file.name}`;
                assets[entry.index] = await mirrorImmutableAsset(client, bucket, key, entry.file, {
                    bodyReadTimeouts,
                    keyPreExists: existingReleaseKeys.has(key),
                    partBytes,
                    readBackThresholdBytes,
                    retryDelayMs: uploadRetryDelayMs,
                });
            }
        };
        const outcomes = await Promise.allSettled(
            Array.from({ length: workerCount }, () =>
                worker().catch((error) => {
                    failed = true;
                    throw error;
                }),
            ),
        );
        const firstFailure = outcomes.find((outcome) => outcome.status === 'rejected');
        if (firstFailure) {
            throw firstFailure.reason;
        }

        manifest = JSON.stringify(
            {
                schemaVersion: 1,
                release: { tag: releaseTag },
                assets,
            },
            null,
            2,
        );
        const manifestKey = `${releaseTagPrefix}manifest.json`;
        await putImmutableJson(client, bucket, manifestKey, manifest, IMMUTABLE_CACHE_CONTROL, uploadRetryDelayMs, {
            bodyReadTimeouts,
            keyPreExists: existingReleaseKeys.has(manifestKey),
        });
    }

    let prunedTags = /** @type {string[]} */ ([]);
    if (publishChannel) {
        // Publish the mutable channel pointer last, after every immutable object
        // has been uploaded and verified. Clients cannot discover a partial release.
        const previousChannel = await readStableChannel(client, bucket, mirrorPaths.channelKey, releaseTagPattern);
        const transaction = durableTransaction
            ? await prepareReleaseTransaction(client, bucket, mirrorPaths.releasePrefix, releaseTag, manifest, previousChannel)
            : null;
        let stableChannelMutationAttempted = false;
        try {
            stableChannelMutationAttempted = await publishStableChannel(
                client,
                bucket,
                manifest,
                releaseTag,
                environment,
                mirrorPaths.channelKey,
                releaseTagPattern,
                uploadRetryDelayMs,
                bodyReadTimeouts,
            );
            if (transaction) {
                await updateReleaseTransaction(client, bucket, transaction, {
                    body: manifest,
                    etag: undefined,
                    sha256: createHash('sha256').update(manifest).digest('hex'),
                    size: Buffer.byteLength(manifest),
                    tag: releaseTag,
                });
            }
            prunedTags = await pruneOldReleases(client, bucket, releaseTag, mirrorPaths.releasePrefix, releaseTagPattern);
        } catch (error) {
            if (
                previousChannel &&
                (stableChannelMutationAttempted ||
                    (typeof error === 'object' &&
                        error !== null &&
                        'stableChannelMutationAttempted' in error &&
                        error.stableChannelMutationAttempted === true))
            ) {
                try {
                    await restoreStableChannel(
                        client,
                        bucket,
                        previousChannel,
                        mirrorPaths.channelKey,
                        releaseTagPattern,
                        uploadRetryDelayMs,
                        bodyReadTimeouts,
                    );
                } catch (rollbackError) {
                    throw new Error(`Mirror publication failed and stable-channel rollback failed: ${getCliErrorMessage(rollbackError)}`, {
                        cause: rollbackError,
                    });
                }
                console.error(`Mirror publication failed; stable channel rolled back to ${previousChannel.tag}.`);
            }
            throw error;
        }
        console.log(
            `Mirror published ${releaseTag}; retained ${RETAINED_RELEASE_COUNT} releases${
                prunedTags.length ? ` and pruned ${prunedTags.join(', ')}` : ''
            }`,
        );
    } else {
        console.log(`Mirror staged ${releaseTag}; stable channel remains unchanged.`);
    }
    return {
        assets,
        manifest,
        prunedTags,
    };
}

/**
 * Upload and verify CAS bytes before the discoverable release manifest.
 * Resume a previously published release with its existing verified blobs if
 * the isolated package job's gzip archive is no longer available.
 * @param {{client: TMirrorClient, bucket: string, files: Array<{sha256: string, size: number, gzSize: number}>,
 * releasePrefix: string, localDirectory?: string | undefined, options: {bodyReadTimeouts: IBodyReadTimeouts,
 * partBytes: number, readBackThresholdBytes: number, retryDelayMs: number}}} input
 */
async function stageAndroidWebBlobs({ client, bucket, files, releasePrefix, localDirectory, options }) {
    const blobPrefix = releasePrefix.replace(/releases\/$/u, 'android-web/blobs/sha256/');
    if (blobPrefix === releasePrefix) {
        throw new Error('Android CAS mirror requires a canonical releases prefix');
    }
    /** @type {Map<string, {sha256: string, size: number, gzSize: number}>} */
    const unique = new Map();
    for (const file of files) {
        const previous = unique.get(file.sha256);
        if (previous && (previous.size !== file.size || previous.gzSize !== file.gzSize)) {
            throw new Error('One Android web blob hash refers to inconsistent lengths');
        }
        unique.set(file.sha256, file);
    }
    const existing = localDirectory ? await listExistingKeySet(client, bucket, blobPrefix) : new Set();
    await runWithConcurrency([...unique.values()], FILE_UPLOAD_CONCURRENCY, async (file) => {
        const name = `${file.sha256}.gz`;
        const key = `${blobPrefix}${file.sha256.slice(0, 2)}/${name}`;
        if (localDirectory) {
            const filePath = join(localDirectory, name);
            try {
                await readVerifiedAndroidBlob(filePath, file);
                await mirrorImmutableAsset(
                    client,
                    bucket,
                    key,
                    { filePath, name, size: file.gzSize },
                    { ...options, keyPreExists: existing.has(key) },
                );
                return;
            } catch (error) {
                if (!isMirrorError(error) || error.code !== 'ENOENT') {
                    throw error;
                }
            }
        }
        const head = await client.send(new HeadObjectCommand({ Bucket: bucket, Key: key }));
        if (head.ContentLength !== file.gzSize) {
            throw new Error(`Existing mirror Android blob length mismatch: ${key}`);
        }
        const response = await client.send(new GetObjectCommand({ Bucket: bucket, Key: key }));
        const bytes = await readBoundedObjectBodyBytes(response.Body, options.bodyReadTimeouts);
        verifyAndroidBlobBytes(bytes, file);
    });
}

/** @param {NodeJS.ProcessEnv} environment @param {string} name @returns {string} */
export function requireEnvironment(environment, name) {
    const value = environment[name]?.trim();
    if (!value) {
        throw new Error(`Missing required environment variable: ${name}`);
    }
    return value;
}

/** @param {NodeJS.ProcessEnv} [environment] @param {{drill?: boolean}} [options] @returns {IMirrorPaths} */
export function resolveMirrorPaths(environment = process.env, { drill = false } = {}) {
    const releasePrefix = environment.MIRROR_RELEASE_PREFIX?.trim() || RELEASE_PREFIX;
    const channelKey = environment.MIRROR_CHANNEL_KEY?.trim() || CHANNEL_KEY;

    if (!MIRROR_PREFIX_PATTERN.test(releasePrefix)) {
        throw new Error(`Invalid mirror release prefix: ${releasePrefix}`);
    }
    if (!MIRROR_CHANNEL_KEY_PATTERN.test(channelKey)) {
        throw new Error(`Invalid mirror channel key: ${channelKey}`);
    }
    if (channelKey.split('/')[0] !== releasePrefix.split('/')[0]) {
        throw new Error('Mirror channel key must use the same top-level folder as the release prefix');
    }

    if (drill) {
        if (!releasePrefix.startsWith(DRILL_PREFIX)) {
            throw new Error('Drill mirror publication requires an evb-viewer/drill/ release prefix');
        }
        if (!channelKey.startsWith(DRILL_PREFIX)) {
            throw new Error('Drill mirror publication requires an evb-viewer/drill/ channel key');
        }
    } else if (releasePrefix !== RELEASE_PREFIX || channelKey !== CHANNEL_KEY) {
        throw new Error('Production mirror publication requires the production release prefix and channel key');
    }

    return {
        channelKey,
        releasePrefix,
    };
}

/** @param {ICleanupMirrorOptions} options @returns {Promise<{deletedKeys: string[]}>} */
export async function cleanupMirrorPrefix({ environment = process.env, prefix, client: providedClient }) {
    if (!prefix) {
        throw new Error('A mirror cleanup prefix is required');
    }
    const cleanupPrefix = validateDrillCleanupPrefix(prefix);
    const { bucket, client } = createMirrorClient(environment, providedClient);
    const objects = await listAllReleaseObjects(client, bucket, cleanupPrefix);
    const keys = objects.flatMap((object) => (typeof object.Key === 'string' && object.Key.startsWith(cleanupPrefix) ? [object.Key] : []));

    await deleteMirrorObjects(client, bucket, keys, 'Mirror cleanup');

    console.log(`Deleted ${keys.length} drill mirror objects under ${cleanupPrefix}`);
    return { deletedKeys: keys };
}

export { hashFile };

/** @param {NodeJS.ProcessEnv} environment @param {TMirrorClient | undefined} [providedClient] @returns {{bucket: string, client: TMirrorClient}} */
export function createMirrorClient(environment, providedClient) {
    const endpoint = requireEnvironment(environment, 'MIRROR_S3_ENDPOINT');
    const bucket = requireEnvironment(environment, 'MIRROR_S3_BUCKET');
    return {
        bucket,
        client:
            providedClient ??
            new S3Client({
                endpoint,
                region: environment.MIRROR_S3_REGION || 'ru-central1',
                // A single installer upload from a GitHub runner has stalled
                // silently for the whole job. Without these limits nothing aborts
                // it before GitHub's six-hour job cap, and the global release
                // concurrency group stays blocked for that long.
                requestHandler: {
                    ...MIRROR_TRANSFER_TIMEOUTS,
                    throwOnRequestTimeout: true,
                },
                credentials: {
                    accessKeyId: requireEnvironment(environment, 'MIRROR_S3_ACCESS_KEY_ID'),
                    secretAccessKey: requireEnvironment(environment, 'MIRROR_S3_SECRET_KEY'),
                },
            }),
    };
}

/** @param {string} artifactDirectory @returns {Promise<{filePath: string, name: string, size: number}[]>} */
async function listLocalReleaseFiles(artifactDirectory) {
    const artifactNames = (await readdir(artifactDirectory))
        .filter((name) => !name.startsWith('.') && !MIRROR_EXCLUDED_ASSETS.has(name))
        .sort((left, right) => left.localeCompare(right));

    if (artifactNames.length === 0) {
        throw new Error(`No release artifacts found in ${artifactDirectory}`);
    }

    /** @type {{filePath: string, name: string, size: number}[]} */
    const regularFiles = [];
    for (const name of artifactNames) {
        const filePath = join(artifactDirectory, name);
        const fileStat = await stat(filePath);
        if (!fileStat.isFile()) {
            continue;
        }
        regularFiles.push({
            filePath,
            name,
            size: fileStat.size,
        });
    }

    if (regularFiles.length === 0) {
        throw new Error(`No regular release artifact files found in ${artifactDirectory}`);
    }
    return regularFiles;
}

/** @param {TMirrorClient} client @param {string} bucket @param {string} prefix @returns {Promise<Set<string>>} */
async function listExistingKeySet(client, bucket, prefix) {
    const objects = await listAllReleaseObjects(client, bucket, prefix);
    return new Set(objects.flatMap((object) => (typeof object.Key === 'string' ? [object.Key] : [])));
}

/**
 * @template T
 * @param {readonly T[]} items
 * @param {number} concurrency
 * @param {(item: T) => Promise<void>} worker
 * @returns {Promise<void>}
 */
async function runWithConcurrency(items, concurrency, worker) {
    let nextIndex = 0;
    const workerCount = Math.max(1, Math.min(concurrency, items.length));
    const outcomes = await Promise.allSettled(
        Array.from({ length: workerCount }, async () => {
            while (nextIndex < items.length) {
                const index = nextIndex;
                nextIndex += 1;
                const item = items[index];
                if (item !== undefined) {
                    await worker(item);
                }
            }
        }),
    );
    const firstFailure = outcomes.find((outcome) => outcome.status === 'rejected');
    if (firstFailure) {
        throw firstFailure.reason;
    }
}

/** @param {TMirrorClient} client @param {string} bucket @param {string} releaseTagPrefix @param {string} releaseTag @param {{artifactDirectory?: string | undefined, bodyReadTimeouts: IBodyReadTimeouts, retryDelayMs: number}} options @returns {Promise<{assets: IMirrorAsset[], manifest: string}>} */
async function loadStagedReleaseManifest(
    client,
    bucket,
    releaseTagPrefix,
    releaseTag,
    { artifactDirectory, bodyReadTimeouts, retryDelayMs },
) {
    const manifestKey = `${releaseTagPrefix}manifest.json`;
    const manifest = await retryTransient(
        async () => {
            const response = await client.send(
                new GetObjectCommand({
                    Bucket: bucket,
                    Key: manifestKey,
                }),
            );
            return readObjectBodyText(response.Body, bodyReadTimeouts);
        },
        {
            label: `Staged manifest read of ${manifestKey}`,
            retryDelayMs,
            verb: 're-reading it',
        },
    );
    /** @type {IMirrorManifest} */
    let parsed;
    try {
        parsed = JSON.parse(manifest);
    } catch (error) {
        throw new Error(`Staged mirror manifest ${manifestKey} is not valid JSON`, { cause: error });
    }
    if (parsed?.schemaVersion !== 1 || parsed?.release?.tag !== releaseTag || !Array.isArray(parsed.assets) || parsed.assets.length === 0) {
        throw new Error(`Staged mirror manifest ${manifestKey} is invalid for ${releaseTag}`);
    }
    const stagedObjects = await listAllReleaseObjects(client, bucket, releaseTagPrefix);
    /** @type {Map<string, IMirrorObject>} */
    const stagedByKey = new Map();
    for (const object of stagedObjects) {
        if (typeof object.Key === 'string') {
            stagedByKey.set(object.Key, object);
        }
    }
    for (const asset of parsed.assets) {
        if (
            !asset ||
            typeof asset.name !== 'string' ||
            asset.name.length === 0 ||
            typeof asset.size !== 'number' ||
            typeof asset.sha256 !== 'string'
        ) {
            throw new Error(`Staged mirror manifest ${manifestKey} has an invalid asset entry`);
        }
        const assetKey = `${releaseTagPrefix}${asset.name}`;
        const listed = stagedByKey.get(assetKey);
        if (!listed) {
            throw new Error(`Staged mirror asset is missing before activation: ${assetKey}`);
        }
        if (typeof listed.Size === 'number' && listed.Size !== asset.size) {
            throw new Error(`Staged mirror asset size mismatch for ${assetKey}: expected ${asset.size}, got ${listed.Size}`);
        }
    }
    await runWithConcurrency(parsed.assets, FILE_UPLOAD_CONCURRENCY, async (asset) => {
        const assetKey = `${releaseTagPrefix}${asset.name}`;
        const head = await client.send(
            new HeadObjectCommand({
                Bucket: bucket,
                Key: assetKey,
            }),
        );
        if (head.ContentLength !== asset.size) {
            throw new Error(`Staged mirror asset size mismatch for ${assetKey}: expected ${asset.size}, got ${String(head.ContentLength)}`);
        }
        const remoteSha256 = head.Metadata?.sha256?.toLowerCase();
        if (remoteSha256 && remoteSha256 !== asset.sha256.toLowerCase()) {
            throw new Error(`Staged mirror asset SHA-256 mismatch for ${assetKey}: expected ${asset.sha256}, got ${remoteSha256}`);
        }
    });
    if (artifactDirectory) {
        const localFiles = await listLocalReleaseFiles(artifactDirectory);
        const localSha256ByName = new Map();
        await runWithConcurrency(localFiles, FILE_UPLOAD_CONCURRENCY, async (file) => {
            localSha256ByName.set(file.name, await hashFile(file.filePath));
        });
        if (
            localFiles.length !== parsed.assets.length ||
            localFiles.some((file, index) => {
                const stagedAsset = parsed.assets[index];
                return (
                    !stagedAsset ||
                    stagedAsset.name !== file.name ||
                    stagedAsset.size !== file.size ||
                    stagedAsset.sha256 !== localSha256ByName.get(file.name)
                );
            })
        ) {
            throw new Error(`Staged mirror manifest ${manifestKey} does not match local artifacts in ${artifactDirectory}`);
        }
    }
    return {
        assets: parsed.assets,
        manifest,
    };
}

/** @param {unknown} etag @returns {string} */
export function normalizeEtag(etag) {
    return typeof etag === 'string' ? etag.trim().replace(/^"|"$/gu, '').toLowerCase() : '';
}

/** @param {Buffer[]} partMd5Digests @returns {string} */
export function computeCompositeEtag(partMd5Digests) {
    const compositeMd5 = createHash('md5').update(Buffer.concat(partMd5Digests)).digest('hex');
    return `${compositeMd5}-${partMd5Digests.length}`;
}

/** @param {string} message @returns {Error} */
function createBodyTimeoutError(message) {
    const error = new Error(message);
    error.name = 'TimeoutError';
    return error;
}

/** @param {string} prefix @returns {string} */
function validateDrillCleanupPrefix(prefix) {
    if (typeof prefix !== 'string' || !prefix.startsWith(DRILL_PREFIX) || !MIRROR_PREFIX_PATTERN.test(prefix)) {
        throw new Error(`Refusing to clean a non-drill mirror prefix: ${prefix ?? ''}`);
    }
    return prefix;
}

/** @param {TMirrorClient} client @param {string} bucket @param {string} key @param {number} expectedSize @param {string} expectedSha256 @param {number} retryDelayMs @param {IBodyReadTimeouts} [bodyReadTimeouts] @returns {Promise<boolean>} */
async function objectMatches(
    client,
    bucket,
    key,
    expectedSize,
    expectedSha256,
    retryDelayMs,
    bodyReadTimeouts = MIRROR_BODY_READ_TIMEOUTS,
) {
    const actual = await retryTransient(
        async () => {
            const result = await client.send(
                new GetObjectCommand({
                    Bucket: bucket,
                    Key: key,
                }),
            );
            return hashObjectBody(result.Body, bodyReadTimeouts);
        },
        {
            label: `Verification read of ${key}`,
            retryDelayMs,
            verb: 're-reading it',
        },
    );
    return actual.size === expectedSize && actual.sha256 === expectedSha256;
}

/** @param {TMirrorClient} client @param {string} bucket @param {string} key @param {number} expectedSize @param {string} expectedSha256 @param {number} retryDelayMs @param {IBodyReadTimeouts} [bodyReadTimeouts] @returns {Promise<void>} */
async function verifyUpload(client, bucket, key, expectedSize, expectedSha256, retryDelayMs, bodyReadTimeouts = MIRROR_BODY_READ_TIMEOUTS) {
    if (!(await objectMatches(client, bucket, key, expectedSize, expectedSha256, retryDelayMs, bodyReadTimeouts))) {
        throw new Error(`Mirror verification failed for ${key}`);
    }
}

/** @param {TMirrorClient} client @param {string} bucket @param {string} key @param {{expectedSize: number, expectedEtag: string, expectedSha256: string, retryDelayMs: number}} expected @returns {Promise<void>} */
async function verifyUploadedObjectHead(client, bucket, key, { expectedSize, expectedEtag, expectedSha256, retryDelayMs }) {
    const head = await retryTransient(
        () =>
            client.send(
                new HeadObjectCommand({
                    Bucket: bucket,
                    Key: key,
                }),
            ),
        {
            label: `Verification head of ${key}`,
            retryDelayMs,
            verb: 're-checking it',
        },
    );
    const actualEtag = normalizeEtag(head.ETag);
    const actualSha256 = head.Metadata?.sha256;
    if (head.ContentLength !== expectedSize || actualEtag !== expectedEtag || actualSha256 !== expectedSha256) {
        throw new Error(
            `Mirror verification failed for ${key} ` +
                `(length=${String(head.ContentLength)}/${expectedSize}, etag=${actualEtag || 'missing'}/${expectedEtag}, sha256=${actualSha256 ?? 'missing'}/${expectedSha256})`,
        );
    }
}

/**
 * Reads an S3 body stream with an explicit AbortController total deadline and
 * per-chunk idle timeout so stalled streams fail fast instead of hanging.
 *
 * @param {unknown} body
 * @param {IBodyReadTimeouts} [timeouts]
 * @returns {Promise<Buffer>}
 */
async function readBoundedObjectBodyBytes(body, timeouts = MIRROR_BODY_READ_TIMEOUTS) {
    if (!body) {
        throw new Error('Mirror object response has no body');
    }
    if (typeof body === 'string' || Buffer.isBuffer(body) || ArrayBuffer.isView(body)) {
        return typeof body === 'string' || Buffer.isBuffer(body)
            ? Buffer.from(body)
            : Buffer.from(body.buffer, body.byteOffset, body.byteLength);
    }
    const objectBody = typeof body === 'object' && body !== null ? /** @type {IMirrorBody} */ (body) : null;
    const totalTimeoutMs = timeouts.totalTimeoutMs ?? MIRROR_BODY_READ_TIMEOUTS.totalTimeoutMs;
    const idleTimeoutMs = timeouts.idleTimeoutMs ?? MIRROR_BODY_READ_TIMEOUTS.idleTimeoutMs;

    const controller = new AbortController();
    /** @type {ReturnType<typeof setTimeout> | undefined} */
    let totalTimer;
    if (totalTimeoutMs > 0 && Number.isFinite(totalTimeoutMs)) {
        totalTimer = setTimeout(() => {
            controller.abort(createBodyTimeoutError(`Mirror object body read timed out after ${totalTimeoutMs}ms`));
        }, totalTimeoutMs);
        totalTimer.unref?.();
    }

    /** @template T @param {Promise<T>} promise @param {number} stepTimeoutMs @param {string} stepMessage @returns {Promise<T>} */
    const raceBounded = async (promise, stepTimeoutMs, stepMessage) => {
        if (controller.signal.aborted) {
            throw controller.signal.reason instanceof Error ? controller.signal.reason : createBodyTimeoutError(stepMessage);
        }
        /** @type {ReturnType<typeof setTimeout> | undefined} */
        let idleTimer;
        /** @type {() => void} */
        let onAbort = () => {};
        const abortPromise = new Promise((_, reject) => {
            onAbort = () => {
                reject(controller.signal.reason instanceof Error ? controller.signal.reason : createBodyTimeoutError(stepMessage));
            };
            controller.signal.addEventListener('abort', onAbort, { once: true });
        });
        if (stepTimeoutMs > 0 && Number.isFinite(stepTimeoutMs)) {
            idleTimer = setTimeout(() => {
                controller.abort(createBodyTimeoutError(stepMessage));
            }, stepTimeoutMs);
            idleTimer.unref?.();
        }
        try {
            return /** @type {T} */ (await Promise.race([promise, abortPromise]));
        } catch (error) {
            promise.catch(() => {});
            throw error;
        } finally {
            if (idleTimer !== undefined) {
                clearTimeout(idleTimer);
            }
            controller.signal.removeEventListener('abort', onAbort);
        }
    };

    try {
        if (objectBody && typeof objectBody[Symbol.asyncIterator] === 'function') {
            const iterator = /** @type {IAsyncMirrorBody} */ (objectBody)[Symbol.asyncIterator]();
            /** @type {Buffer[]} */
            const chunks = [];
            try {
                while (true) {
                    const next = await raceBounded(
                        iterator.next(),
                        idleTimeoutMs,
                        `Mirror object body read stalled for ${idleTimeoutMs}ms`,
                    );
                    if (next.done) {
                        break;
                    }
                    const chunk = next.value;
                    const bytes =
                        Buffer.isBuffer(chunk) || typeof chunk === 'string'
                            ? Buffer.from(chunk)
                            : Buffer.from(/** @type {Uint8Array} */ (chunk));
                    chunks.push(bytes);
                }
            } catch (error) {
                void iterator.return?.().catch(() => {});
                throw error;
            }
            return Buffer.concat(chunks);
        }
        if (objectBody && typeof objectBody.transformToByteArray === 'function') {
            const rawBytes = await raceBounded(
                objectBody.transformToByteArray(),
                totalTimeoutMs,
                `Mirror object body read timed out after ${totalTimeoutMs}ms`,
            );
            return Buffer.from(rawBytes);
        }
        if (objectBody && typeof objectBody.transformToString === 'function') {
            const rawString = await raceBounded(
                objectBody.transformToString(),
                totalTimeoutMs,
                `Mirror object body read timed out after ${totalTimeoutMs}ms`,
            );
            return Buffer.from(rawString, 'utf8');
        }
        throw new Error('Mirror object response body cannot be read');
    } finally {
        if (totalTimer !== undefined) {
            clearTimeout(totalTimer);
        }
    }
}

/** @param {unknown} body @param {IBodyReadTimeouts} [timeouts] @returns {Promise<string>} */
async function readObjectBodyText(body, timeouts = MIRROR_BODY_READ_TIMEOUTS) {
    const bytes = await readBoundedObjectBodyBytes(body, timeouts);
    return bytes.toString('utf8');
}

/** @param {unknown} body @param {IBodyReadTimeouts} [timeouts] @returns {Promise<IObjectDigest>} */
export async function hashObjectBody(body, timeouts = MIRROR_BODY_READ_TIMEOUTS) {
    if (!body) {
        throw new Error('Mirror object response has no body');
    }
    const objectBody = typeof body === 'object' && body !== null ? /** @type {IMirrorBody} */ (body) : null;
    if (objectBody && typeof objectBody[Symbol.asyncIterator] === 'function') {
        const totalTimeoutMs = timeouts.totalTimeoutMs ?? MIRROR_BODY_READ_TIMEOUTS.totalTimeoutMs;
        const idleTimeoutMs = timeouts.idleTimeoutMs ?? MIRROR_BODY_READ_TIMEOUTS.idleTimeoutMs;
        const controller = new AbortController();
        /** @type {ReturnType<typeof setTimeout> | undefined} */
        let totalTimer;
        if (totalTimeoutMs > 0 && Number.isFinite(totalTimeoutMs)) {
            totalTimer = setTimeout(() => {
                controller.abort(createBodyTimeoutError(`Mirror object body read timed out after ${totalTimeoutMs}ms`));
            }, totalTimeoutMs);
            totalTimer.unref?.();
        }
        const hash = createHash('sha256');
        let size = 0;
        const iterator = /** @type {IAsyncMirrorBody} */ (objectBody)[Symbol.asyncIterator]();
        try {
            while (true) {
                if (controller.signal.aborted) {
                    throw controller.signal.reason instanceof Error
                        ? controller.signal.reason
                        : createBodyTimeoutError(`Mirror object body read timed out after ${totalTimeoutMs}ms`);
                }
                /** @type {ReturnType<typeof setTimeout> | undefined} */
                let idleTimer;
                /** @type {() => void} */
                let onAbort = () => {};
                const abortPromise = new Promise((_, reject) => {
                    onAbort = () => {
                        reject(
                            controller.signal.reason instanceof Error
                                ? controller.signal.reason
                                : createBodyTimeoutError(`Mirror object body read timed out after ${totalTimeoutMs}ms`),
                        );
                    };
                    controller.signal.addEventListener('abort', onAbort, { once: true });
                });
                const nextPromise = iterator.next();
                if (idleTimeoutMs > 0 && Number.isFinite(idleTimeoutMs)) {
                    idleTimer = setTimeout(() => {
                        controller.abort(createBodyTimeoutError(`Mirror object body read stalled for ${idleTimeoutMs}ms`));
                    }, idleTimeoutMs);
                    idleTimer.unref?.();
                }
                let next;
                try {
                    next = /** @type {IteratorResult<unknown>} */ (await Promise.race([nextPromise, abortPromise]));
                } catch (error) {
                    nextPromise.catch(() => {});
                    throw error;
                } finally {
                    if (idleTimer !== undefined) {
                        clearTimeout(idleTimer);
                    }
                    controller.signal.removeEventListener('abort', onAbort);
                }
                if (next.done) {
                    break;
                }
                const chunk = next.value;
                const bytes =
                    Buffer.isBuffer(chunk) || typeof chunk === 'string'
                        ? Buffer.from(chunk)
                        : Buffer.from(/** @type {Uint8Array} */ (chunk));
                hash.update(bytes);
                size += bytes.byteLength;
            }
        } catch (error) {
            void iterator.return?.().catch(() => {});
            throw error;
        } finally {
            if (totalTimer !== undefined) {
                clearTimeout(totalTimer);
            }
        }
        return {
            sha256: hash.digest('hex'),
            size,
        };
    }
    const bytes = await readBoundedObjectBodyBytes(body, timeouts);
    return {
        sha256: createHash('sha256').update(bytes).digest('hex'),
        size: bytes.byteLength,
    };
}

/** @param {TMirrorClient} client @param {string} bucket @param {string} key @param {number} expectedSize @param {string} expectedSha256 @param {number} retryDelayMs @param {{bodyReadTimeouts: IBodyReadTimeouts, keyPreExists: boolean}} options @returns {Promise<'match' | 'mismatch' | 'missing'>} */
async function immutableUploadState(client, bucket, key, expectedSize, expectedSha256, retryDelayMs, { bodyReadTimeouts, keyPreExists }) {
    if (!keyPreExists) {
        return 'missing';
    }
    try {
        return (await objectMatches(client, bucket, key, expectedSize, expectedSha256, retryDelayMs, bodyReadTimeouts))
            ? 'match'
            : 'mismatch';
    } catch (error) {
        if (isMirrorError(error) && (error.$metadata?.httpStatusCode === 404 || error.name === 'NoSuchKey' || error.name === 'NotFound')) {
            return 'missing';
        }
        throw error;
    }
}

/** @param {TMirrorClient} client @param {string} bucket @param {string} key @param {{filePath: string, name: string, size: number}} file @param {{bodyReadTimeouts: IBodyReadTimeouts, keyPreExists: boolean, partBytes: number, readBackThresholdBytes: number, retryDelayMs: number}} upload @returns {Promise<IMirrorAsset>} */
async function mirrorImmutableAsset(client, bucket, key, { filePath, name, size }, upload) {
    const sha256 = await hashFile(filePath);
    const checkStartedAt = Date.now();
    const existingState = await immutableUploadState(client, bucket, key, size, sha256, upload.retryDelayMs, {
        bodyReadTimeouts: upload.bodyReadTimeouts,
        keyPreExists: upload.keyPreExists,
    });
    if (existingState === 'match') {
        console.log(`Already verified ${name} (${size} bytes, read-back ${elapsedSeconds(checkStartedAt)}s)`);
    } else if (existingState === 'mismatch') {
        throw new Error(`Immutable mirror object mismatch for ${key}`);
    } else {
        console.log(`Uploading ${name} (${size} bytes)`);
        await putImmutableFile(
            client,
            bucket,
            key,
            {
                filePath,
                name,
                sha256,
                size,
            },
            upload,
        );
    }
    return {
        name,
        size,
        sha256,
    };
}

// The upload and the verification phase are timed apart so a stalled release log
// names the phase that stalled.
/** @param {TMirrorClient} client @param {string} bucket @param {string} key @param {() => Promise<IUploadReceipt>} upload @param {number} expectedSize @param {string} expectedSha256 @param {number} retryDelayMs @param {{bodyReadTimeouts?: IBodyReadTimeouts | undefined, useHeadVerification?: boolean | undefined}} [options] @returns {Promise<{uploadSeconds: string, verifySeconds: string, verifyMode: 'head' | 'read-back'}>} */
async function putImmutableObject(
    client,
    bucket,
    key,
    upload,
    expectedSize,
    expectedSha256,
    retryDelayMs,
    { bodyReadTimeouts = MIRROR_BODY_READ_TIMEOUTS, useHeadVerification = false } = {},
) {
    const uploadStartedAt = Date.now();
    /** @type {unknown} */
    let conflict = null;
    /** @type {IUploadReceipt | null} */
    let receipt = null;
    try {
        receipt = await upload();
    } catch (error) {
        if (!isConditionalWriteConflict(error)) {
            throw error;
        }
        conflict = error;
    }
    const uploadSeconds = elapsedSeconds(uploadStartedAt);
    const verifyStartedAt = Date.now();
    if (conflict === null) {
        if (useHeadVerification) {
            if (!receipt?.expectedEtag || normalizeEtag(receipt.putEtag) !== receipt.expectedEtag) {
                throw new Error(
                    `Mirror upload ETag mismatch for ${key}: expected ${receipt?.expectedEtag ?? 'unknown'}, got ${normalizeEtag(receipt?.putEtag) || 'missing'}`,
                );
            }
            await verifyUploadedObjectHead(client, bucket, key, {
                expectedEtag: receipt.expectedEtag,
                expectedSha256,
                expectedSize,
                retryDelayMs,
            });
            return {
                uploadSeconds,
                verifySeconds: elapsedSeconds(verifyStartedAt),
                verifyMode: 'head',
            };
        }
        await verifyUpload(client, bucket, key, expectedSize, expectedSha256, retryDelayMs, bodyReadTimeouts);
    } else if (!(await objectMatches(client, bucket, key, expectedSize, expectedSha256, retryDelayMs, bodyReadTimeouts))) {
        throw new Error(`Immutable mirror object mismatch for ${key}`, { cause: conflict });
    }
    return {
        uploadSeconds,
        verifySeconds: elapsedSeconds(verifyStartedAt),
        verifyMode: 'read-back',
    };
}

/** @param {TMirrorClient} client @param {string} bucket @param {string} key @param {{filePath: string, name: string, sha256: string, size: number}} file @param {{bodyReadTimeouts: IBodyReadTimeouts, partBytes: number, readBackThresholdBytes: number, retryDelayMs: number}} upload @returns {Promise<void>} */
async function putImmutableFile(
    client,
    bucket,
    key,
    { filePath, name, sha256, size },
    { bodyReadTimeouts, partBytes, readBackThresholdBytes, retryDelayMs },
) {
    const partCount = Math.ceil(size / partBytes);
    const useHeadVerification = size >= readBackThresholdBytes;
    for (let attempt = 1; attempt <= UPLOAD_ATTEMPTS; attempt += 1) {
        const startedAt = Date.now();
        try {
            const { uploadSeconds, verifySeconds, verifyMode } = await putImmutableObject(
                client,
                bucket,
                key,
                () =>
                    partCount > 1
                        ? uploadMultipart(client, bucket, key, {
                              filePath,
                              name,
                              partBytes,
                              partCount,
                              retryDelayMs,
                              sha256,
                              size,
                          })
                        : uploadWhole(client, bucket, key, {
                              filePath,
                              name,
                              sha256,
                              size,
                          }),
                size,
                sha256,
                retryDelayMs,
                {
                    bodyReadTimeouts,
                    useHeadVerification,
                },
            );
            console.log(
                `Uploaded ${name} in ${elapsedSeconds(startedAt)}s ` +
                    `(upload ${uploadSeconds}s, ${verifyMode} ${verifySeconds}s${partCount > 1 ? `, ${partCount} parts` : ''})`,
            );
            return;
        } catch (error) {
            if (attempt === UPLOAD_ATTEMPTS || !isTransientTransferError(error)) {
                throw error;
            }
            const reason = getCliErrorMessage(error);
            console.warn(
                `Upload of ${name} failed after ${elapsedSeconds(startedAt)}s (${reason}); ` +
                    `retrying (${attempt + 1}/${UPLOAD_ATTEMPTS}).`,
            );
            await delay(retryDelayMs * attempt);
        }
    }
}

/** @param {TMirrorClient} client @param {string} bucket @param {string} key @param {{filePath: string, name: string, sha256: string, size: number}} parameters @returns {Promise<IUploadReceipt>} */
async function uploadWhole(client, bucket, key, { filePath, name, sha256, size }) {
    const body = await readFile(filePath);
    if (body.length !== size) {
        throw new Error(`Mirror source file size changed during upload for ${key}: expected ${size}, got ${body.length}`);
    }
    const actualSha256 = createHash('sha256').update(body).digest('hex');
    if (actualSha256 !== sha256) {
        throw new Error(`Mirror source file SHA-256 changed during upload for ${key}: expected ${sha256}, got ${actualSha256}`);
    }
    const md5Digest = createHash('md5').update(body).digest();
    const expectedEtag = md5Digest.toString('hex');
    const response = await client.send(
        new PutObjectCommand({
            Bucket: bucket,
            Key: key,
            Body: body,
            ContentLength: size,
            ContentMD5: md5Digest.toString('base64'),
            ContentType: contentTypeFor(name),
            CacheControl: IMMUTABLE_CACHE_CONTROL,
            Metadata: { sha256 },
            IfNoneMatch: '*',
        }),
    );
    if (response?.ETag && normalizeEtag(response.ETag) !== expectedEtag) {
        throw new Error(`Mirror returned mismatched ETag for ${key}: expected ${expectedEtag}, got ${normalizeEtag(response.ETag)}`);
    }
    return {
        expectedEtag,
        putEtag: response?.ETag,
    };
}

// One HTTP request per part keeps a stalled connection from costing more
// than one part's timeout, and the conditional completion keeps the object
// immutable exactly like the single-request path.
/** @param {TMirrorClient} client @param {string} bucket @param {string} key @param {{filePath: string, name: string, partBytes: number, partCount: number, retryDelayMs: number, sha256: string, size: number}} parameters @returns {Promise<IUploadReceipt>} */
async function uploadMultipart(client, bucket, key, { filePath, name, partBytes, partCount, retryDelayMs, sha256, size }) {
    const { UploadId: uploadId } = await client.send(
        new CreateMultipartUploadCommand({
            Bucket: bucket,
            Key: key,
            ContentType: contentTypeFor(name),
            CacheControl: IMMUTABLE_CACHE_CONTROL,
            Metadata: { sha256 },
        }),
    );
    if (!uploadId) {
        throw new Error(`Mirror returned no multipart upload id for ${key}`);
    }
    const file = await open(filePath, 'r');
    try {
        const beforeStat = await file.stat();
        const { parts, partMd5Digests } = await uploadParts(client, bucket, key, uploadId, {
            file,
            name,
            partBytes,
            partCount,
            retryDelayMs,
            size,
        });
        const afterStat = await file.stat();
        if (
            beforeStat.size !== size ||
            afterStat.size !== size ||
            beforeStat.mtimeMs !== afterStat.mtimeMs ||
            beforeStat.ino !== afterStat.ino
        ) {
            throw new Error(`Mirror source file changed during multipart upload for ${key}`);
        }
        const expectedEtag = computeCompositeEtag(partMd5Digests);
        const completion = await retryTransient(
            () =>
                client.send(
                    new CompleteMultipartUploadCommand({
                        Bucket: bucket,
                        Key: key,
                        UploadId: uploadId,
                        MultipartUpload: { Parts: parts },
                        IfNoneMatch: '*',
                    }),
                ),
            {
                label: `Completion of ${name}`,
                retryDelayMs,
                verb: 'repeating it',
            },
        );
        if (completion?.ETag && normalizeEtag(completion.ETag) !== expectedEtag) {
            throw new Error(
                `Mirror returned mismatched composite ETag for ${key}: expected ${expectedEtag}, got ${normalizeEtag(completion.ETag)}`,
            );
        }
        return {
            expectedEtag,
            putEtag: completion?.ETag,
        };
    } catch (error) {
        await abortMultipartUpload(client, bucket, key, uploadId);
        throw error;
    } finally {
        await file.close();
    }
}

/** @param {TMirrorClient} client @param {string} bucket @param {string} key @param {string} uploadId @param {{file: import('node:fs/promises').FileHandle, name: string, partBytes: number, partCount: number, retryDelayMs: number, size: number}} parameters @returns {Promise<{parts: {ETag: string, PartNumber: number}[], partMd5Digests: Buffer[]}>} */
async function uploadParts(client, bucket, key, uploadId, { file, name, partBytes, partCount, retryDelayMs, size }) {
    /** @type {{ETag: string, PartNumber: number}[]} */
    const parts = new Array(partCount);
    /** @type {Buffer[]} */
    const partMd5Digests = new Array(partCount);
    let nextIndex = 0;
    let failed = false;
    const worker = async () => {
        while (!failed && nextIndex < partCount) {
            const index = nextIndex;
            nextIndex += 1;
            const offset = index * partBytes;
            const length = Math.min(partBytes, size - offset);
            const body = Buffer.alloc(length);
            const { bytesRead } = await file.read(body, 0, length, offset);
            if (bytesRead !== length) {
                throw new Error(`Short read of ${key} at byte ${offset}: expected ${length}, got ${bytesRead}`);
            }
            const partMd5Digest = createHash('md5').update(body).digest();
            const expectedPartEtag = partMd5Digest.toString('hex');
            const partContentMd5 = partMd5Digest.toString('base64');
            const { ETag } = await sendPart(
                client,
                () =>
                    new UploadPartCommand({
                        Bucket: bucket,
                        Key: key,
                        UploadId: uploadId,
                        PartNumber: index + 1,
                        Body: body,
                        ContentLength: length,
                        ContentMD5: partContentMd5,
                    }),
                {
                    name,
                    partNumber: index + 1,
                    retryDelayMs,
                },
            );
            if (!ETag) {
                throw new Error(`Mirror returned no ETag for part ${index + 1} of ${key}`);
            }
            if (normalizeEtag(ETag) !== expectedPartEtag) {
                throw new Error(
                    `Mirror returned mismatched ETag for part ${index + 1} of ${key}: expected ${expectedPartEtag}, got ${normalizeEtag(ETag)}`,
                );
            }
            partMd5Digests[index] = partMd5Digest;
            parts[index] = {
                ETag,
                PartNumber: index + 1,
            };
        }
    };
    const outcomes = await Promise.allSettled(
        Array.from({ length: Math.min(MULTIPART_CONCURRENCY, partCount) }, () =>
            worker().catch((error) => {
                failed = true;
                throw error;
            }),
        ),
    );
    const failure = outcomes.find((outcome) => outcome.status === 'rejected');
    if (failure) {
        throw failure.reason;
    }
    return { parts, partMd5Digests };
}

/** @param {TMirrorClient} client @param {() => UploadPartCommand} createCommand @param {{name: string, partNumber: number, retryDelayMs: number}} parameters @returns {Promise<{ETag?: string | undefined}>} */
async function sendPart(client, createCommand, { name, partNumber, retryDelayMs }) {
    return retryTransient(() => client.send(createCommand()), {
        label: `Part ${partNumber} of ${name}`,
        retryDelayMs,
        verb: 'resending it',
    });
}

// One transient failure costs one request, never the whole file: a stalled
// part is resent on the same multipart upload, a stalled completion is
// repeated for the same upload id, and a stalled verification read is read
// again. On 2026-09-11 every stall restarted the whole artifact: the core
// mirror stage ran out of its 40-minute budget on 12 assets, and after parts
// alone were covered, a 184 MB asset still restarted twice from
// its completion and verification calls.
/** @template T @param {() => Promise<T>} action @param {{label: string, retryDelayMs: number, verb: string}} parameters @returns {Promise<T>} */
async function retryTransient(action, { label, retryDelayMs, verb }) {
    for (let attempt = 1; ; attempt += 1) {
        const startedAt = Date.now();
        try {
            return await action();
        } catch (error) {
            if (attempt === UPLOAD_ATTEMPTS || !isTransientTransferError(error)) {
                throw error;
            }
            const reason = getCliErrorMessage(error);
            console.warn(
                `${label} failed after ${elapsedSeconds(startedAt)}s (${reason}); ` + `${verb} (${attempt + 1}/${UPLOAD_ATTEMPTS}).`,
            );
            await delay(retryDelayMs * attempt);
        }
    }
}

/** @param {TMirrorClient} client @param {string} bucket @param {string} key @param {string} uploadId @returns {Promise<void>} */
async function abortMultipartUpload(client, bucket, key, uploadId) {
    try {
        await client.send(
            new AbortMultipartUploadCommand({
                Bucket: bucket,
                Key: key,
                UploadId: uploadId,
            }),
        );
    } catch (error) {
        const reason = getCliErrorMessage(error);
        console.warn(`Could not abort multipart upload ${uploadId} for ${key} (${reason}); the bucket lifecycle rule reclaims it.`);
    }
}

/** @param {number} startedAt @returns {string} */
function elapsedSeconds(startedAt) {
    return ((Date.now() - startedAt) / 1000).toFixed(1);
}

/** @param {unknown} error @returns {boolean} */
function isTransientTransferError(error) {
    const status = isMirrorError(error) ? error.$metadata?.httpStatusCode : undefined;
    return (
        isMirrorError(error) &&
        (error.name === 'TimeoutError' ||
            TRANSIENT_TRANSFER_ERROR_CODES.has(String(error.code)) ||
            (typeof status === 'number' && status >= 500))
    );
}

/** @param {unknown} error @returns {boolean} */
function isConditionalWriteConflict(error) {
    return (
        isMirrorError(error) &&
        (error.$metadata?.httpStatusCode === 409 ||
            error.$metadata?.httpStatusCode === 412 ||
            error.name === 'ConditionalRequestConflict' ||
            error.name === 'PreconditionFailed')
    );
}

/** @param {TMirrorClient} client @param {string} bucket @param {string} key @param {string} body @param {string} cacheControl @param {number} retryDelayMs @param {{bodyReadTimeouts?: IBodyReadTimeouts | undefined, keyPreExists?: boolean | undefined}} [options] @returns {Promise<void>} */
async function putImmutableJson(
    client,
    bucket,
    key,
    body,
    cacheControl,
    retryDelayMs,
    { bodyReadTimeouts = MIRROR_BODY_READ_TIMEOUTS, keyPreExists = false } = {},
) {
    const bodyBytes = Buffer.from(body, 'utf8');
    const size = bodyBytes.byteLength;
    const sha256 = createHash('sha256').update(bodyBytes).digest('hex');
    const md5Digest = createHash('md5').update(bodyBytes).digest();
    const expectedEtag = md5Digest.toString('hex');
    const existingState = await immutableUploadState(client, bucket, key, size, sha256, retryDelayMs, {
        bodyReadTimeouts,
        keyPreExists,
    });
    if (existingState === 'match') {
        return;
    }
    if (existingState === 'mismatch') {
        throw new Error(`Immutable mirror object mismatch for ${key}`);
    }
    await putImmutableObject(
        client,
        bucket,
        key,
        async () => {
            const response = await client.send(
                new PutObjectCommand({
                    Bucket: bucket,
                    Key: key,
                    Body: body,
                    ContentLength: size,
                    ContentMD5: md5Digest.toString('base64'),
                    ContentType: 'application/json; charset=utf-8',
                    CacheControl: cacheControl,
                    Metadata: { sha256 },
                    IfNoneMatch: '*',
                }),
            );
            return {
                expectedEtag,
                putEtag: response?.ETag,
            };
        },
        size,
        sha256,
        retryDelayMs,
        {
            bodyReadTimeouts,
            useHeadVerification: false,
        },
    );
}

/** @param {TMirrorClient} client @param {string} bucket @param {string} releasePrefix @param {string} releaseTag @param {string} manifest @param {IStableChannel | null} previousChannel @returns {Promise<{key: string, releasePrefix: string, etag: string, transaction: IReleaseTransaction}>} */
async function prepareReleaseTransaction(client, bucket, releasePrefix, releaseTag, manifest, previousChannel) {
    const key = transactionKey(releasePrefix, releaseTag);
    const artifactIdentity = createHash('sha256').update(manifest).digest('hex');
    const existing = await readReleaseTransaction(client, bucket, releasePrefix, releaseTag);
    if (existing) {
        if (existing.transaction.artifactIdentity !== artifactIdentity) {
            throw new Error(`Release transaction artifact identity changed for ${releaseTag}`);
        }
        return existing;
    }
    /** @type {IReleaseTransaction} */
    const transaction = {
        schemaVersion: 1,
        releaseTag,
        artifactIdentity,
        previousChannel,
        activatedChannel: null,
        promotion: 'pending',
    };
    const response = await client
        .send(
            new PutObjectCommand({
                Bucket: bucket,
                Key: key,
                Body: JSON.stringify(transaction),
                ContentType: 'application/json; charset=utf-8',
                CacheControl: 'no-cache, no-store, must-revalidate',
                IfNoneMatch: '*',
            }),
        )
        .catch(async (error) => {
            if (!isConditionalWriteConflict(error)) {
                throw error;
            }
            const concurrent = await readReleaseTransaction(client, bucket, releasePrefix, releaseTag);
            if (!concurrent || concurrent.transaction.artifactIdentity !== artifactIdentity) {
                throw new Error(`Release transaction changed while publishing ${releaseTag}`, { cause: error });
            }
            return { ETag: concurrent.etag };
        });
    if (!response.ETag) {
        throw new Error('Release transaction object response has no ETag');
    }
    return {
        key,
        releasePrefix,
        etag: response.ETag,
        transaction,
    };
}

/** @param {TMirrorClient} client @param {string} bucket @param {string} releasePrefix @param {string} releaseTag @returns {Promise<{key: string, releasePrefix: string, etag: string, transaction: IReleaseTransaction} | null>} */
async function readReleaseTransaction(client, bucket, releasePrefix, releaseTag) {
    const key = transactionKey(releasePrefix, releaseTag);
    try {
        const response = await client.send(
            new GetObjectCommand({
                Bucket: bucket,
                Key: key,
            }),
        );
        const raw = await response.Body?.transformToString();
        if (typeof raw !== 'string' || !response.ETag) {
            throw new Error('Release transaction object is incomplete');
        }
        const transaction = JSON.parse(raw);
        if (transaction?.schemaVersion !== 1 || transaction.releaseTag !== releaseTag) {
            throw new Error('Release transaction object is invalid');
        }
        return {
            key,
            releasePrefix,
            etag: response.ETag,
            transaction,
        };
    } catch (error) {
        if (isMirrorError(error) && (error.$metadata?.httpStatusCode === 404 || error.name === 'NoSuchKey')) {
            return null;
        }
        throw error;
    }
}

/** @param {TMirrorClient} client @param {string} bucket @param {{key: string, releasePrefix: string, etag: string, transaction: IReleaseTransaction}} current @param {IStableChannel} activatedChannel @returns {Promise<void>} */
async function updateReleaseTransaction(client, bucket, current, activatedChannel) {
    let response;
    try {
        response = await client.send(
            new PutObjectCommand({
                Bucket: bucket,
                Key: current.key,
                Body: JSON.stringify({
                    ...current.transaction,
                    activatedChannel,
                }),
                ContentType: 'application/json; charset=utf-8',
                CacheControl: 'no-cache, no-store, must-revalidate',
                IfMatch: current.etag,
            }),
        );
    } catch (error) {
        if (!isConditionalWriteConflict(error)) {
            throw error;
        }
        const concurrent = await readReleaseTransaction(client, bucket, current.releasePrefix, current.transaction.releaseTag);
        if (concurrent?.transaction.activatedChannel?.sha256 !== activatedChannel.sha256) {
            throw error;
        }
        return;
    }
    if (!response.ETag) {
        throw new Error('Release transaction activation update returned no ETag');
    }
}

/** @param {TMirrorClient} client @param {string} bucket @param {{key: string, releasePrefix: string, etag: string, transaction: IReleaseTransaction}} current @returns {Promise<void>} */
async function markReleaseTransactionPublic(client, bucket, current) {
    let response;
    try {
        response = await client.send(
            new PutObjectCommand({
                Bucket: bucket,
                Key: current.key,
                Body: JSON.stringify({
                    ...current.transaction,
                    promotion: 'public',
                }),
                ContentType: 'application/json; charset=utf-8',
                CacheControl: 'no-cache, no-store, must-revalidate',
                IfMatch: current.etag,
            }),
        );
    } catch (error) {
        if (!isConditionalWriteConflict(error)) {
            throw error;
        }
        const concurrent = await readReleaseTransaction(client, bucket, current.releasePrefix, current.transaction.releaseTag);
        if (concurrent?.transaction.promotion === 'public') {
            return;
        }
        throw error;
    }
    if (!response.ETag) {
        throw new Error('Release transaction promotion update returned no ETag');
    }
}

/** @param {unknown} value @param {string} releaseTag @returns {'public' | 'draft' | 'unresolved'} */
function parseGithubReleaseState(value, releaseTag) {
    if (typeof value !== 'object' || value === null) {
        return 'unresolved';
    }
    const state = /** @type {{tagName?: unknown, isDraft?: unknown, assets?: unknown}} */ (value);
    if (state.tagName !== releaseTag || typeof state.isDraft !== 'boolean' || !Array.isArray(state.assets)) {
        return 'unresolved';
    }
    if (!state.assets.some((asset) => typeof asset === 'object' && asset !== null && asset.name === 'SHA256SUMS')) {
        return 'unresolved';
    }
    return state.isDraft ? 'draft' : 'public';
}

/** @param {{releaseTag: string, githubState: unknown, drill?: boolean, environment?: NodeJS.ProcessEnv, client?: TMirrorClient, uploadRetryDelayMs?: number}} options @returns {Promise<'public' | 'draft-restored' | 'unresolved' | 'missing'>} */
export async function reconcileReleasePromotion({
    releaseTag,
    githubState,
    drill = false,
    environment = process.env,
    client: providedClient,
    uploadRetryDelayMs = 5_000,
}) {
    const mirrorPaths = resolveMirrorPaths(environment, { drill });
    const releaseTagPattern = drill ? DRILL_TAG_PATTERN : RELEASE_TAG_PATTERN;
    const { bucket, client } = createMirrorClient(environment, providedClient);
    const current = await readReleaseTransaction(client, bucket, mirrorPaths.releasePrefix, releaseTag);
    if (!current) {
        return 'missing';
    }
    const state = parseGithubReleaseState(githubState, releaseTag);
    if (state === 'unresolved') {
        return 'unresolved';
    }
    if (state === 'public') {
        await markReleaseTransactionPublic(client, bucket, current);
        return 'public';
    }
    const channel = await readStableChannel(client, bucket, mirrorPaths.channelKey, releaseTagPattern);
    const activated = current.transaction.activatedChannel ?? channel;
    if (
        !channel ||
        !activated ||
        activated.tag !== releaseTag ||
        channel.sha256 !== activated.sha256 ||
        channel.sha256 !== current.transaction.artifactIdentity
    ) {
        return 'unresolved';
    }
    if (current.transaction.previousChannel) {
        await restoreStableChannel(
            client,
            bucket,
            current.transaction.previousChannel,
            mirrorPaths.channelKey,
            releaseTagPattern,
            uploadRetryDelayMs,
        );
    } else {
        await client.send(
            new DeleteObjectCommand({
                Bucket: bucket,
                Key: mirrorPaths.channelKey,
                IfMatch: channel.etag,
            }),
        );
    }
    return 'draft-restored';
}

/** @param {string} releasePrefix @param {string} releaseTag @returns {string} */
function transactionKey(releasePrefix, releaseTag) {
    return `${releasePrefix.replace(/releases\/$/u, 'transactions/')}${releaseTag}.json`;
}

/** @param {TMirrorClient} client @param {string} bucket @param {string} body @param {string} releaseTag @param {NodeJS.ProcessEnv} environment @param {string} channelKey @param {RegExp} releaseTagPattern @param {number} retryDelayMs @param {IBodyReadTimeouts} [bodyReadTimeouts] @returns {Promise<boolean>} */
async function publishStableChannel(
    client,
    bucket,
    body,
    releaseTag,
    environment,
    channelKey,
    releaseTagPattern,
    retryDelayMs,
    bodyReadTimeouts = MIRROR_BODY_READ_TIMEOUTS,
) {
    const bodyBytes = Buffer.from(body, 'utf8');
    const sha256 = createHash('sha256').update(bodyBytes).digest('hex');
    const contentMd5 = createHash('md5').update(bodyBytes).digest('base64');
    const size = bodyBytes.byteLength;
    let stableChannelMutationAttempted = false;
    /** @param {unknown} error @returns {unknown} */
    const markStableChannelMutation = (error) => {
        if (!stableChannelMutationAttempted) {
            return error;
        }
        if (isMirrorError(error)) {
            error.stableChannelMutationAttempted = true;
            return error;
        }
        const wrapped = new Error(String(error), { cause: error });
        return Object.assign(wrapped, { stableChannelMutationAttempted: true });
    };
    for (let attempt = 1; attempt <= 5; attempt += 1) {
        const current = await readStableChannel(client, bucket, channelKey, releaseTagPattern);
        if (current && compareReleaseTags(releaseTag, current.tag) < 0 && environment.EVB_ALLOW_RELEASE_ROLLBACK !== '1') {
            throw new Error(`Refusing to move stable mirror backward from ${current.tag} to ${releaseTag}`);
        }
        if (current?.size === size && current.sha256 === sha256) {
            return false;
        }
        if (current && !current.etag) {
            throw new Error('Stable mirror object response has no ETag; refusing an unguarded update');
        }
        try {
            await client.send(
                new PutObjectCommand({
                    Bucket: bucket,
                    Key: channelKey,
                    Body: body,
                    ContentLength: size,
                    ContentMD5: contentMd5,
                    ContentType: 'application/json; charset=utf-8',
                    CacheControl: 'no-cache, no-store, must-revalidate',
                    Metadata: { sha256 },
                    ...(current ? { IfMatch: current.etag } : { IfNoneMatch: '*' }),
                }),
            );
            // The pointer may have changed even if verification fails. Keep
            // the outer transaction informed so it can restore the old value.
            stableChannelMutationAttempted = true;
            await verifyUpload(client, bucket, channelKey, size, sha256, retryDelayMs, bodyReadTimeouts);
            return true;
        } catch (error) {
            if (!isConditionalWriteConflict(error)) {
                throw markStableChannelMutation(error);
            }
            if (attempt === 5) {
                throw markStableChannelMutation(new Error('Stable mirror channel changed repeatedly during publication', { cause: error }));
            }
            await delay(25 * attempt);
        }
    }
    throw new Error('Stable mirror channel publication exhausted its retry budget');
}

/** @param {TMirrorClient} client @param {string} bucket @param {string} channelKey @param {RegExp} releaseTagPattern @returns {Promise<IStableChannel | null>} */
async function readStableChannel(client, bucket, channelKey, releaseTagPattern) {
    let response;
    try {
        response = await client.send(
            new GetObjectCommand({
                Bucket: bucket,
                Key: channelKey,
            }),
        );
    } catch (error) {
        if (isMirrorError(error) && (error.$metadata?.httpStatusCode === 404 || error.name === 'NoSuchKey')) {
            return null;
        }
        throw error;
    }
    const raw = await response.Body?.transformToString();
    if (typeof raw !== 'string') {
        throw new Error('Stable mirror object response has no readable body');
    }
    let parsed;
    try {
        parsed = JSON.parse(raw);
    } catch (error) {
        throw new Error('Stable mirror object is not valid JSON', { cause: error });
    }
    const tag = parsed?.release?.tag;
    if (typeof tag !== 'string' || !releaseTagPattern.test(tag)) {
        throw new Error('Stable mirror object has an invalid release tag');
    }
    return {
        body: raw,
        etag: response.ETag,
        sha256: createHash('sha256').update(raw).digest('hex'),
        size: Buffer.byteLength(raw),
        tag,
    };
}

/** @param {TMirrorClient} client @param {string} bucket @param {IStableChannel} previousChannel @param {string} channelKey @param {RegExp} releaseTagPattern @param {number} retryDelayMs @param {IBodyReadTimeouts} [bodyReadTimeouts] @returns {Promise<void>} */
async function restoreStableChannel(
    client,
    bucket,
    previousChannel,
    channelKey,
    releaseTagPattern,
    retryDelayMs,
    bodyReadTimeouts = MIRROR_BODY_READ_TIMEOUTS,
) {
    const current = await readStableChannel(client, bucket, channelKey, releaseTagPattern);
    if (current?.sha256 === previousChannel.sha256) {
        return;
    }
    if (!current?.etag) {
        throw new Error('Stable mirror rollback found no guarded current channel object');
    }

    const contentMd5 = createHash('md5').update(Buffer.from(previousChannel.body, 'utf8')).digest('base64');
    await client.send(
        new PutObjectCommand({
            Bucket: bucket,
            Key: channelKey,
            Body: previousChannel.body,
            ContentLength: previousChannel.size,
            ContentMD5: contentMd5,
            ContentType: 'application/json; charset=utf-8',
            CacheControl: 'no-cache, no-store, must-revalidate',
            Metadata: { sha256: previousChannel.sha256 },
            IfMatch: current.etag,
        }),
    );
    await verifyUpload(client, bucket, channelKey, previousChannel.size, previousChannel.sha256, retryDelayMs, bodyReadTimeouts);
}

/** @param {TMirrorClient} client @param {string} bucket @param {string} protectedTag @param {string} releasePrefix @param {RegExp} releaseTagPattern @returns {Promise<string[]>} */
async function pruneOldReleases(client, bucket, protectedTag, releasePrefix, releaseTagPattern) {
    const objects = await listAllReleaseObjects(client, bucket, releasePrefix);
    const tags = [
        ...new Set(
            objects.flatMap((object) => {
                const tag = object.Key?.slice(releasePrefix.length).split('/')[0];
                return tag ? [tag] : [];
            }),
        ),
    ]
        .filter((tag) => releaseTagPattern.test(tag))
        .sort(compareReleaseTags)
        .reverse();
    const retainedTags = new Set(tags.slice(0, RETAINED_RELEASE_COUNT));
    retainedTags.add(protectedTag);
    const staleTags = tags.filter((tag) => !retainedTags.has(tag));
    const staleKeys = objects.flatMap((object) => {
        const key = object.Key;
        return key && staleTags.some((tag) => key.startsWith(`${releasePrefix}${tag}/`)) ? [key] : [];
    });

    await deleteMirrorObjects(client, bucket, staleKeys, 'Mirror pruning');
    return staleTags;
}

/** @param {TMirrorClient} client @param {string} bucket @param {string[]} keys @param {string} label @returns {Promise<void>} */
async function deleteMirrorObjects(client, bucket, keys, label) {
    for (let index = 0; index < keys.length; index += 1_000) {
        const batch = keys.slice(index, index + 1_000);
        const result = await client.send(
            new DeleteObjectsCommand({
                Bucket: bucket,
                Delete: {
                    Objects: batch.map((Key) => ({ Key })),
                    Quiet: true,
                },
            }),
        );
        /** @type {import('./s3-sigv4-client.mjs').IDeleteErrorEntry[]} */
        const errors = result.Errors ?? [];
        if (errors.length > 0) {
            throw new Error(`${label} failed for ${errors.map((error) => error.Key ?? 'unknown').join(', ')}`);
        }
    }
}

/** @param {TMirrorClient} client @param {string} bucket @param {string} releasePrefix @returns {Promise<IMirrorObject[]>} */
async function listAllReleaseObjects(client, bucket, releasePrefix) {
    const objects = /** @type {IMirrorObject[]} */ ([]);
    let continuationToken;
    do {
        /** @type {import('./s3-sigv4-client.mjs').IListObjectsV2Output} */
        const page = await client.send(
            new ListObjectsV2Command({
                Bucket: bucket,
                Prefix: releasePrefix,
                ContinuationToken: continuationToken,
            }),
        );
        objects.push(...(page.Contents ?? []));
        continuationToken = page.NextContinuationToken;
    } while (continuationToken);
    return objects;
}

/** @param {string} left @param {string} right @returns {number} */
export function compareReleaseTags(left, right) {
    const leftVersion = parseReleaseVersion(left);
    const rightVersion = parseReleaseVersion(right);
    for (let index = 0; index < 3; index++) {
        const comparison = (leftVersion.core[index] ?? 0) - (rightVersion.core[index] ?? 0);
        if (comparison !== 0) {
            return comparison;
        }
    }
    if (leftVersion.prerelease.length === 0 || rightVersion.prerelease.length === 0) {
        return leftVersion.prerelease.length === rightVersion.prerelease.length ? 0 : leftVersion.prerelease.length === 0 ? 1 : -1;
    }
    const identifierCount = Math.max(leftVersion.prerelease.length, rightVersion.prerelease.length);
    for (let index = 0; index < identifierCount; index++) {
        const leftIdentifier = leftVersion.prerelease[index];
        const rightIdentifier = rightVersion.prerelease[index];
        if (leftIdentifier === undefined || rightIdentifier === undefined) {
            return leftIdentifier === rightIdentifier ? 0 : leftIdentifier === undefined ? -1 : 1;
        }
        const leftNumeric = /^\d+$/u.test(leftIdentifier);
        const rightNumeric = /^\d+$/u.test(rightIdentifier);
        if (leftNumeric && rightNumeric) {
            const comparison = Number(leftIdentifier) - Number(rightIdentifier);
            if (comparison !== 0) {
                return comparison;
            }
        } else if (leftNumeric !== rightNumeric) {
            return leftNumeric ? -1 : 1;
        } else {
            if (leftIdentifier !== rightIdentifier) {
                return leftIdentifier < rightIdentifier ? -1 : 1;
            }
        }
    }
    return 0;
}

/** @param {string} tag @returns {number[]} */
export function versionParts(tag) {
    return parseReleaseVersion(tag).core;
}

/** @param {string} tag @returns {{core: number[], prerelease: string[]}} */
function parseReleaseVersion(tag) {
    const match = /^v(\d+)\.(\d+)\.(\d+)(?:[-.]([0-9A-Za-z][0-9A-Za-z.-]*))?$/u.exec(tag);
    if (!match) {
        throw new Error(`Invalid release tag: ${tag}`);
    }
    return {
        core: [Number(match[1]), Number(match[2]), Number(match[3])],
        prerelease: match[4]?.split('.') ?? [],
    };
}

/** @param {string} filename @returns {string} */
export function contentTypeFor(filename) {
    const extension = basename(filename).toLowerCase().split('.').at(-1);
    return (
        {
            apk: 'application/vnd.android.package-archive',
            blockmap: 'application/octet-stream',
            deb: 'application/vnd.debian.binary-package',
            dmg: 'application/x-apple-diskimage',
            exe: 'application/vnd.microsoft.portable-executable',
            gz: 'application/gzip',
            json: 'application/json',
            sig: 'application/octet-stream',
            yml: 'text/yaml; charset=utf-8',
            zip: 'application/zip',
        }[extension ?? ''] ?? 'application/octet-stream'
    );
}

if (process.argv[1] && import.meta.url === pathToFileURL(process.argv[1]).href) {
    const args = process.argv.slice(2);
    if (args[0] === 'cleanup') {
        if (args.length !== 2) {
            throw new Error('Usage: publish-release-mirror.mjs cleanup <evb-viewer/drill/.../>');
        }
        await cleanupMirrorPrefix({ prefix: args[1] });
    } else if (args[0] === 'reconcile') {
        const [, releaseTag, statePath, ...modes] = args;
        if (!releaseTag || !statePath || modes.some((mode) => mode !== '--drill')) {
            throw new Error('Usage: publish-release-mirror.mjs reconcile <release-tag> <github-state.json> [--drill]');
        }
        const result = await reconcileReleasePromotion({
            releaseTag,
            githubState: JSON.parse(await readFile(statePath, 'utf8')),
            drill: modes.includes('--drill'),
        });
        console.log(`Release reconciliation: ${result}`);
        if (result === 'draft-restored') {
            process.exitCode = 2;
        } else if (result === 'unresolved') {
            process.exitCode = 3;
        } else if (result === 'missing') {
            process.exitCode = 4;
        }
    } else {
        const allowedModes = new Set(['--activate-only', '--drill', '--stage', '--transaction']);
        const firstFlagIndex = args.findIndex((arg) => arg.startsWith('--'));
        const positionals = firstFlagIndex === -1 ? args : args.slice(0, firstFlagIndex);
        const modes = firstFlagIndex === -1 ? [] : args.slice(firstFlagIndex);
        if (modes.some((mode) => !allowedModes.has(mode))) {
            throw new Error(`Unknown mirror publish mode: ${modes.find((mode) => !allowedModes.has(mode))}`);
        }
        const activateOnly = modes.includes('--activate-only');
        const artifactDirectory = activateOnly && positionals.length === 1 ? undefined : positionals[0];
        const releaseTag = activateOnly && positionals.length === 1 ? positionals[0] : positionals[1];
        if (positionals.length > 2 || (!activateOnly && positionals.length !== 2) || (activateOnly && positionals.length === 0)) {
            throw new Error(
                'Usage: publish-release-mirror.mjs [<artifact-directory>] <release-tag> [--drill] [--stage|--activate-only] [--transaction]',
            );
        }
        await publishReleaseMirror({
            artifactDirectory,
            activateOnly,
            drill: modes.includes('--drill'),
            releaseTag,
            publishChannel: !modes.includes('--stage'),
            durableTransaction: modes.includes('--transaction'),
        });
    }
}
