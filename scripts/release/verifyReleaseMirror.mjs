#!/usr/bin/env node

import { GetObjectCommand, HeadObjectCommand } from './s3-sigv4-client.mjs';
import { readFile } from 'node:fs/promises';
import { fileURLToPath } from 'node:url';
import path from 'node:path';
import { setTimeout as wait } from 'node:timers/promises';
import { createMirrorClient } from './publish-release-mirror.mjs';
import { RELEASE_TAG_PATTERN } from './releaseTag.mjs';
import { androidAssetNames, verifyAndroidBlobBytes, verifySignedAndroidManifest } from './androidReleaseArtifacts.mjs';
import {
    DEFAULT_UPDATES_MIRROR_METADATA_URL,
    DEFAULT_UPDATES_MIRROR_RELEASE_BASE_URL,
} from '../../packages/contracts/updateMirrorDefaults.mjs';

/** @param {string} url @param {string} runId @returns {string} */
function mirrorUrl(url, runId) {
    return url
        .replace('evb-viewer/channels/stable.json', `evb-viewer/drill/${runId}/channels/stable.json`)
        .replace('evb-viewer/releases', `evb-viewer/drill/${runId}/releases`);
}

// A gateway status or a rejected fetch is the network, not the mirror's
// content: v0.1.571 failed on one 10 s connect timeout after the release was
// already public. Any other status and every content check fails at once.
const RETRY_DELAYS_MS = [5_000, 15_000];
const RETRYABLE_STATUSES = new Set([502, 503, 504]);
export const ASSET_VERIFY_CONCURRENCY = 8;

/**
 * Runs an async worker across items with bounded concurrency and throws the
 * earliest error by manifest order so diagnostics remain deterministic.
 *
 * @template T
 * @param {T[]} items
 * @param {number} concurrency
 * @param {(item: T) => Promise<void>} worker
 * @returns {Promise<void>}
 */
async function runOrderedWithConcurrency(items, concurrency, worker) {
    let nextIndex = 0;
    let failedIndex = Number.POSITIVE_INFINITY;
    /** @type {unknown} */
    let firstError;
    const width = Math.max(1, Math.min(concurrency, items.length));
    await Promise.all(
        Array.from({ length: width }, async () => {
            while (nextIndex < items.length) {
                const index = nextIndex;
                if (index >= failedIndex) {
                    return;
                }
                nextIndex += 1;
                const item = items[index];
                if (item === undefined) {
                    continue;
                }
                try {
                    await worker(item);
                } catch (error) {
                    if (index < failedIndex) {
                        failedIndex = index;
                        firstError = error;
                    }
                    return;
                }
            }
        }),
    );
    if (failedIndex !== Number.POSITIVE_INFINITY) {
        throw firstError;
    }
}

/** @typedef {(milliseconds: number) => Promise<unknown>} TDelay */
/** @typedef {{fetchFn: typeof fetch, delayFn: TDelay}} IMirrorTransport */

// fetch rejects with a bare "fetch failed" and keeps the reason (reset, DNS,
// TLS, timeout) in its cause; name the request and that reason.
/** @param {IMirrorTransport} transport @param {string} url @param {RequestInit} [init] @returns {Promise<Response>} */
async function request({ fetchFn, delayFn }, url, init) {
    const method = init?.method ?? 'GET';
    for (let attempt = 1; ; attempt += 1) {
        const retryDelayMs = RETRY_DELAYS_MS[attempt - 1];
        let reason;
        try {
            const response = await fetchFn(url, init);
            if (retryDelayMs === undefined || !RETRYABLE_STATUSES.has(response.status)) {
                return response;
            }
            await response.body?.cancel();
            reason = `HTTP ${response.status}`;
        } catch (error) {
            const cause = error instanceof Error && error.cause instanceof Error ? `: ${error.cause.message}` : '';
            reason = `${error instanceof Error ? error.message : String(error)}${cause}`;
            if (retryDelayMs === undefined) {
                throw new Error(`${method} ${url} failed: ${reason}`, {
                    cause: error,
                });
            }
        }
        process.stderr.write(
            `${method} ${url} failed (${reason}); retrying in ${retryDelayMs / 1000}s (${attempt + 1}/${RETRY_DELAYS_MS.length + 1}).\n`,
        );
        await delayFn(retryDelayMs);
    }
}

