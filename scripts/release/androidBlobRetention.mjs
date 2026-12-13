// Offline report only. Capture inventory.json from a complete, quiescent
// stable mirror snapshot (all pages combined), and copy every retained and
// staged tag's original Android manifest + signature to releases/<tag>/.
// node scripts/release/androidBlobRetention.mjs <snapshot-directory>
// A later publisher may reuse even a very old blob before staging its
// manifest. No report can authorize deletion without a shared writer fence.
import { readFile, readdir } from 'node:fs/promises';
import { join, resolve } from 'node:path';
import { pathToFileURL } from 'node:url';
import { androidAssetNames, verifySignedAndroidManifest } from './androidReleaseArtifacts.mjs';
import { RELEASE_TAG_PATTERN } from './releaseTag.mjs';

const ageLimitMs = 30 * 24 * 60 * 60 * 1000;
const keyPattern = /^evb-viewer\/android-web\/blobs\/sha256\/([0-9a-f]{2})\/([0-9a-f]{64})\.gz$/u;

/**
 * @typedef {{
 *   schema: 'evb-android-stable-inventory/1', asOf: string, complete: true, uploadsInFlight: false,
 *   stableTag: string, retainedTags: string[], stagedTags: string[],
 *   objects: Array<{Key: string, LastModified: string, Size: number}>
 * }} IInventory
 */

/** @param {string} text */
function timestamp(text) {
    const time = Date.parse(text);
    if (typeof text !== 'string' || !Number.isFinite(time) || new Date(time).toISOString() !== text) {
        throw new Error('Expected canonical UTC timestamp with milliseconds');
    }
    return time;
}

/** @param {string} directory @param {{trustedKeys: string, certificate: string}} pins */
export async function reportAndroidBlobRetention(directory, pins) {
    /** @type {IInventory} */
    const snapshot = JSON.parse(await readFile(join(directory, 'inventory.json'), 'utf8'));
    const fields = new Set(['schema', 'asOf', 'complete', 'uploadsInFlight', 'stableTag', 'retainedTags', 'stagedTags', 'objects']);
    if (
        snapshot?.schema !== 'evb-android-stable-inventory/1' ||
        Object.keys(snapshot).some((key) => !fields.has(key)) ||
        snapshot.complete !== true ||
        snapshot.uploadsInFlight !== false ||
        !Array.isArray(snapshot.objects) ||
        !Array.isArray(snapshot.retainedTags) ||
        !Array.isArray(snapshot.stagedTags) ||
        snapshot.retainedTags.length < 4 ||
        !snapshot.retainedTags.includes(snapshot.stableTag)
    ) {
        throw new Error('Incomplete stable Android retention snapshot');
    }
    const asOf = timestamp(snapshot.asOf);
    if (asOf > Date.now()) {
        throw new Error('Future inventory timestamp');
    }
    const tags = [...snapshot.retainedTags, ...snapshot.stagedTags];
    const releases = join(directory, 'releases');
    const entries = await readdir(releases, { withFileTypes: true });
    if (
        new Set(tags).size !== tags.length ||
        tags.some((tag) => typeof tag !== 'string' || !RELEASE_TAG_PATTERN.test(tag)) ||
        entries.length !== tags.length ||
        entries.some((entry) => !entry.isDirectory() || !tags.includes(entry.name))
    ) {
        throw new Error('Ambiguous stable or staged Android release inventory');
    }

    /** @type {Map<string, number>} */
    const referenced = new Map();
    for (const tag of tags) {
        const names = androidAssetNames(tag);
        const bytes = await readFile(join(releases, tag, names.manifest));
        const signature = await readFile(join(releases, tag, names.signature), 'utf8');
        const manifest = verifySignedAndroidManifest(bytes, signature, { ...pins, tag });
        for (const file of manifest.files) {
            if (typeof file.sha256 !== 'string' || (referenced.has(file.sha256) && referenced.get(file.sha256) !== file.gzSize)) {
                throw new Error('Inconsistent Android blob identity');
            }
            referenced.set(file.sha256, file.gzSize);
        }
    }

    const seen = new Set();
    const review = [];
    let recent = 0;
    for (const { Key, Size, LastModified } of snapshot.objects) {
        const match = typeof Key === 'string' ? keyPattern.exec(Key) : null;
        const digest = match?.[2];
        const modified = timestamp(LastModified);
        if (
            !digest ||
            match?.[1] !== digest.slice(0, 2) ||
            seen.has(digest) ||
            !Number.isSafeInteger(Size) ||
            Size <= 0 ||
            modified > asOf
        ) {
            throw new Error('Unknown, duplicate or invalid stable CAS object');
        }
        seen.add(digest);
        if (referenced.has(digest)) {
            if (referenced.get(digest) !== Size) {
                throw new Error('Referenced blob length mismatch');
            }
        } else if (asOf - modified > ageLimitMs) {
            review.push({ key: Key, bytes: Size, lastModified: LastModified });
        } else {
            recent++;
        }
    }
    if ([...referenced.keys()].some((digest) => !seen.has(digest))) {
        throw new Error('Stable CAS snapshot lacks a signed release blob');
    }
    return {
        mode: 'offline-report-only',
        asOf: snapshot.asOf,
        protectedTags: tags,
        referenced: referenced.size,
        recent,
        review: review.sort((a, b) => a.key.localeCompare(b.key)),
    };
}

if (process.argv[1] && import.meta.url === pathToFileURL(resolve(process.argv[1])).href) {
    const directory = process.argv[2];
    if (process.argv.length !== 3 || !directory || directory.startsWith('-')) {
        throw new Error('Usage: androidBlobRetention.mjs <snapshot-directory> (offline report only)');
    }
    const report = await reportAndroidBlobRetention(directory, {
        trustedKeys: process.env.EVB_ANDROID_TRUSTED_OTA_KEYS ?? '',
        certificate: process.env.EVB_ANDROID_SIGNING_CERT_SHA256 ?? '',
    });
    console.log(JSON.stringify(report, null, 2));
}
