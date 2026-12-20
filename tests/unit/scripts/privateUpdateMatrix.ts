// A separate Node process owns the loopback CA and Landing runtime globals.
import assert from 'node:assert/strict';
import { execFileSync } from 'node:child_process';
import { createHash } from 'node:crypto';
import { copyFile, mkdir, readdir, writeFile } from 'node:fs/promises';
import { join } from 'node:path';
import { stageNativeLeg, verifyNativeMatrix } from '../../../scripts/release/nativeArtifacts';
import { hostRelease, installerFiles, verifyHostRelease, type INativeTarget } from '../../../scripts/release/rehearsal/nativeMatrix';
import { startPrivateUpdateFeed, syntheticDesktopRelease } from '../../../scripts/release/rehearsal/privateUpdateFeed';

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
    tag: 'v0.0.1-nightly.2026122' + index + '.2',
    directory: join(root, String(index)),
}));
const feed = await startPrivateUpdateFeed({
    workDir: join(root, 'feed'),
    releases: [],
    deferred: new Map(builds.map(({ target, tag, directory }) => [tag, () => hostRelease(target, tag, directory)])),
});
try {
    assert.throws(() => installerFiles(targets[0], 'v1.2.3-nightly.20261220.2'));
    assert.throws(() => installerFiles(targets[0], 'v0.0.1-nightly.20260231.2'));
    assert.throws(() => installerFiles(targets[0], 'v0.0.1-nightly.20261220.1'));
    for (const { target, tag, directory } of builds) {
        const { primary, other } = installerFiles(target, tag);
        const expected = [];
        await mkdir(directory);
        await assert.rejects(hostRelease(target, tag, directory), { code: 'ENOENT' });
        const assets = syntheticDesktopRelease(tag).assets;
        for (const name of [primary, ...other]) {
            const bytes = assets.find((asset) => asset.name === name)?.source;
            assert.ok(Buffer.isBuffer(bytes));
            const file = join(directory, name);
            if (name === 'latest-win-x64.yml') {
                const wrong = assets.find((asset) => asset.name === 'latest-win-arm64.yml')?.source;
                assert.ok(Buffer.isBuffer(wrong));
                await writeFile(file, wrong);
                await assert.rejects(hostRelease(target, tag, directory), /arm64-setup\.exe/u);
            }
            await writeFile(file, bytes);
            expected.push({ name, size: bytes.length, sha256: createHash('sha256').update(bytes).digest('hex') });
        }
        assert.deepEqual(await verifyHostRelease(feed, target, tag, directory), expected);
        assert.equal(feed.policy().activeNightlyTag, null);
    }
    console.log('Verified five private installer routes');
} finally {
    await feed.close();
}

// Model the artifact transfer performed by the public workflow without
// uploading anything. The distribution must contain only the signed set.
const version = '0.1.632-nightly.20261220.2';
const commit = '4'.repeat(40);
const source = join(root, 'source');
const artifacts = join(root, 'artifacts');
const receipts = join(root, 'receipts');
await Promise.all([source, artifacts, receipts].map((path) => mkdir(path)));
for (const asset of syntheticDesktopRelease('v' + version).assets) {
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
execFileSync(process.execPath, ['scripts/release/assert-final-release-assets.mjs', artifacts, version, 'true'], {
    env: { ...process.env, EVB_RELEASE_CHANNEL: 'nightly', EVB_RELEASE_REQUIRE_ANDROID: 'false' },
});
await assert.rejects(verifyNativeMatrix('3'.repeat(40), version, artifacts, receipts), /Mismatched/u);
await assert.rejects(verifyNativeMatrix(commit, '0.0.1-nightly.20261220.2', artifacts, receipts), /Invalid native/u);
await assert.rejects(
    stageNativeLeg(targets[0], { identity: 'rehearsal', version, commit }, source, join(root, 'invalid')),
    /Invalid native/u,
);
await copyFile(join(artifacts, 'latest-win-arm64.yml'), join(artifacts, 'latest-win-x64.yml'));
await assert.rejects(verifyNativeMatrix(commit, version, artifacts, receipts), /Mismatched/u);
console.log('Verified native Nightly bindings and rejected substitution');