/** @param {IMirrorTransport} transport @param {string} url @param {RequestInit} [init] @returns {Promise<Response>} */
async function readPublic(transport, url, init) {
    const response = await request(transport, url, init);
    if (!response.ok) {
        throw new Error(`${url} returned HTTP ${response.status}`);
    }
    return response;
}

/** @param {string} releaseBase @param {string} sha256 */
function androidBlobUrl(releaseBase, sha256) {
    return `${releaseBase.replace(/\/releases$/u, '/android-web/blobs/sha256')}/${sha256.slice(0, 2)}/${sha256}.gz`;
}

// Staging verifies all S3 bytes, but that does not exercise the public HTTP gateway.
// Probe one real signed entry before publication, without consulting or changing stable.
/** @param {{artifactDirectory: string, tag: string, trustedKeys: string, certificate: string}} options @param {typeof fetch} [fetchFn] */
export async function probeStagedAndroidRoute(options, fetchFn = fetch) {
    if (!RELEASE_TAG_PATTERN.test(options.tag)) {
        throw new Error('A public Android route probe requires a numeric release tag');
    }
    const names = androidAssetNames(options.tag);
    const manifest = verifySignedAndroidManifest(
        await readFile(path.join(options.artifactDirectory, names.manifest)),
        await readFile(path.join(options.artifactDirectory, names.signature), 'utf8'),
        options,
    );
    const entry = manifest.files.find((/** @type {{path: string}} */ file) => file.path === manifest.entry);
    const url = androidBlobUrl(DEFAULT_UPDATES_MIRROR_RELEASE_BASE_URL, entry.sha256);
    const transport = { fetchFn, delayFn: wait };
    const headers = { 'Accept-Encoding': 'identity' };
    const head = await readPublic(transport, url, { method: 'HEAD', headers });
    if (Number(head.headers.get('content-length')) !== entry.gzSize) {
        throw new Error('Staged Android OTA blob length differs from its signed manifest');
    }
    const response = await readPublic(transport, url, { headers });
    const gzip = Buffer.from(await response.arrayBuffer());
    verifyAndroidBlobBytes(gzip, entry);

    // Resume at the eight-byte gzip trailer. A proxy returning the whole file
    // or stripping Range on the redirect must fail before promotion.
    const start = entry.gzSize - 8;
    const partial = await readPublic(transport, url, { headers: { ...headers, Range: `bytes=${start}-` } });
    if (partial.status !== 206 || partial.headers.get('content-range') !== `bytes ${start}-${entry.gzSize - 1}/${entry.gzSize}`) {
        await partial.body?.cancel();
        throw new Error('Staged Android OTA blob range response is missing or invalid');
    }
    if (!gzip.subarray(start).equals(Buffer.from(await partial.arrayBuffer()))) {
        throw new Error('Staged Android OTA blob range differs from the verified gzip');
    }
}

