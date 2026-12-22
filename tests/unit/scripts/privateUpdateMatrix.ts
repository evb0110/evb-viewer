// A separate Node process owns the loopback CA and Landing runtime globals.
import assert from 'node:assert/strict';
import { createHash } from 'node:crypto';
import { copyFile, mkdir, readdir, rm, writeFile } from 'node:fs/promises';
import { join } from 'node:path';
import { stageNativeLeg, verifyNativeMatrix } from '../../../scripts/release/nativeArtifacts';
import {
    hostRelease,
    installerFiles,
    syntheticNextRelease,
    verifyHostRelease,
    type INativeTarget,
} from '../../../scripts/release/rehearsal/nativeMatrix';
import * as v from 'valibot';
import { smokeTags } from '../../../scripts/release/rehearsal/privateUpdateFeedSmoke';
import {
    PRIVATE_FEED_ROUTES as routes,
    startPrivateUpdateFeed,
    syntheticDesktopRelease,
} from '../../../scripts/release/rehearsal/privateUpdateFeed';

const root = process.argv[2];
assert.ok(root);
const targets = [
    { platform: 'win32', arch: 'x64' },
    { platform: 'win32', arch: 'arm64' },
    { platform: 'darwin', arch: 'arm64' },
    { platform: 'linux', arch: 'x64' },
    { platform: 'linux', arch: 'arm64' },
] as const satisfies readonly INativeTarget[];
const builds = targets.map((target, index) => ({
    target,
    tag: 'next-v0.0.1-nightly.2026122' + index + '.2',
    directory: join(root, String(index)),
}));
const feed = await startPrivateUpdateFeed({
    workDir: join(root, 'feed'),
    releases: [],
    deferred: new Map(builds.map(({ target, tag, directory }) => [tag, () => hostRelease(target, tag, directory)])),
});
try {
    assert.throws(() => installerFiles(targets[0], 'v0.0.1-nightly.20261220.2'));
    assert.throws(() => installerFiles(targets[0], 'next-v1.2.3-nightly.20261220.2'));
    assert.throws(() => syntheticNextRelease('v0.0.1-nightly.20261220.2'));
    assert.throws(() => installerFiles(targets[0], 'next-v0.0.1-nightly.20260231.2'));
    assert.throws(() => installerFiles(targets[0], 'next-v0.0.1-nightly.20261220.1'));
    for (const { target, tag, directory } of builds) {
        const { primary, other } = installerFiles(target, tag);
        const expected = [];
        await mkdir(directory);
        await assert.rejects(hostRelease(target, tag, directory), { code: 'ENOENT' });
        const assets = syntheticNextRelease(tag).assets;
        for (const name of [primary, ...other]) {
            const bytes = assets.find((asset) => asset.name === name)?.source;
            assert.ok(Buffer.isBuffer(bytes));
            const file = join(directory, name);
            if (name === 'next-win-x64.yml') {
                const wrong = assets.find((asset) => asset.name === 'next-win-arm64.yml')?.source;
                assert.ok(Buffer.isBuffer(wrong));
                await writeFile(file, wrong);
                await assert.rejects(hostRelease(target, tag, directory), /arm64-setup\.exe/u);
            }
            await writeFile(file, bytes);
            expected.push({ name, size: bytes.length, sha256: createHash('sha256').update(bytes).digest('hex') });
        }
        assert.deepEqual(await verifyHostRelease(feed, target, tag, directory), expected);
        assert.equal(feed.policy().activeNightlyTag, null);
        assert.equal(feed.policy().activeNextTag, null);
    }
    console.log('Verified five private installer routes');
} finally {
    await feed.close();
}

