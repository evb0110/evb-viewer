import { stat } from 'node:fs/promises';
import { join, resolve } from 'node:path';
import { pathToFileURL } from 'node:url';
import { androidAssetNames, assertAndroidReleaseAssets } from '../release/androidReleaseArtifacts.mjs';

/** @typedef {{tag:string, apk:{versionCode:number}, files:Array<{sha256:string,gzSize:number}>, zipBytes:number}} Release */

/** D3: replay nine transitions over ten adjacent, previously verified public releases.
 * Only the preceding slot's CAS is retained. Count each missing digest once.
 * @param {Release[]} releases
 */
export function measureOtaDelta(releases) {
    if (releases.length !== 10) {
        throw new Error('D3 requires ten signed Android releases, oldest first');
    }
    const transitions = releases.slice(1).map((next, index) => {
        const previous = releases[index];
        if (!previous || previous.apk.versionCode >= next.apk.versionCode || next.zipBytes <= 0) {
            throw new Error('Expected increasing numeric Android releases with non-empty ZIPs');
        }
        const cached = new Set(previous.files.map((entry) => entry.sha256));
        let missingBytes = 0;
        for (const asset of next.files) {
            if (!cached.has(asset.sha256)) {
                missingBytes += asset.gzSize;
                cached.add(asset.sha256);
            }
        }
        return { from: previous.tag, to: next.tag, missingBytes, fullBytes: next.zipBytes, ratio: missingBytes / next.zipBytes };
    });
    const median = transitions.map((item) => item.ratio).sort((a, b) => a - b)[4];
    if (median === undefined) {
        throw new Error('No measured OTA transitions');
    }
    return { transitions, median, meetsTarget: median <= 0.35 };
}

if (process.argv[1] && pathToFileURL(resolve(process.argv[1])).href === import.meta.url) {
    const [root, ...tags] = process.argv.slice(2);
    if (!root || tags.length !== 10 || tags.some((tag) => !/^v\d+\.\d+\.\d+$/u.test(tag))) {
        throw new Error('Usage: node scripts/android/measureOtaDelta.mjs <artifact-root> <oldest-tag> ... <newest-tag> (ten numeric tags)');
    }
    const releases = [];
    for (const tag of tags) {
        const artifactDirectory = join(root, tag);
        const verified = await assertAndroidReleaseAssets({
            tag,
            artifactDirectory,
            trustedKeys: process.env.EVB_ANDROID_TRUSTED_OTA_KEYS ?? '',
            certificate: process.env.EVB_ANDROID_SIGNING_CERT_SHA256 ?? '',
        });
        const { size } = await stat(join(artifactDirectory, androidAssetNames(tag).zip));
        releases.push({ ...verified, zipBytes: size });
    }
    console.log(JSON.stringify(measureOtaDelta(releases), null, 2));
}