/** @param {{tag: string, drillRunId?: string, env?: NodeJS.ProcessEnv, fetchFn?: typeof fetch, delayFn?: TDelay, createMirrorClientFn?: typeof createMirrorClient}} options */
async function verifyMirrorObjects({
    tag,
    drillRunId,
    env = process.env,
    fetchFn = fetch,
    delayFn = wait,
    createMirrorClientFn = createMirrorClient,
}) {
    const transport = { fetchFn, delayFn };
    const metadataUrl = drillRunId ? mirrorUrl(DEFAULT_UPDATES_MIRROR_METADATA_URL, drillRunId) : DEFAULT_UPDATES_MIRROR_METADATA_URL;
    const releaseBase = drillRunId
        ? mirrorUrl(DEFAULT_UPDATES_MIRROR_RELEASE_BASE_URL, drillRunId)
        : DEFAULT_UPDATES_MIRROR_RELEASE_BASE_URL;
    let metadata;
    let manifest;
    let publicRoute = true;
    try {
        const channelResponse = await readPublic(transport, metadataUrl);
        metadata = await channelResponse.json();
        if (metadata?.release?.tag !== tag) {
            throw new Error(`Mirror channel points to ${metadata?.release?.tag ?? 'no tag'}, expected ${tag}`);
        }
        const manifestResponse = await readPublic(transport, `${releaseBase}/${encodeURIComponent(tag)}/manifest.json`);
        manifest = await manifestResponse.json();
        if (manifest?.release?.tag !== tag) {
            throw new Error(`Mirror release object points to ${manifest?.release?.tag ?? 'no tag'}, expected ${tag}`);
        }
        if (!Array.isArray(manifest.assets) || manifest.assets.length === 0) {
            throw new Error('Mirror channel has no release asset');
        }
        await runOrderedWithConcurrency(manifest.assets, ASSET_VERIFY_CONCURRENCY, async (asset) => {
            if (typeof asset?.name !== 'string' || asset.name.length === 0) {
                throw new Error('Mirror release asset has no name');
            }
            const assetUrl = `${releaseBase}/${encodeURIComponent(tag)}/${encodeURIComponent(asset.name)}`;
            let assetResponse = await request(transport, assetUrl, { method: 'HEAD' });
            if (!assetResponse.ok) {
                assetResponse = await request(transport, assetUrl, { headers: { Range: 'bytes=0-0' } });
            }
            if (!assetResponse.ok) {
                throw new Error(`Mirror release asset ${asset.name} returned HTTP ${assetResponse.status}`);
            }
        });
        const androidNames = androidAssetNames(tag);
        if (manifest.assets.some((/** @type {{name: string}} */ asset) => asset.name === androidNames.apk)) {
            const base = `${releaseBase}/${encodeURIComponent(tag)}`;
            const [raw, signature] = await Promise.all([
                readPublic(transport, `${base}/${androidNames.manifest}`).then(async (response) =>
                    Buffer.from(await response.arrayBuffer()),
                ),
                readPublic(transport, `${base}/${androidNames.signature}`).then((response) => response.text()),
            ]);
            const ota = verifySignedAndroidManifest(raw, signature, {
                tag,
                trustedKeys: env.EVB_ANDROID_TRUSTED_OTA_KEYS ?? '',
                certificate: env.EVB_ANDROID_SIGNING_CERT_SHA256 ?? '',
            });
            /** @type {Array<{sha256: string, gzSize: number}>} */
            const unique = [
                ...new Map(ota.files.map((/** @type {{sha256: string, gzSize: number}} */ file) => [file.sha256, file])).values(),
            ];
            await runOrderedWithConcurrency(unique, ASSET_VERIFY_CONCURRENCY, async ({ sha256, gzSize }) => {
                const response = await readPublic(transport, androidBlobUrl(releaseBase, sha256), { method: 'HEAD' });
                if (Number(response.headers.get('content-length')) !== gzSize) {
                    throw new Error(`Public Android OTA blob length differs from its signed manifest: ${sha256}`);
                }
            });
        }
    } catch (error) {
        if (!drillRunId) {
            throw error;
        }
        publicRoute = false;
        const { bucket, client } = createMirrorClientFn(env);
        const channelKey = `evb-viewer/drill/${drillRunId}/channels/stable.json`;
        const releaseKey = `evb-viewer/drill/${drillRunId}/releases/${tag}`;
        const channelObject = await client.send(
            new GetObjectCommand({
                Bucket: bucket,
                Key: channelKey,
            }),
        );
        if (!channelObject.Body) {
            throw new Error('Drill mirror channel object has no body', { cause: error });
        }
        metadata = JSON.parse(await channelObject.Body.transformToString());
        if (metadata?.release?.tag !== tag) {
            throw new Error(`Drill mirror channel points to ${metadata?.release?.tag ?? 'no tag'}, expected ${tag}`, { cause: error });
        }
        const manifestObject = await client.send(
            new GetObjectCommand({
                Bucket: bucket,
                Key: `${releaseKey}/manifest.json`,
            }),
        );
        if (!manifestObject.Body) {
            throw new Error('Drill mirror release object has no body', { cause: error });
        }
        manifest = JSON.parse(await manifestObject.Body.transformToString());
        if (manifest?.release?.tag !== tag) {
            throw new Error(`Drill mirror release object points to ${manifest?.release?.tag ?? 'no tag'}, expected ${tag}`, {
                cause: error,
            });
        }
        if (!Array.isArray(manifest.assets) || manifest.assets.length === 0) {
            throw new Error('Drill mirror release object has no asset', { cause: error });
        }
        await runOrderedWithConcurrency(manifest.assets, ASSET_VERIFY_CONCURRENCY, async (asset) => {
            if (typeof asset?.name !== 'string' || asset.name.length === 0) {
                throw new Error('Drill mirror release asset has no name', { cause: error });
            }
            await client.send(
                new HeadObjectCommand({
                    Bucket: bucket,
                    Key: `${releaseKey}/${asset.name}`,
                }),
            );
        });
        const androidNames = androidAssetNames(tag);
        if (manifest.assets.some((/** @type {{name: string}} */ asset) => asset.name === androidNames.apk)) {
            const signed = await client.send(new GetObjectCommand({ Bucket: bucket, Key: `${releaseKey}/${androidNames.manifest}` }));
            const sig = await client.send(new GetObjectCommand({ Bucket: bucket, Key: `${releaseKey}/${androidNames.signature}` }));
            if (!signed.Body || !sig.Body) {
                throw new Error('Signed Android drill metadata is missing', { cause: error });
            }
            const ota = verifySignedAndroidManifest(
                Buffer.from(await signed.Body.transformToByteArray()),
                await sig.Body.transformToString(),
                {
                    tag,
                    trustedKeys: env.EVB_ANDROID_TRUSTED_OTA_KEYS ?? '',
                    certificate: env.EVB_ANDROID_SIGNING_CERT_SHA256 ?? '',
                },
            );
            /** @type {Array<{sha256: string, gzSize: number}>} */
            const unique = [
                ...new Map(ota.files.map((/** @type {{sha256: string, gzSize: number}} */ file) => [file.sha256, file])).values(),
            ];
            await runOrderedWithConcurrency(unique, ASSET_VERIFY_CONCURRENCY, async ({ sha256, gzSize }) => {
                const key = `evb-viewer/drill/${drillRunId}/android-web/blobs/sha256/${sha256.slice(0, 2)}/${sha256}.gz`;
                const blob = await client.send(new HeadObjectCommand({ Bucket: bucket, Key: key }));
                if (blob.ContentLength !== gzSize) {
                    throw new Error(`Private Android drill blob length mismatch: ${key}`, { cause: error });
                }
            });
        }
    }
    if (manifest?.release?.tag !== tag) {
        throw new Error(`Mirror release object does not name ${tag}`);
    }
    return {
        publicRoute,
        tag,
    };
}

