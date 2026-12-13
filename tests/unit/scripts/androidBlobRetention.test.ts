import { createHash, generateKeyPairSync, sign } from 'node:crypto';
import { mkdir, mkdtemp, readFile, rm, writeFile } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { afterEach, beforeEach, describe, expect, it } from 'vitest';
import { reportAndroidBlobRetention } from '../../../scripts/release/androidBlobRetention.mjs';
import { androidAssetNames } from '../../../scripts/release/androidReleaseArtifacts.mjs';

const asOf = '2025-02-01T00:00:00.000Z';
const day = 86_400_000;
const { privateKey, publicKey } = generateKeyPairSync('ed25519');
const pins = {
    trustedKeys: `test:${publicKey.export({ type: 'spki', format: 'der' }).subarray(-32).toString('base64')}`,
    certificate: 'f'.repeat(64),
};
const retainedTags = ['v0.1.1', 'v0.1.2', 'v0.1.3', 'v0.1.4'];
const stagedTags = ['v0.1.5'];
const tags = [...retainedTags, ...stagedTags];
const digest = (text: string) => createHash('sha256').update(text).digest('hex');

function blob(name: string, age = 90 * day) {
    const hash = digest(name);
    return {
        Key: `evb-viewer/android-web/blobs/sha256/${hash.slice(0, 2)}/${hash}.gz`,
        Size: 40,
        LastModified: new Date(Date.parse(asOf) - age).toISOString(),
    };
}

describe('Android stable CAS offline retention report', () => {
    let root: string;
    const objects = [
        ...tags.map((tag) => blob(tag)),
        blob('shared'),
        blob('old', 30 * day + 1),
        blob('boundary', 30 * day),
        blob('new', day),
    ];
    async function inventory(overrides: Record<string, unknown> = {}) {
        await writeFile(
            join(root, 'inventory.json'),
            JSON.stringify({
                schema: 'evb-android-stable-inventory/1',
                complete: true,
                uploadsInFlight: false,
                asOf,
                stableTag: 'v0.1.3',
                retainedTags,
                stagedTags,
                objects,
                ...overrides,
            }),
        );
    }
    beforeEach(async () => {
        root = await mkdtemp(join(tmpdir(), 'android-retention-'));
        await inventory();
        for (const tag of tags) {
            const directory = join(root, 'releases', tag);
            await mkdir(directory, { recursive: true });
            const names = androidAssetNames(tag);
            const bytes = Buffer.from(
                JSON.stringify({
                    schema: 'evb-android-web-bundle/1',
                    version: tag.slice(1),
                    tag,
                    commitSha: 'a'.repeat(40),
                    bridgeAbi: 1,
                    minWebViewMajor: 124,
                    minShellVersionCode: 1,
                    storageSchema: { writes: 1, reads: [1] },
                    entry: 'index.html',
                    files: [
                        { path: 'index.html', sha256: digest(tag), size: 20, gzSize: 40 },
                        { path: 'chunk.js', sha256: digest('shared'), size: 20, gzSize: 40 },
                    ],
                    totalBytes: 40,
                    apk: {
                        name: names.apk,
                        size: 200,
                        versionCode: 100_000 + Number(tag.slice(-1)) * 10,
                        sha256: 'e'.repeat(64),
                        signingCertSha256: pins.certificate,
                    },
                }),
            );
            await writeFile(join(directory, names.manifest), bytes);
            await writeFile(
                join(directory, names.signature),
                JSON.stringify({
                    keyId: 'test',
                    alg: 'Ed25519',
                    sig: sign(null, bytes, privateKey).toString('base64'),
                }),
            );
        }
    });
    afterEach(async () => {
        await rm(root, { recursive: true, force: true });
    });

    it('keeps retained, staged, shared, recent and exactly 30-day objects; only reports older orphans', async () => {
        const old = blob('old', 30 * day + 1);
        expect(await reportAndroidBlobRetention(root, pins)).toEqual({
            mode: 'offline-report-only',
            asOf,
            protectedTags: tags,
            referenced: 6,
            recent: 2,
            review: [{ key: old.Key, bytes: old.Size, lastModified: old.LastModified }],
        });
    });
    it('fails closed on a tampered staged release even if all referenced hashes are present', async () => {
        const tag = 'v0.1.5';
        const path = join(root, 'releases', tag, androidAssetNames(tag).manifest);
        await writeFile(path, Buffer.concat([await readFile(path), Buffer.from('\n')]));
        await expect(reportAndroidBlobRetention(root, pins)).rejects.toThrow(/signature/u);
    });
    it.each([
        { complete: false },
        { IsTruncated: true },
        { schema: 'unknown' },
        { uploadsInFlight: true },
        { stableTag: 'v0.1.5' },
        { retainedTags: retainedTags.slice(1) },
        { stagedTags: [] },
        { stagedTags: ['v0.0.0-drill.1'] },
        { objects: objects.slice(1) },
        { objects: [...objects, blob('shared')] },
        { objects: [...objects, { ...blob('unknown'), Key: 'drill/run/unrelated' }] },
        { objects: [...objects, { ...blob('malformed'), LastModified: '2025-02-30T00:00:00.000Z' }] },
        { objects: [...objects, blob('future', -1)] },
        { objects: [...objects, { ...blob('bad'), Key: `evb-viewer/android-web/blobs/sha256/aa/${'e'.repeat(64)}.gz` }] },
        { objects: [{ ...blob('v0.1.1'), Size: 41 }, ...objects.slice(1)] },
    ])('rejects ambiguous inventory #%#', async (override) => {
        await inventory(override);
        await expect(reportAndroidBlobRetention(root, pins)).rejects.toThrow();
    });
});
