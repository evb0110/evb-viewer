// A separate Node process owns the loopback CA and Landing runtime globals.
import assert from 'node:assert/strict';
import { createHash } from 'node:crypto';
import { mkdir, writeFile } from 'node:fs/promises';
import { join } from 'node:path';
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