/** @param {string} tag @param {{repository?: string, drillRunId?: string, fetchFn?: typeof fetch, delayFn?: TDelay, env?: NodeJS.ProcessEnv, createMirrorClientFn?: typeof createMirrorClient}} [options] */
async function verify(
    tag,
    {
        repository = process.env.GITHUB_REPOSITORY,
        drillRunId,
        fetchFn = fetch,
        delayFn = wait,
        env = process.env,
        createMirrorClientFn,
    } = {},
) {
    if (!tag || !repository) {
        throw new Error('Expected a release tag and GITHUB_REPOSITORY');
    }
    if (!drillRunId) {
        // An anonymous call shares its runner's address-wide limit of 60 an hour; a token has its own.
        const token = env.GH_TOKEN || env.GITHUB_TOKEN;
        const response = await readPublic(
            { fetchFn, delayFn },
            `https://api.github.com/repos/${repository}/releases/latest`,
            token ? { headers: { authorization: `Bearer ${token}` } } : undefined,
        );
        const release = await response.json();
        if (tag !== '--latest' && release.tag_name !== tag) {
            throw new Error(`GitHub latest release is ${release.tag_name ?? 'missing'}, expected ${tag}`);
        }
        if (tag === '--latest') {
            tag = release.tag_name;
        }
    }
    return verifyMirrorObjects({
        tag,
        ...(drillRunId ? { drillRunId } : {}),
        fetchFn,
        delayFn,
        env,
        ...(createMirrorClientFn ? { createMirrorClientFn } : {}),
    });
}

export { verify, verifyMirrorObjects };

if (process.argv[1] && path.resolve(process.argv[1]) === path.resolve(fileURLToPath(import.meta.url))) {
    const [tag, drillFlag, runId] = process.argv.slice(2);
    try {
        if (!tag) {
            throw new Error('Usage: verifyReleaseMirror.mjs <release tag|--latest> [--drill <run id>]');
        }
        const result = await verify(tag, drillFlag === '--drill' && runId ? { drillRunId: runId } : {});
        process.stdout.write(
            result.publicRoute
                ? `Public GitHub and updater mirror both serve ${tag}.\n`
                : `Drill mirror HTTP route does not serve the isolated prefix; mirror client verified channel, release manifest, and all assets for ${tag}.\n`,
        );
    } catch (error) {
        process.stderr.write(`${error instanceof Error ? error.message : String(error)}\n`);
        process.exitCode = 1;
    }
}
