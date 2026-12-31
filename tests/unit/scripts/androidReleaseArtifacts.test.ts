import { generateKeyPairSync } from 'node:crypto';
import { execFileSync } from 'node:child_process';
import { mkdtemp, mkdir, rm, writeFile, readFile } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { describe, expect, it } from 'vitest';
import { probeStagedAndroidRoute } from '../../../scripts/release/verifyReleaseMirror.mjs';
import {
    androidAssetNames,
    assertAndroidReleaseAssets,
    createAndroidReleaseArtifacts,
    readVerifiedAndroidBlob,
    verifySignedAndroidManifest,
} from '../../../scripts/release/androidReleaseArtifacts.mjs';

describe.skipIf(process.platform === 'win32')('Android release assets', () => {
    it.each([
        { channel: 'stable', tag: 'v0.1.459', rootPath: 'evb-viewer', code: 104590, drillRunId: '' },
        { channel: 'nightly', tag: 'v0.1.605-nightly.20261215.2', rootPath: 'evb-viewer/nightly', code: 106042, drillRunId: '' },
        { channel: 'nightly', tag: 'v0.0.0-nightly.drill.42', rootPath: 'evb-viewer/nightly/drill/42', code: 1, drillRunId: '42' },
    ])(
        'signs exact manifest bytes and verifies ZIP, APK digest and CAS before publication for $tag',
        async ({ channel, tag, rootPath, code, drillRunId }) => {
            const root = await mkdtemp(join(tmpdir(), 'evb-android-release-'));
            try {
                const names = androidAssetNames(tag);
                const artifactDirectory = join(root, 'artifacts');
                const bundle = join(root, 'web');
                const blobDirectory = join(root, 'blobs');
                await mkdir(artifactDirectory);
                await mkdir(join(bundle, 'assets'), { recursive: true });
                const apkFixture = join(root, 'apk-fixture');
                await mkdir(apkFixture);
                await writeFile(join(apkFixture, 'AndroidManifest.xml'), '<manifest/>');
                await writeFile(join(bundle, 'index.html'), '<!DOCTYPE html>Android fixture');
                await writeFile(join(bundle, 'assets/-1_Z4qxW.js'), '"asset";');
                await mkdir(join(apkFixture, 'assets/public/assets'), { recursive: true });
                for (const name of ['index.html', 'assets/-1_Z4qxW.js']) {
                    await writeFile(join(apkFixture, 'assets/public', name), await readFile(join(bundle, name)));
                }
                // Fixture only: package-release.sh separately requires apksigner and aapt2 on an actual APK.
                execFileSync('zip', ['-q', '-r', join(artifactDirectory, names.apk), 'AndroidManifest.xml', 'assets/public'], {
                    cwd: apkFixture,
                });
                const metadataFile = join(root, 'meta.json');
                await writeFile(
                    metadataFile,
                    JSON.stringify({
                        version: tag.slice(1),
                        bridgeAbi: 1,
                        minWebViewMajor: 124,
                        storageSchema: { writes: 1, reads: [1] },
                        entry: 'index.html',
                    }),
                );
                const { privateKey, publicKey } = generateKeyPairSync('ed25519');
                const privateKeyFile = join(root, 'drill-key.pem');
                await writeFile(privateKeyFile, privateKey.export({ type: 'pkcs8', format: 'pem' }));
                const trustedKeys = `drill:${publicKey.export({ type: 'spki', format: 'der' }).subarray(-32).toString('base64')}`;
                const certificate = 'e'.repeat(64);
                const settings = { artifactDirectory, tag, channel, trustedKeys, certificate, ...(drillRunId ? { drillRunId } : {}) };
                const all = await createAndroidReleaseArtifacts({
                    tag,
                    channel,
                    artifactDirectory,
                    bundle,
                    metadataFile,
                    blobDirectory,
                    apkSigningCert: certificate,
                    apkVersionCode: code,
                    minShellVersionCode: drillRunId ? 1 : code - 1,
                    keyId: 'drill',
                    privateKeyFile,
                    trustedKeys,
                    commitSha: 'f'.repeat(40),
                });
                expect(await assertAndroidReleaseAssets({ ...settings, commitSha: 'f'.repeat(40) })).toEqual(all);
                await expect(assertAndroidReleaseAssets({ ...settings, commitSha: 'd'.repeat(40) })).rejects.toThrow('expected commit');
                const entry = all.files.find((file) => file.path === 'index.html')!;
                const blob = await readVerifiedAndroidBlob(join(blobDirectory, `${entry.sha256}.gz`), entry);
                if (channel === 'stable') {
                    const trailer = new Uint8Array(blob.subarray(-8));
                    const range = `bytes=${blob.length - 8}-`;
                    const span = `bytes ${blob.length - 8}-${blob.length - 1}`;
                    const contentRange = `${span}/${blob.length}`;
                    const requests: string[] = [];
                    const gateway: typeof fetch = async (url, init) => {
                        expect(
                            String(url).endsWith(`/${rootPath}/android-web/blobs/sha256/${entry.sha256.slice(0, 2)}/${entry.sha256}.gz`),
                        ).toBe(true);
                        expect(new Headers(init?.headers).get('Accept-Encoding')).toBe('identity');
                        const requestedRange = new Headers(init?.headers).get('Range');
                        requests.push(requestedRange ?? init?.method ?? 'GET');
                        if (requestedRange) {
                            return new Response(trailer, { status: 206, headers: { 'Content-Range': contentRange } });
                        }
                        return init?.method === 'HEAD'
                            ? new Response(null, { headers: { 'content-length': String(entry.gzSize) } })
                            : new Response(new Uint8Array(blob));
                    };
                    await probeStagedAndroidRoute(settings, gateway);
                    expect(requests).toEqual(['HEAD', 'GET', range]);
                    for (const invalid of [
                        new Response(new Uint8Array(blob)),
                        new Response(trailer, { status: 200, headers: { 'Content-Range': contentRange } }),
                        new Response(trailer, { status: 206 }),
                        new Response(trailer, { status: 206, headers: { 'Content-Range': `bytes 0-7/${blob.length}` } }),
                        new Response(trailer, { status: 206, headers: { 'Content-Range': `${span}/${blob.length + 1}` } }),
                        new Response(new Uint8Array(blob.subarray(0, 8)), { status: 206, headers: { 'Content-Range': contentRange } }),
                        new Response(trailer.subarray(1), { status: 206, headers: { 'Content-Range': contentRange } }),
                    ]) {
                        await expect(
                            probeStagedAndroidRoute(settings, async (url, init) =>
                                new Headers(init?.headers).has('Range') ? invalid : gateway(url, init),
                            ),
                        ).rejects.toThrow('range');
                    }
                    await expect(probeStagedAndroidRoute(settings, async () => new Response(null, { status: 404 }))).rejects.toThrow(
                        'HTTP 404',
                    );
                    await expect(
                        probeStagedAndroidRoute(settings, async (url, init) =>
                            init?.method === 'HEAD' ? gateway(url, init) : new Response('wrong bytes'),
                        ),
                    ).rejects.toThrow('compressed size mismatch');
                    await expect(probeStagedAndroidRoute({ ...settings, tag: 'v0.0.0-drill.99' }, gateway)).rejects.toThrow('tag');
                }
                await expect(
                    assertAndroidReleaseAssets({ ...settings, channel: channel === 'nightly' ? 'stable' : 'nightly' }),
                ).rejects.toThrow('channel');
                const provenancePath = join(artifactDirectory, names.provenance);
                const provenanceBytes = await readFile(provenancePath, 'utf8');
                const provenance = JSON.parse(provenanceBytes);
                await writeFile(provenancePath, JSON.stringify({ ...provenance, apkEntries: [] }));
                await expect(assertAndroidReleaseAssets(settings)).rejects.toThrow('provenance');
                await writeFile(provenancePath, provenanceBytes);
                const original = await readFile(join(artifactDirectory, names.manifest));
                const detached = await readFile(join(artifactDirectory, names.signature), 'utf8');
                expect(() => verifySignedAndroidManifest(Buffer.concat([original, Buffer.from('\n')]), detached, settings)).toThrow(
                    'signature verification failed',
                );
                const asset = all.files[0]!;
                const gzPath = join(blobDirectory, `${asset.sha256}.gz`);
                const gz = await readVerifiedAndroidBlob(gzPath, asset);
                await writeFile(gzPath, gz.subarray(1));
                await expect(readVerifiedAndroidBlob(gzPath, asset)).rejects.toThrow('compressed size mismatch');
                await expect(assertAndroidReleaseAssets({ ...settings, certificate: 'd'.repeat(64) })).rejects.toThrow('APK identity');
                await writeFile(join(artifactDirectory, names.apk), 'different APK bytes');
                await expect(assertAndroidReleaseAssets(settings)).rejects.toThrow('APK bytes do not match');
            } finally {
                await rm(root, { recursive: true, force: true });
            }
        },
    );
});
