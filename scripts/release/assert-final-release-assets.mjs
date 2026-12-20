#!/usr/bin/env node

import { readFileSync, readdirSync } from 'node:fs';
import path from 'node:path';
import {
    assertPublishUpdaterMetadataPolicy,
    assertPublishUpdaterMetadataReferences,
    assertUpdaterMetadataVersion,
    parseUpdaterMetadataFileUrls,
    parseUpdaterMetadataPath,
} from './policy.mjs';
import { assertMacUpdaterMetadataHashes } from './notarize-macos-dmgs.mjs';
import { androidAssetNames, assertAndroidReleaseAssets } from './androidReleaseArtifacts.mjs';
import { assertUpdaterArtifactIntegrity, createCachedArtifactInfoReader } from './assert-updater-artifact-integrity.mjs';

const artifactsDir = path.resolve(process.argv[2] ?? 'artifacts');
const version = process.argv[3] ?? JSON.parse(readFileSync('package.json', 'utf8')).version;
const files = readdirSync(artifactsDir);
const signedMac = process.argv[4] !== 'false';
const expected = [
    `EVB-Viewer-${version}-arm64.dmg`,
    `EVB-Viewer-${version}-arm64.zip`,
    `EVB-Viewer-${version}-x64-setup.exe`,
    `EVB-Viewer-${version}-arm64-setup.exe`,
    `EVB-Viewer-${version}-amd64.deb`,
    `EVB-Viewer-${version}-arm64.deb`,
    ...(signedMac ? ['latest-mac.yml'] : []),
    'latest-win-x64.yml',
    'latest-win-arm64.yml',
];
for (const name of expected) {
    if (!files.includes(name)) {
        throw new Error(`Missing final release asset: ${name}`);
    }
}
assertPublishUpdaterMetadataPolicy(files, { EVB_RELEASE_HAS_MAC_SIGNING: String(signedMac) });
/** @param {string} name */
const readMetadata = (name) => readFileSync(path.join(artifactsDir, name), 'utf8');
assertPublishUpdaterMetadataReferences(files, readMetadata);
assertUpdaterMetadataVersion(files, readMetadata, version);
if (process.env.EVB_RELEASE_CHANNEL === 'nightly') {
    // Finalize runs without node_modules. Accept only electron-builder's block
    // layout so an inline list or another mapping cannot hide a second URL.
    for (const arch of ['x64', 'arm64']) {
        const name = `latest-win-${arch}.yml`;
        const installer = `EVB-Viewer-${version}-${arch}-setup.exe`;
        const text = readMetadata(name);
        const lines = text.split(/\r?\n/u).filter(Boolean);
        const list = lines.indexOf('files:');
        const keys = new Set([
            'version',
            'files',
            '  - url',
            '    sha512',
            '    size',
            '    blockMapSize',
            '    isAdminRightsRequired',
            'path',
            'sha512',
            'size',
            'releaseDate',
        ]);
        const urls = parseUpdaterMetadataFileUrls(name, text);
        if (
            list < 0 ||
            !lines[list + 1]?.startsWith('  - url:') ||
            !lines.every((line) => keys.delete(line.split(':', 1)[0] ?? '')) ||
            urls.length !== 1 ||
            urls[0] !== installer ||
            parseUpdaterMetadataPath(name, text) !== installer
        ) {
            throw new Error(`${name} must list only ${installer} in files[] and path`);
        }
    }
}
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
        channel: process.env.EVB_RELEASE_CHANNEL ?? 'stable',
        trustedKeys: process.env.EVB_ANDROID_TRUSTED_OTA_KEYS ?? '',
        certificate: process.env.EVB_ANDROID_SIGNING_CERT_SHA256 ?? '',
        commitSha: process.env.EVB_RELEASE_TARGET_SHA,
    });
}
process.stdout.write(`Final release assets validated for ${version}: ${files.length} files.\n`);
