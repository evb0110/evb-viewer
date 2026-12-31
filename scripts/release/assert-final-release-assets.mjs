#!/usr/bin/env node

import { readFileSync, readdirSync, statSync } from 'node:fs';
import path from 'node:path';
import { assertPublishUpdaterMetadataPolicy } from './policy.mjs';
import { androidAssetNames, assertAndroidReleaseAssets } from './androidReleaseArtifacts.mjs';
import { assertDesktopAssetSize, macOnlyMarker, nativeMarker, nativeMarkerFile, readDesktopFeed } from './desktopReleaseFiles.mjs';
import { requiredDesktopFiles } from './nativeArtifacts.ts';
import { MAC_ONLY_MARKER } from './releaseTag.mjs';
import { hashFile } from './release-hash.mjs';

const artifactsDir = path.resolve(process.argv[2] ?? 'artifacts');
const version = process.argv[3] ?? JSON.parse(readFileSync('package.json', 'utf8')).version;
const files = readdirSync(artifactsDir);
const signedMac = process.argv[4] !== 'false';
const common = process.env.EVB_STABLE_MAC_COMMON;
if (common) {
    const expected = macOnlyMarker(version, process.env.EVB_RELEASE_TARGET_SHA ?? '', common);
    if (
        !signedMac ||
        process.env.EVB_RELEASE_DESKTOP !== 'native' ||
        process.env.EVB_RELEASE_CHANNEL !== 'stable' ||
        readFileSync(path.join(artifactsDir, MAC_ONLY_MARKER), 'utf8') !== expected
    ) {
        throw new Error('Wrong Mac-only release binding');
    }
}
const required = requiredDesktopFiles(version, common ? 'mac' : 'all', signedMac);
for (const name of required) {
    if (!files.includes(name)) {
        throw new Error(`Missing final release asset: ${name}`);
    }
    assertDesktopAssetSize(name, statSync(path.join(artifactsDir, name)).size);
}
const androidTag = `v${version}`;
const allowed = new Set([
    ...required,
    ...(common ? [] : Object.values(androidAssetNames(androidTag))),
    'release-shared-build.tar',
    'SHA256SUMS',
]);
const unexpected = files.filter((name) => !allowed.has(name));
if (unexpected.length) {
    throw new Error(`Unexpected final release asset: ${unexpected.join(', ')}`);
}
const marker = readFileSync(path.join(artifactsDir, nativeMarkerFile), 'utf8');
const commit = process.env.EVB_RELEASE_TARGET_SHA || JSON.parse(marker).commit;
if (!/^[0-9a-f]{40}$/u.test(commit) || marker !== nativeMarker(version, commit)) {
    throw new Error(`${nativeMarkerFile} is not the one of ${version} from commit ${commit}`);
}
assertPublishUpdaterMetadataPolicy(files, { EVB_RELEASE_HAS_MAC_SIGNING: String(signedMac) });
for (const feed of required.filter((name) => name.endsWith('.yml'))) {
    const entry = readDesktopFeed(feed, readFileSync(path.join(artifactsDir, feed), 'utf8'), version);
    const file = path.join(artifactsDir, entry.url);
    if (entry.size !== statSync(file).size || entry.sha512 !== (await hashFile(file, 'sha512', 'base64'))) {
        throw new Error(`${feed} does not have the sha512 and size of ${entry.url}`);
    }
}
const actualAndroid = files.filter((file) => /^EVB-Viewer-.+-android-/u.test(file));
if (process.env.EVB_RELEASE_REQUIRE_ANDROID === 'true' || actualAndroid.length) {
    const wanted = Object.values(androidAssetNames(androidTag)).sort();
    if (actualAndroid.sort().join('\n') !== wanted.join('\n')) {
        throw new Error('Android release artifact set is incomplete or contains unexpected files');
    }
    await assertAndroidReleaseAssets({
        artifactDirectory: artifactsDir,
        tag: androidTag,
        channel: process.env.EVB_RELEASE_CHANNEL ?? 'stable',
        trustedKeys: process.env.EVB_ANDROID_TRUSTED_OTA_KEYS ?? '',
        certificate: process.env.EVB_ANDROID_SIGNING_CERT_SHA256 ?? '',
        commitSha: process.env.EVB_RELEASE_TARGET_SHA,
    });
}
process.stdout.write(`Final release assets validated for ${version}: ${files.length} files.\n`);