// Run the actual landing handlers against one repository containing both
// Electron channels and two Next releases. Withdrawing the newer Next release
// falls back to the earlier non-withdrawn Next release without affecting Electron.
const earlierNextTag = 'next-v0.1.631-nightly.20261220.1';
const nextTag = 'next-v0.1.632-nightly.20261220.2';
const mixed = await startPrivateUpdateFeed({
    workDir: join(root, 'mixed'),
    releases: [
        ...Object.values(smokeTags).map((tag) => syntheticDesktopRelease(tag)),
        syntheticNextRelease(earlierNextTag),
        syntheticNextRelease(nextTag),
    ],
    policy: {
        activeNextTag: nextTag,
        publishedNextTags: [earlierNextTag, nextTag],
        activeNightlyTag: smokeTags.nightly,
    },
});
try {
    const selection = async (path: string, tag: string | null) => {
        const response = await fetch(mixed.httpsOrigin + path, { signal: AbortSignal.timeout(10_000) });
        assert.equal(response.status, tag ? 200 : 503, path);
        if (tag) {
            const selected = v.parse(v.object({ release: v.object({ tag: v.string() }) }), await response.json());
            assert.equal(selected.release.tag, tag);
        } else {
            await response.arrayBuffer();
        }
    };
    await selection(routes.landingNext, nextTag);
    // Withdrawing only the newer release falls back to the non-empty earlier release.
    mixed.setPolicy({ withdrawnTags: [nextTag] });
    await selection(routes.landingNext, earlierNextTag);
    await selection(routes.landingLatest, smokeTags.stable);
    await selection(routes.landingLatest + '?channel=nightly', smokeTags.nightly);
    // Withdrawing every published Next release yields 503 while Electron stays intact.
    mixed.setPolicy({ withdrawnTags: [earlierNextTag, nextTag] });
    await selection(routes.landingNext, null);
    await selection(routes.landingLatest, smokeTags.stable);
    await selection(routes.landingLatest + '?channel=nightly', smokeTags.nightly);
    console.log('Next withdrawal fell back to earlier release');
    console.log('Next withdrawal preserved both Electron channels');
} finally {
    await mixed.close();
}

// Model the artifact transfer performed by the public workflow without
// uploading anything. The distribution must contain only the signed set.
const version = '0.1.632-nightly.20261220.2';
const commit = '4'.repeat(40);
const source = join(root, 'source');
const artifacts = join(root, 'artifacts');
const receipts = join(root, 'receipts');
await Promise.all([source, artifacts, receipts].map((path) => mkdir(path)));
for (const asset of syntheticNextRelease('next-v' + version).assets) {
    await writeFile(join(source, asset.name), asset.source);
}
for (const target of targets) {
    const dir = join(root, target.platform + '-' + target.arch);
    await stageNativeLeg(target, { identity: 'nightly', version, commit }, source, dir);
    for (const name of await readdir(dir)) {
        await copyFile(join(dir, name), join(name.startsWith('native-build-binding-') ? receipts : artifacts, name));
    }
}
assert.equal((await readdir(artifacts)).length, 9);
assert.equal((await readdir(receipts)).length, 5);
await verifyNativeMatrix(commit, version, artifacts, receipts);
for (const dir of [artifacts, receipts]) {
    const unexpected = join(dir, 'latest-mac.yml');
    await writeFile(unexpected, 'wrong product');
    await assert.rejects(verifyNativeMatrix(commit, version, artifacts, receipts), /Unexpected Next release file/u);
    await rm(unexpected);
}
await assert.rejects(verifyNativeMatrix('3'.repeat(40), version, artifacts, receipts), /Mismatched/u);
await assert.rejects(verifyNativeMatrix(commit, '0.0.1-nightly.20261220.2', artifacts, receipts), /Invalid native/u);
await assert.rejects(
    stageNativeLeg(targets[0], { identity: 'rehearsal', version, commit }, source, join(root, 'invalid')),
    /Invalid native/u,
);
await copyFile(join(artifacts, 'next-win-arm64.yml'), join(artifacts, 'next-win-x64.yml'));
await assert.rejects(verifyNativeMatrix(commit, version, artifacts, receipts), /Mismatched/u);
console.log('Verified native Nightly bindings and rejected substitution');
