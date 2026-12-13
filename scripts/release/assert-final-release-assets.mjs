#!/usr/bin/env node

import { readFileSync, readdirSync } from 'node:fs';
import path from 'node:path';
import { assertPublishUpdaterMetadataPolicy, assertPublishUpdaterMetadataReferences, assertUpdaterMetadataVersion } from './policy.mjs';
import { assertMacUpdaterMetadataHashes } from './notarize-macos-dmgs.mjs';
import { androidAssetNames, assertAndroidReleaseAssets } from './androidReleaseArtifacts.mjs';
import { assertUpdaterArtifactIntegrity, createCachedArtifactInfoReader } from './assert-updater-artifact-integrity.mjs';

const artifactsDir = path.resolve(process.argv[2] ?? 'artifacts');
const version = process.argv[3] ?? JSON.parse(readFileSync('package.json', 'utf8')).version;
const files = readdirSync(artifactsDir);
const signedMac = process.argv[4] !== 'false';
const expected = [
    new RegExp(`^EVB-Viewer-${version}-arm64\\.dmg$`, 'u'),
    new RegExp(`^EVB-Viewer-${version}-arm64\\.zip$`, 'u'),
    new RegExp(`^EVB-Viewer-${version}-x64-setup\\.exe$`, 'u'),
    new RegExp(`^EVB-Viewer-${version}-arm64-setup\\.exe$`, 'u'),
    new RegExp(`^EVB-Viewer-${version}-amd64\\.deb$`, 'u'),
    new RegExp(`^EVB-Viewer-${version}-arm64\\.deb$`, 'u'),
    ...(signedMac ? [/^latest-mac\.yml$/u] : []),
    /^latest-win-x64\.yml$/u,
    /^latest-win-arm64\.yml$/u,
];
for (const pattern of expected) {
    if (!files.some((file) => pattern.test(file))) {
        throw new Error(`Missing final release asset matching ${pattern}`);
    }
}
assertPublishUpdaterMetadataPolicy(files, { EVB_RELEASE_HAS_MAC_SIGNING: String(signedMac) });
/** @param {string} name */
const readMetadata = (name) => readFileSync(path.join(artifactsDir, name), 'utf8');
assertPublishUpdaterMetadataReferences(files, readMetadata);
assertUpdaterMetadataVersion(files, readMetadata, version);
const readArtifactInfo = createCachedArtifactInfoReader(artifactsDir);
assertUpdaterArtifactIntegrity({
    artifactNames: files,
    artifactsDir,
    readArtifactInfo,
    readMetadataText: readMetadata,
});
if (signedMac) {
    assertMacUpdaterMetadataHashes({
        artifactNames: files,
        artifactsDir,
        readArtifactInfo,
        readMetadataText: readMetadata,
    });
}
const androidTag = `v${version}`;
const actualAndroid = files.filter((file) => /^EVB-Viewer-.+-android-/u.test(file));
if (process.env.EVB_RELEASE_REQUIRE_ANDROID === 'true' || actualAndroid.length) {
    const wanted = Object.values(androidAssetNames(androidTag)).sort();
    if (actualAndroid.sort().join('\n') !== wanted.join('\n')) {
        throw new Error('Android release artifact set is incomplete or contains unexpected files');
    }
    await assertAndroidReleaseAssets({
        artifactDirectory: artifactsDir,
        tag: androidTag,
        trustedKeys: process.env.EVB_ANDROID_TRUSTED_OTA_KEYS ?? '',
        certificate: process.env.EVB_ANDROID_SIGNING_CERT_SHA256 ?? '',
        commitSha: process.env.EVB_RELEASE_TARGET_SHA,
    });
}
process.stdout.write(`Final release assets validated for ${version}: ${files.length} files.\n`);
