import { createHash, generateKeyPairSync, sign } from 'node:crypto';
import { mkdir, readFile, writeFile } from 'node:fs/promises';
import { join } from 'node:path';
import { gzipSync } from 'node:zlib';
import {
    AbortMultipartUploadCommand,
    CompleteMultipartUploadCommand,
    CreateMultipartUploadCommand,
    DeleteObjectCommand,
    DeleteObjectsCommand,
    GetObjectCommand,
    HeadObjectCommand,
    ListObjectsV2Command,
    PutObjectCommand,
    UploadPartCommand,
} from '@scripts/release/s3-sigv4-client.mjs';
import { afterEach, describe, expect, it, vi } from 'vitest';
import {
    cleanupMirrorPrefix,
    FILE_UPLOAD_CONCURRENCY,
    hashObjectBody,
    LARGE_ASSET_READ_BACK_THRESHOLD_BYTES,
    MIRROR_EXCLUDED_ASSETS,
    publishReleaseMirror,
    reconcileReleasePromotion,
    requireEnvironment,
    resolveMirrorPaths,
} from '@scripts/release/publish-release-mirror.mjs';
import { androidAssetNames } from '@scripts/release/androidReleaseArtifacts.mjs';
import { androidNightlyVersionCode } from '@scripts/release/androidVersionCode.mjs';
import { generateAndVerifyReleaseChecksums } from '@scripts/release/release-checksums.mjs';
import { githubAssetsMatchNightlyWitness, readActiveNightlyWitness } from '@releaseSelection/nightlyReleaseWitness.server';
import { verifyMirrorObjects } from '@scripts/release/verifyReleaseMirror.mjs';
import { RELEASE_SHARED_ARCHIVE } from '@scripts/wasm-transfer.mjs';
import { createTestTemporaryDirectory } from '@tests/helpers/removeTemporaryDirectory';

const environment = {
    MIRROR_S3_ENDPOINT: 'https://mirror.example.test',
    MIRROR_S3_BUCKET: 'releases',
    MIRROR_S3_ACCESS_KEY_ID: 'access',
    MIRROR_S3_SECRET_KEY: 'secret',
};

async function commandBodyBytes(body: unknown): Promise<Buffer> {
    if (typeof body === 'string' || Buffer.isBuffer(body)) {
        return Buffer.from(body);
    }
    if (ArrayBuffer.isView(body)) {
        return Buffer.from(body.buffer, body.byteOffset, body.byteLength);
    }
    const chunks: Buffer[] = [];
    for await (const chunk of body as AsyncIterable<Uint8Array>) {
        chunks.push(Buffer.from(chunk));
    }
    return Buffer.concat(chunks);
}

function objectBody(bytes: Buffer) {
    return {
        transformToByteArray: async () => bytes,
        transformToString: async () => bytes.toString('utf8'),
    };
}

function captureLog() {
    const lines: string[] = [];
    vi.spyOn(console, 'log').mockImplementation((line: unknown) => {
        lines.push(String(line));
    });
    return lines;
}

describe('release mirror publisher', () => {
    afterEach(() => {
        vi.restoreAllMocks();
    });

    it('keeps production and drill mirror paths and tags separate', async () => {
        expect(resolveMirrorPaths(environment)).toEqual({
            channelKey: 'evb-viewer/channels/stable.json',
            releasePrefix: 'evb-viewer/releases/',
        });
        expect(() =>
            resolveMirrorPaths({
                ...environment,
                MIRROR_RELEASE_PREFIX: 'evb-viewer/drill/123/releases/',
                MIRROR_CHANNEL_KEY: 'evb-viewer/drill/123/channels/stable.json',
            }),
        ).toThrow('Production mirror publication requires');
        expect(
            resolveMirrorPaths(
                {
                    ...environment,
                    MIRROR_RELEASE_PREFIX: 'evb-viewer/drill/123/releases/',
                    MIRROR_CHANNEL_KEY: 'evb-viewer/drill/123/channels/stable.json',
                },
                { drill: true },
            ),
        ).toEqual({
            channelKey: 'evb-viewer/drill/123/channels/stable.json',
            releasePrefix: 'evb-viewer/drill/123/releases/',
        });
        expect(() =>
            resolveMirrorPaths(
                {
                    ...environment,
                    MIRROR_RELEASE_PREFIX: 'evb-viewer/releases/',
                    MIRROR_CHANNEL_KEY: 'evb-viewer/channels/stable.json',
                },
                { drill: true },
            ),
        ).toThrow('evb-viewer/drill/');
    });

    it('publishes a drill tag only into its configured isolated channel', async () => {
        const artifactDirectory = await createTestTemporaryDirectory('evb-mirror-drill-');
        await writeFile(join(artifactDirectory, 'asset.zip'), 'drill');
        const drillEnvironment = {
            ...environment,
            MIRROR_CHANNEL_KEY: 'evb-viewer/drill/123/channels/stable.json',
            MIRROR_RELEASE_PREFIX: 'evb-viewer/drill/123/releases/',
        };
        const stored = new Map<string, Buffer>();
        const puts: PutObjectCommand[] = [];
        const client = {
            send: vi.fn(async (command: unknown) => {
                if (command instanceof ListObjectsV2Command) {
                    return { Contents: [] };
                }
                const key =
                    command instanceof HeadObjectCommand || command instanceof GetObjectCommand || command instanceof PutObjectCommand
                        ? command.input.Key!
                        : '';
                if (command instanceof HeadObjectCommand) {
                    const bytes = stored.get(key);
                    return bytes ? { ContentLength: bytes.byteLength } : { $metadata: { httpStatusCode: 404 } };
                }
                if (command instanceof GetObjectCommand) {
                    const bytes = stored.get(key);
                    if (!bytes) {
                        const missing = new Error('missing');
                        Object.assign(missing, { $metadata: { httpStatusCode: 404 } });
                        throw missing;
                    }
                    return { Body: objectBody(bytes) };
                }
                if (command instanceof PutObjectCommand) {
                    puts.push(command);
                    const bytes = await commandBodyBytes(command.input.Body);
                    stored.set(key, bytes);
                    return {};
                }
                if (command instanceof ListObjectsV2Command) {
                    return { Contents: [] };
                }
                throw new Error(`Unexpected drill command: ${String(command)}`);
            }),
        };

        await expect(
            publishReleaseMirror({
                artifactDirectory,
                drill: true,
                environment: drillEnvironment,
                releaseTag: 'v0.0.0-drill.123',
                client,
            }),
        ).resolves.toMatchObject({ assets: [{ name: 'asset.zip' }] });

        expect(puts.map((command) => command.input.Key)).toEqual([
            'evb-viewer/drill/123/releases/v0.0.0-drill.123/asset.zip',
            'evb-viewer/drill/123/releases/v0.0.0-drill.123/manifest.json',
            'evb-viewer/drill/123/channels/stable.json',
        ]);
    });

    function createRetryFixture(failure: (attempt: number) => Error | undefined) {
        const stored = new Map<string, Buffer>();
        const putBodies: Buffer[] = [];
        const client = {
            send: vi.fn(async (command: unknown) => {
                if (command instanceof HeadObjectCommand) {
                    const bytes = stored.get(command.input.Key!);
                    return bytes ? { ContentLength: bytes.byteLength } : { $metadata: { httpStatusCode: 404 } };
                }
                if (command instanceof GetObjectCommand) {
                    const bytes = stored.get(command.input.Key!);
                    if (!bytes) {
                        throw Object.assign(new Error('missing'), { $metadata: { httpStatusCode: 404 } });
                    }
                    return { Body: objectBody(bytes) };
                }
                if (command instanceof PutObjectCommand) {
                    const bytes = await commandBodyBytes(command.input.Body);
                    if (command.input.Key!.endsWith('/asset.zip')) {
                        putBodies.push(bytes);
                        const error = failure(putBodies.length);
                        if (error) {
                            throw error;
                        }
                    }
                    stored.set(command.input.Key!, bytes);
                    return {};
                }
                if (command instanceof ListObjectsV2Command) {
                    return { Contents: [] };
                }
                throw new Error(`Unexpected command: ${String(command)}`);
            }),
        };

        return {
            client,
            putBodies,
            publish: async () => {
                const artifactDirectory = await createTestTemporaryDirectory('evb-mirror-retry-');
                await writeFile(join(artifactDirectory, 'asset.zip'), 'drill');
                return await publishReleaseMirror({
                    artifactDirectory,
                    client,
                    drill: true,
                    environment: {
                        ...environment,
                        MIRROR_CHANNEL_KEY: 'evb-viewer/drill/123/channels/stable.json',
                        MIRROR_RELEASE_PREFIX: 'evb-viewer/drill/123/releases/',
                    },
                    releaseTag: 'v0.0.0-drill.123',
                    uploadRetryDelayMs: 0,
                });
            },
        };
    }

    it('does not retry an upload the mirror rejected', async () => {
        const { publish, putBodies } = createRetryFixture(() =>
            Object.assign(new Error('AccessDenied'), { $metadata: { httpStatusCode: 403 } }),
        );

        await expect(publish()).rejects.toThrow('AccessDenied');

        expect(putBodies).toHaveLength(1);
    });

    function createMultipartFixture() {
        const stored = new Map<string, { bytes: Buffer; etag: string; metadata?: Record<string, string> | undefined }>();
        const openUploads = new Map<
            string,
            {
                key: string;
                metadata?: Record<string, string> | undefined;
                parts: Map<number, { bytes: Buffer; etag: string; md5: Buffer }>;
            }
        >();
        const commands: unknown[] = [];
        let createdUploads = 0;
        // Each part upload takes 1 s and each object read 2 s of mirror time.
        let clock = 0;
        const client = {
            send: vi.fn(async (command: unknown) => {
                commands.push(command);
                if (command instanceof UploadPartCommand) {
                    clock += 1_000;
                }
                if (command instanceof GetObjectCommand) {
                    clock += 2_000;
                }
                if (command instanceof HeadObjectCommand) {
                    const entry = stored.get(command.input.Key!);
                    return entry
                        ? { ContentLength: entry.bytes.byteLength, ETag: entry.etag, Metadata: entry.metadata }
                        : { $metadata: { httpStatusCode: 404 } };
                }
                if (command instanceof GetObjectCommand) {
                    const entry = stored.get(command.input.Key!);
                    if (!entry) {
                        throw Object.assign(new Error('missing'), { $metadata: { httpStatusCode: 404 } });
                    }
                    return { Body: objectBody(entry.bytes), ETag: entry.etag };
                }
                if (command instanceof PutObjectCommand) {
                    const bytes = await commandBodyBytes(command.input.Body);
                    const md5 = createHash('md5').update(bytes).digest();
                    if (command.input.ContentMD5) {
                        expect(command.input.ContentMD5).toBe(md5.toString('base64'));
                    }
                    const etag = `"${md5.toString('hex')}"`;
                    stored.set(command.input.Key!, { bytes, etag, metadata: command.input.Metadata });
                    return { ETag: etag };
                }
                if (command instanceof CreateMultipartUploadCommand) {
                    createdUploads += 1;
                    const uploadId = `upload-${createdUploads}`;
                    openUploads.set(uploadId, {
                        key: command.input.Key!,
                        metadata: command.input.Metadata,
                        parts: new Map(),
                    });
                    return { UploadId: uploadId };
                }
                if (command instanceof UploadPartCommand) {
                    const upload = openUploads.get(command.input.UploadId!);
                    if (!upload) {
                        throw new Error(`Part for unknown upload ${command.input.UploadId}`);
                    }
                    const bytes = await commandBodyBytes(command.input.Body);
                    if (bytes.byteLength !== command.input.ContentLength) {
                        throw new Error(
                            `Part ${command.input.PartNumber} declared ${command.input.ContentLength} bytes but carried ${bytes.byteLength}`,
                        );
                    }
                    const md5 = createHash('md5').update(bytes).digest();
                    expect(command.input.ContentMD5).toBe(md5.toString('base64'));
                    const etag = `"${md5.toString('hex')}"`;
                    upload.parts.set(command.input.PartNumber!, { bytes, etag, md5 });
                    return { ETag: etag };
                }
                if (command instanceof CompleteMultipartUploadCommand) {
                    const upload = openUploads.get(command.input.UploadId!);
                    if (!upload) {
                        throw new Error(`Completion for unknown upload ${command.input.UploadId}`);
                    }
                    const listed = command.input.MultipartUpload?.Parts ?? [];
                    if (listed.length !== upload.parts.size) {
                        throw new Error(`Completion listed ${listed.length} of ${upload.parts.size} parts`);
                    }
                    const partMd5s: Buffer[] = [];
                    const assembled = listed.map((part, index) => {
                        const storedPart = upload.parts.get(index + 1);
                        if (!storedPart || part.PartNumber !== index + 1 || part.ETag !== storedPart.etag) {
                            throw new Error(`Completion part ${index + 1} is out of order or mislabelled`);
                        }
                        partMd5s.push(storedPart.md5);
                        return storedPart.bytes;
                    });
                    const compositeEtag = `"${createHash('md5').update(Buffer.concat(partMd5s)).digest('hex')}-${listed.length}"`;
                    stored.set(upload.key, { bytes: Buffer.concat(assembled), etag: compositeEtag, metadata: upload.metadata });
                    openUploads.delete(command.input.UploadId!);
                    return { ETag: compositeEtag };
                }
                if (command instanceof AbortMultipartUploadCommand) {
                    openUploads.delete(command.input.UploadId!);
                    return {};
                }
                if (command instanceof DeleteObjectsCommand) {
                    for (const { Key } of command.input.Delete.Objects) {
                        stored.delete(Key);
                    }
                    return {};
                }
                if (command instanceof ListObjectsV2Command) {
                    const prefix = command.input.Prefix ?? '';
                    return {
                        Contents: [...stored.entries()]
                            .filter(([key]) => key.startsWith(prefix))
                            .map(([Key, entry]) => ({ Key, Size: entry.bytes.byteLength, ETag: entry.etag })),
                    };
                }
                throw new Error(`Unexpected command: ${String(command)}`);
            }),
        };

        return {
            client,
            commands,
            now: () => clock,
            openUploads,
            stored,
            publish: async (artifact: Buffer, partBytes: number, extraOptions: { readBackThresholdBytes?: number } = {}) => {
                const artifactDirectory = await createTestTemporaryDirectory('evb-mirror-multipart-');
                await writeFile(join(artifactDirectory, 'asset.zip'), artifact);
                return await publishReleaseMirror({
                    artifactDirectory,
                    client,
                    drill: true,
                    environment: {
                        ...environment,
                        MIRROR_CHANNEL_KEY: 'evb-viewer/drill/123/channels/stable.json',
                        MIRROR_RELEASE_PREFIX: 'evb-viewer/drill/123/releases/',
                    },
                    partBytes,
                    releaseTag: 'v0.0.0-drill.123',
                    uploadRetryDelayMs: 0,
                    ...extraOptions,
                });
            },
        };
    }

    it('rejects cross-channel tags, paths, cleanup traversal, conflicting flags and wrong drill IDs before S3', async () => {
        const { client } = createMultipartFixture();
        const tag = 'v0.1.605-nightly.20261215.1';
        const options = { environment, activateOnly: true, durableTransaction: true, channel: 'nightly', client, releaseTag: tag };
        for (const releaseTag of ['v0.1.605', 'v0.0.0-nightly.drill.1', 'v0.1.605-nightly.20260230.1']) {
            await expect(publishReleaseMirror({ ...options, releaseTag })).rejects.toThrow('Invalid release tag');
        }
        await expect(publishReleaseMirror({ ...options, channel: 'stable' })).rejects.toThrow('Invalid release tag');
        for (const overrides of [
            { MIRROR_RELEASE_PREFIX: 'evb-viewer/releases/' },
            { MIRROR_CHANNEL_KEY: 'evb-viewer/channels/stable.json' },
            { MIRROR_RELEASE_PREFIX: 'evb-viewer/nightly/../releases/' },
            { EVB_RELEASE_CHANNEL: 'stable' },
        ]) {
            await expect(publishReleaseMirror({ ...options, environment: { ...environment, ...overrides } })).rejects.toThrow();
        }
        for (const prefix of ['evb-viewer/drill/', 'evb-viewer/drill/1/../../', 'evb-viewer/drill/../nightly/', 'evb-viewer/drill/2/']) {
            await expect(cleanupMirrorPrefix({ prefix, environment: { ...environment, GITHUB_RUN_ID: '1' }, client })).rejects.toThrow();
        }
        const drill = {
            ...options,
            releaseTag: 'v0.0.0-nightly.drill.1',
            drill: true,
            environment: {
                ...environment,
                GITHUB_RUN_ID: '2',
                MIRROR_RELEASE_PREFIX: 'evb-viewer/nightly/drill/2/releases/',
                MIRROR_CHANNEL_KEY: 'evb-viewer/nightly/drill/2/channels/nightly.json',
            },
        };
        await expect(publishReleaseMirror(drill)).rejects.toThrow('Invalid release tag');
        await expect(reconcileReleasePromotion({ ...drill, githubState: {} })).rejects.toThrow('Invalid release tag');
        for (const override of [
            { GITHUB_RUN_ID: '1' },
            { GITHUB_RUN_ID: undefined },
            { MIRROR_RELEASE_PREFIX: 'evb-viewer/drill/2/releases/', MIRROR_CHANNEL_KEY: 'evb-viewer/drill/2/channels/nightly.json' },
            { MIRROR_CHANNEL_KEY: 'evb-viewer/nightly/drill/2/channels/stable.json' },
            { MIRROR_CHANNEL_KEY: 'evb-viewer/nightly/drill/3/channels/nightly.json' },
        ]) {
            await expect(publishReleaseMirror({ ...drill, environment: { ...drill.environment, ...override } })).rejects.toThrow(
                'matching evb-viewer/nightly/drill/',
            );
        }
        expect(client.send).not.toHaveBeenCalled();
    });

    it('requires a staged transaction before activating the Nightly pointer', async () => {
        const { client } = createMultipartFixture();
        const options = {
            environment,
            artifactDirectory: 'anything',
            channel: 'nightly',
            client,
            releaseTag: 'v0.1.605-nightly.20261215.1',
        };
        for (const attempt of [{}, { activateOnly: true }, { durableTransaction: true }]) {
            await expect(publishReleaseMirror({ ...options, ...attempt })).rejects.toThrow('Nightly publication requires --stage');
        }
        expect(client.send).not.toHaveBeenCalled();
    });

    it.each([
        { tag: 'v0.1.605-nightly.20261215.2', root: 'evb-viewer/nightly/', drill: false },
        { tag: 'v0.0.0-nightly.drill.543', root: 'evb-viewer/nightly/drill/543/', drill: true },
    ])('stages, activates and reconciles $tag without pruning release objects', async ({ tag, root, drill }) => {
        const { client, commands, stored } = createMultipartFixture();
        const artifactDirectory = await createTestTemporaryDirectory('evb-mirror-stage-');
        await writeFile(join(artifactDirectory, 'package.zip'), 'fixture');
        const settings = {
            client,
            artifactDirectory,
            channel: 'nightly',
            releaseTag: tag,
            drill,
            environment: {
                ...environment,
                EVB_RELEASE_CHANNEL: 'nightly',
                ...(drill
                    ? {
                          GITHUB_RUN_ID: '543',
                          MIRROR_RELEASE_PREFIX: root + 'releases/',
                          MIRROR_CHANNEL_KEY: root + 'channels/nightly.json',
                      }
                    : {}),
            },
        };
        const channelKey = root + 'channels/nightly.json';
        const transaction = `${root}transactions/${tag}.json`;
        await publishReleaseMirror({ ...settings, publishChannel: false });
        expect(stored.has(channelKey)).toBe(false);
        await publishReleaseMirror({ ...settings, activateOnly: true, durableTransaction: true });
        expect([...stored.keys()].sort()).toEqual(
            [channelKey, transaction, `${root}releases/${tag}/manifest.json`, `${root}releases/${tag}/package.zip`].sort(),
        );
        expect(JSON.parse(stored.get(channelKey)!.bytes.toString()).release.tag).toBe(tag);
        await expect(
            reconcileReleasePromotion({
                ...settings,
                githubState: { tagName: tag, isDraft: false, isPrerelease: true, assets: [{ name: 'SHA256SUMS' }] },
            }),
        ).resolves.toBe('public');
        expect(JSON.parse(stored.get(transaction)!.bytes.toString()).promotion).toBe('public');
        expect(commands.some((command) => command instanceof DeleteObjectsCommand || command instanceof DeleteObjectCommand)).toBe(false);
    });

    it('feeds a real staged, then activated Nightly inventory and its GitHub-only producer to Landing', async () => {
        const { client, stored } = createMultipartFixture();
        const artifactDirectory = await createTestTemporaryDirectory('evb-mirror-landing-receipt-');
        const tag = 'v0.1.607-nightly.20261215.2';
        const prefix = 'EVB-Viewer-' + tag.slice(1);
        const blobDirectory = await createTestTemporaryDirectory('evb-mirror-landing-blobs-');
        const appBytes = Buffer.from('fixture only Android HTML');
        const gz = gzipSync(appBytes);
        const assetHash = createHash('sha256').update(appBytes).digest('hex');
        await writeFile(join(blobDirectory, assetHash + '.gz'), gz);
        const apk = Buffer.from('fixture only APK');
        const certificate = 'b'.repeat(64);
        const { privateKey, publicKey } = generateKeyPairSync('ed25519');
        const trustedKeys = 'fixture:' + publicKey.export({ type: 'spki', format: 'der' }).subarray(-32).toString('base64');
        const android = androidAssetNames(tag);
        const signedManifest = Buffer.from(
            JSON.stringify({
                schema: 'evb-android-web-bundle/1',
                tag,
                version: tag.slice(1),
                commitSha: 'a'.repeat(40),
                bridgeAbi: 6,
                minWebViewMajor: 124,
                storageSchema: { reads: [1], writes: 1 },
                minShellVersionCode: 1,
                entry: 'index.html',
                files: [{ path: 'index.html', sha256: assetHash, size: appBytes.length, gzSize: gz.length }],
                totalBytes: appBytes.length,
                apk: {
                    name: android.apk,
                    sha256: createHash('sha256').update(apk).digest('hex'),
                    signingCertSha256: certificate,
                    size: apk.length,
                    versionCode: androidNightlyVersionCode(tag),
                },
            }),
        );
        const signature = JSON.stringify({
            keyId: 'fixture',
            alg: 'Ed25519',
            sig: sign(null, signedManifest, privateKey).toString('base64'),
        });
        await Promise.all([
            writeFile(join(artifactDirectory, android.apk), apk),
            writeFile(join(artifactDirectory, android.manifest), signedManifest),
            writeFile(join(artifactDirectory, android.signature), signature),
            ...[
                android.zip,
                android.provenance,
                prefix + '-arm64.dmg',
                prefix + '-arm64.zip',
                prefix + '-x64-setup.exe',
                prefix + '-arm64-setup.exe',
                prefix + '-amd64.deb',
                prefix + '-arm64.deb',
                prefix + '-win-x64-provenance.json',
                prefix + '-win-arm64-provenance.json',
                'latest-mac.yml',
                'latest-win-x64.yml',
                'latest-win-arm64.yml',
                RELEASE_SHARED_ARCHIVE,
            ].map((name) => writeFile(join(artifactDirectory, name), 'fixture only: ' + name)),
        ]);
        const checksum = await generateAndVerifyReleaseChecksums(artifactDirectory);
        expect(MIRROR_EXCLUDED_ASSETS).toEqual(new Set([RELEASE_SHARED_ARCHIVE]));
        const githubAssets = await Promise.all(
            [...checksum.assetNames, 'SHA256SUMS'].map(async (name) => {
                const bytes = await readFile(join(artifactDirectory, name));
                return { name, size: bytes.length, digest: 'sha256:' + createHash('sha256').update(bytes).digest('hex') };
            }),
        );
        const settings = {
            artifactDirectory,
            channel: 'nightly',
            client,
            releaseTag: tag,
            environment: {
                ...environment,
                EVB_RELEASE_CHANNEL: 'nightly',
                EVB_ANDROID_WEB_BLOBS: blobDirectory,
                EVB_ANDROID_TRUSTED_OTA_KEYS: trustedKeys,
                EVB_ANDROID_SIGNING_CERT_SHA256: certificate,
            },
        };
        const mirrorBase = 'https://mirror.example.test/evb-viewer/nightly/releases';
        const probes: string[] = [];
        // Emulate only serving the AWS-written bytes over its public HTTPS paths.
        vi.stubGlobal(
            'fetch',
            vi.fn(async (url: string) => {
                probes.push(url);
                const asset = stored.get(new URL(url).pathname.slice(1));
                return asset ? new Response(Uint8Array.from(asset.bytes)) : new Response(null, { status: 404 });
            }),
        );
        try {
            await publishReleaseMirror({ ...settings, publishChannel: false });
            await expect(readActiveNightlyWitness(mirrorBase, new Set(), 1_200)).resolves.toBeNull();
            await publishReleaseMirror({ ...settings, activateOnly: true, durableTransaction: true });
            const witness = await readActiveNightlyWitness(mirrorBase, new Set(), 1_200);
            expect(witness?.tag).toBe(tag);
            expect(witness?.assets.has(RELEASE_SHARED_ARCHIVE)).toBe(false);
            expect(stored.has('evb-viewer/nightly/releases/' + tag + '/' + RELEASE_SHARED_ARCHIVE)).toBe(false);
            await expect(githubAssetsMatchNightlyWitness(githubAssets, witness!, 1_200)).resolves.toBe(true);
            expect(probes).toContain(mirrorBase + '/' + tag + '/SHA256SUMS');
            expect(probes.some((url) => url.endsWith('/' + RELEASE_SHARED_ARCHIVE))).toBe(false);
        } finally {
            vi.unstubAllGlobals();
        }
    });

    it.each([
        { channel: 'stable', tag: 'v0.0.0-drill.543', root: 'evb-viewer/drill/543/' },
        { channel: 'nightly', tag: 'v0.0.0-nightly.drill.543', root: 'evb-viewer/nightly/drill/543/' },
    ])('stages and privately verifies a signed raw Android CAS object in the $channel drill only', async ({ channel, tag, root }) => {
        const { client, commands, stored } = createMultipartFixture();
        const artifactDirectory = await createTestTemporaryDirectory('evb-mirror-android-drill-');
        const blobs = join(artifactDirectory, '.cas');
        await mkdir(blobs);
        const raw = Buffer.from('fixture app HTML');
        const compressed = gzipSync(raw);
        const digest = createHash('sha256').update(raw).digest('hex');
        const apk = Buffer.from('fixture APK');
        const certificate = 'b'.repeat(64);
        const { privateKey, publicKey } = generateKeyPairSync('ed25519');
        const trustedKeys = `fixture:${publicKey.export({ type: 'spki', format: 'der' }).subarray(-32).toString('base64')}`;
        const names = androidAssetNames(tag);
        const manifest = Buffer.from(
            JSON.stringify({
                schema: 'evb-android-web-bundle/1',
                version: tag.slice(1),
                tag,
                commitSha: 'a'.repeat(40),
                bridgeAbi: 4,
                minWebViewMajor: 124,
                minShellVersionCode: 1,
                storageSchema: { writes: 1, reads: [1] },
                entry: 'index.html',
                files: [{ path: 'index.html', sha256: digest, size: raw.byteLength, gzSize: compressed.byteLength }],
                totalBytes: raw.byteLength,
                apk: {
                    name: names.apk,
                    size: apk.byteLength,
                    versionCode: 1,
                    sha256: createHash('sha256').update(apk).digest('hex'),
                    signingCertSha256: certificate,
                },
            }),
        );
        await Promise.all([
            writeFile(join(blobs, digest + '.gz'), compressed),
            writeFile(join(artifactDirectory, names.apk), apk),
            writeFile(join(artifactDirectory, names.manifest), manifest),
            writeFile(
                join(artifactDirectory, names.signature),
                JSON.stringify({
                    keyId: 'fixture',
                    alg: 'Ed25519',
                    sig: sign(null, manifest, privateKey).toString('base64'),
                }),
            ),
            writeFile(join(artifactDirectory, names.zip), 'fixture zip'),
            writeFile(join(artifactDirectory, names.provenance), 'fixture provenance'),
        ]);
        const runtime = {
            ...environment,
            GITHUB_RUN_ID: '543',
            EVB_RELEASE_CHANNEL: channel,
            MIRROR_RELEASE_PREFIX: root + 'releases/',
            MIRROR_CHANNEL_KEY: root + 'channels/' + channel + '.json',
            EVB_ANDROID_WEB_BLOBS: blobs,
            EVB_ANDROID_TRUSTED_OTA_KEYS: trustedKeys,
            EVB_ANDROID_SIGNING_CERT_SHA256: certificate,
        };
        const settings = { channel, drill: true, client, artifactDirectory, releaseTag: tag, environment: runtime };
        await publishReleaseMirror({ ...settings, publishChannel: false });
        const key = `${root}android-web/blobs/sha256/${digest.slice(0, 2)}/${digest}.gz`;
        expect(stored.get(key)?.bytes).toEqual(compressed);
        await publishReleaseMirror({ ...settings, activateOnly: true, durableTransaction: true });
        expect([...stored.keys()].every((storedKey) => storedKey.startsWith(root))).toBe(true);

        commands.length = 0;
        const fetchFn: typeof fetch = async (input) => {
            expect(String(input)).toContain(root + 'channels/' + channel + '.json');
            return new Response(null, { status: 404 });
        };
        await expect(
            verifyMirrorObjects({
                channel,
                tag,
                requireAndroid: true,
                drillRunId: '543',
                env: runtime,
                fetchFn,
                createMirrorClientFn: () => ({ bucket: 'releases', client: client as never }),
            }),
        ).resolves.toEqual({ tag, publicRoute: false });
        expect(commands.filter((command) => command instanceof HeadObjectCommand).map((command) => command.input.Key)).toContain(key);
        expect(
            commands.every(
                (command) =>
                    (command instanceof GetObjectCommand || command instanceof HeadObjectCommand) && command.input.Key?.startsWith(root),
            ),
        ).toBe(true);
    });

    const multipartAssetKey = 'evb-viewer/drill/123/releases/v0.0.0-drill.123/asset.zip';

    it('uploads a large artifact as ordered parts and completes it immutably', async () => {
        const artifact = Buffer.from('multipart drill payload');
        const fixture = createMultipartFixture();
        vi.spyOn(Date, 'now').mockImplementation(fixture.now);
        const log = captureLog();

        await expect(fixture.publish(artifact, 8)).resolves.toMatchObject({
            assets: [
                {
                    name: 'asset.zip',
                    size: artifact.byteLength,
                },
            ],
        });

        const creates = fixture.commands.filter((command) => command instanceof CreateMultipartUploadCommand);
        expect(creates).toHaveLength(1);
        expect(creates[0]?.input).toMatchObject({
            Bucket: 'releases',
            CacheControl: 'public, max-age=31536000, immutable',
            ContentType: 'application/zip',
            Key: multipartAssetKey,
            Metadata: { sha256: createHash('sha256').update(artifact).digest('hex') },
        });
        const parts = fixture.commands
            .filter((command) => command instanceof UploadPartCommand)
            .map((command) => [command.input.PartNumber, command.input.ContentLength])
            .sort((left, right) => (left[0] ?? 0) - (right[0] ?? 0));
        expect(parts).toEqual([
            [1, 8],
            [2, 8],
            [3, 7],
        ]);
        const completes = fixture.commands.filter((command) => command instanceof CompleteMultipartUploadCommand);
        expect(completes).toHaveLength(1);
        expect(completes[0]?.input.IfNoneMatch).toBe('*');
        expect(fixture.commands.some((command) => command instanceof PutObjectCommand && command.input.Key === multipartAssetKey)).toBe(
            false,
        );
        expect(fixture.stored.get(multipartAssetKey)?.bytes.equals(artifact)).toBe(true);
        expect(fixture.openUploads.size).toBe(0);
        // The upload and the verification read-back are reported apart.
        expect(log).toContain('Uploaded asset.zip in 5.0s (upload 3.0s, read-back 2.0s, 3 parts)');
    });

    it('deletes only drill mirror prefixes', async () => {
        const deletions: DeleteObjectsCommand[] = [];
        const client = {
            send: vi.fn(async (command: unknown) => {
                if (command instanceof ListObjectsV2Command) {
                    expect(command.input.Prefix).toBe('evb-viewer/drill/123/');
                    return {
                        Contents: [{ Key: 'evb-viewer/drill/123/releases/asset' }, { Key: 'evb-viewer/drill/123/channels/stable.json' }],
                    };
                }
                if (command instanceof DeleteObjectsCommand) {
                    deletions.push(command);
                    return {};
                }
                throw new Error(`Unexpected cleanup command: ${String(command)}`);
            }),
        };

        await expect(
            cleanupMirrorPrefix({
                environment: { ...environment, GITHUB_RUN_ID: '123' },
                prefix: 'evb-viewer/drill/123/',
                client,
            }),
        ).resolves.toMatchObject({ deletedKeys: ['evb-viewer/drill/123/releases/asset', 'evb-viewer/drill/123/channels/stable.json'] });
        expect(deletions[0]?.input.Delete?.Objects).toEqual([
            { Key: 'evb-viewer/drill/123/releases/asset' },
            { Key: 'evb-viewer/drill/123/channels/stable.json' },
        ]);
        await expect(
            cleanupMirrorPrefix({
                environment: { ...environment, GITHUB_RUN_ID: '123' },
                prefix: 'evb-viewer/releases/',
                client,
            }),
        ).rejects.toThrow('non-drill mirror prefix');
    });

    it('allows cleanup only in the current run and channel', async () => {
        const { client, stored } = createMultipartFixture();
        const stable = 'evb-viewer/drill/123/manually-staged.zip';
        const nightlyRoot = 'evb-viewer/nightly/drill/123/';
        const nightlyKeys = [
            nightlyRoot + 'releases/v0.0.0-nightly.drill.123/manifest.json',
            nightlyRoot + 'transactions/v0.0.0-nightly.drill.123.json',
            nightlyRoot + 'channels/nightly.json',
            nightlyRoot + 'android-web/blobs/sha256/aa/' + 'a'.repeat(64) + '.gz',
        ];
        const protectedKeys = [
            stable,
            'evb-viewer/nightly/drill/124/manifest.json',
            'evb-viewer/nightly/channels/nightly.json',
            'evb-viewer/channels/stable.json',
        ];
        for (const key of [...nightlyKeys, ...protectedKeys]) {
            stored.set(key, { bytes: Buffer.from('fixture'), etag: '"fixture"' });
        }
        const nightlyEnv = { ...environment, GITHUB_RUN_ID: '123', EVB_RELEASE_CHANNEL: 'nightly' };
        for (const [prefix, env, channel] of [
            [nightlyRoot, environment, undefined],
            [nightlyRoot, { ...environment, GITHUB_RUN_ID: '123' }, undefined],
            [nightlyRoot, { ...environment, GITHUB_RUN_ID: '123' }, 'nightly'],
            [nightlyRoot, { ...nightlyEnv, GITHUB_RUN_ID: '' }, undefined],
            [nightlyRoot, { ...nightlyEnv, GITHUB_RUN_ID: '124' }, undefined],
            [nightlyRoot, { ...nightlyEnv, GITHUB_RUN_ID: '12/3' }, undefined],
            [nightlyRoot, { ...nightlyEnv, EVB_RELEASE_CHANNEL: 'stable' }, 'nightly'],
            ['evb-viewer/drill/123/', nightlyEnv, undefined],
            ['evb-viewer/nightly/drill/123/../', nightlyEnv, undefined],
        ] as const) {
            await expect(cleanupMirrorPrefix({ prefix, environment: env, client, ...(channel ? { channel } : {}) })).rejects.toThrow();
        }
        expect(client.send).not.toHaveBeenCalled();
        await expect(cleanupMirrorPrefix({ prefix: nightlyRoot, environment: nightlyEnv, client })).resolves.toEqual({
            deletedKeys: nightlyKeys,
        });
        expect([...stored.keys()]).toEqual(protectedKeys);
    });

    it('uploads verified artifacts and JSON pointers before pruning stale releases', async () => {
        const artifactDirectory = await createTestTemporaryDirectory('evb-mirror-');
        await writeFile(join(artifactDirectory, 'EVB Viewer.exe'), 'windows');
        await writeFile(join(artifactDirectory, 'latest.yml'), 'version: 1');
        await writeFile(join(artifactDirectory, '.ignored'), 'hidden');
        await mkdir(join(artifactDirectory, 'nested'));

        const puts: PutObjectCommand[] = [];
        const deletions: DeleteObjectsCommand[] = [];
        const stored = new Map<
            string,
            {
                bytes: Buffer;
                sha256: string;
            }
        >();
        let listPage = 0;
        const client = {
            send: vi.fn(async (command: unknown) => {
                if (command instanceof PutObjectCommand) {
                    puts.push(command);
                    stored.set(command.input.Key!, {
                        bytes: await commandBodyBytes(command.input.Body),
                        sha256: command.input.Metadata!.sha256!,
                    });
                    return {};
                }
                if (command instanceof HeadObjectCommand) {
                    const object = stored.get(command.input.Key!);
                    return {
                        ContentLength: object?.bytes.byteLength,
                        Metadata: { sha256: object?.sha256 },
                    };
                }
                if (command instanceof ListObjectsV2Command) {
                    if (command.input.Prefix === 'evb-viewer/releases/v2.0.0/') {
                        return { Contents: [] };
                    }
                    listPage += 1;
                    return listPage === 1
                        ? {
                              Contents: ['v1.0.0', 'v1.1.0', 'v1.2.0'].map((tag) => ({ Key: `evb-viewer/releases/${tag}/asset` })),
                              NextContinuationToken: 'page-2',
                          }
                        : {
                              Contents: [
                                  { Key: 'evb-viewer/releases/v1.3.0/asset' },
                                  { Key: 'evb-viewer/releases/v2.0.0/asset' },
                                  { Key: 'evb-viewer/releases/not-a-version/asset' },
                              ],
                          };
                }
                if (command instanceof GetObjectCommand) {
                    const object = stored.get(command.input.Key!);
                    if (object) {
                        return { Body: objectBody(object.bytes) };
                    }
                    if (command.input.Key === 'evb-viewer/transactions/v1.3.0.json') {
                        const record = { schemaVersion: 1, releaseTag: 'v1.3.0', activatedChannel: { tag: 'v1.3.0' } };
                        return { ETag: '"record"', Body: objectBody(Buffer.from(JSON.stringify(record))) };
                    }
                    const missing = new Error('missing');
                    Object.assign(missing, { $metadata: { httpStatusCode: 404 } });
                    throw missing;
                }
                if (command instanceof DeleteObjectsCommand) {
                    deletions.push(command);
                    return {};
                }
                throw new Error(`Unexpected command: ${String(command)}`);
            }),
        };

        const result = await publishReleaseMirror({
            artifactDirectory,
            releaseTag: 'v2.0.0',
            environment,
            client,
        });

        expect(result.assets.map((asset) => asset.name)).toEqual(['EVB Viewer.exe', 'latest.yml']);
        expect(result.prunedTags).toEqual(['v1.0.0']);
        const putKeys = puts.map((command) => command.input.Key);
        expect(new Set(putKeys.slice(0, 2))).toEqual(
            new Set(['evb-viewer/releases/v2.0.0/EVB Viewer.exe', 'evb-viewer/releases/v2.0.0/latest.yml']),
        );
        expect(putKeys.slice(2)).toEqual(['evb-viewer/releases/v2.0.0/manifest.json', 'evb-viewer/channels/stable.json']);
        const exePut = puts.find((command) => command.input.Key === 'evb-viewer/releases/v2.0.0/EVB Viewer.exe');
        expect(exePut?.input).toMatchObject({
            Bucket: 'releases',
            ContentLength: 7,
            ContentType: 'application/vnd.microsoft.portable-executable',
            CacheControl: 'public, max-age=31536000, immutable',
            IfNoneMatch: '*',
        });
        expect(puts[2]?.input.IfNoneMatch).toBe('*');
        expect(puts.at(-1)?.input.IfNoneMatch).toBe('*');
        expect(puts.at(-1)?.input.IfMatch).toBeUndefined();
        expect(puts.at(-1)?.input.CacheControl).toBe('no-cache, no-store, must-revalidate');
        expect(deletions[0]?.input.Delete?.Objects).toEqual([{ Key: 'evb-viewer/releases/v1.0.0/asset' }]);
        // 1 upfront prefix list replaces 3 per-object HeadObject pre-checks, and
        // 1 read of the record of v1.3.0 shows that it was live.
        expect(client.send).toHaveBeenCalledTimes(15);
    });

    it('stages immutable release objects without publishing the stable channel', async () => {
        const artifactDirectory = await createTestTemporaryDirectory('evb-mirror-stage-');
        await writeFile(join(artifactDirectory, 'asset.zip'), 'staged');
        const puts: PutObjectCommand[] = [];
        const listPrefixes: string[] = [];
        const stored = new Map<
            string,
            {
                bytes: Buffer;
                sha256: string;
            }
        >();
        const client = {
            send: vi.fn(async (command: unknown) => {
                if (command instanceof PutObjectCommand) {
                    puts.push(command);
                    stored.set(command.input.Key!, {
                        bytes: await commandBodyBytes(command.input.Body),
                        sha256: command.input.Metadata!.sha256!,
                    });
                    return {};
                }
                if (command instanceof HeadObjectCommand) {
                    const object = stored.get(command.input.Key!);
                    if (!object) {
                        return { $metadata: { httpStatusCode: 404 } };
                    }
                    return {
                        ContentLength: object.bytes.byteLength,
                        Metadata: { sha256: object.sha256 },
                    };
                }
                if (command instanceof ListObjectsV2Command) {
                    listPrefixes.push(command.input.Prefix ?? '');
                    return { Contents: [] };
                }
                if (command instanceof GetObjectCommand) {
                    const object = stored.get(command.input.Key!);
                    if (!object) {
                        throw new Error('Unexpected missing staged object');
                    }
                    return { Body: objectBody(object.bytes) };
                }
                throw new Error(`Unexpected staging command: ${String(command)}`);
            }),
        };

        const result = await publishReleaseMirror({
            artifactDirectory,
            releaseTag: 'v2.1.0',
            publishChannel: false,
            environment,
            client,
        });

        expect(puts.map((command) => command.input.Key)).toEqual([
            'evb-viewer/releases/v2.1.0/asset.zip',
            'evb-viewer/releases/v2.1.0/manifest.json',
        ]);
        expect(result.prunedTags).toEqual([]);
        expect(listPrefixes).toEqual(['evb-viewer/releases/v2.1.0/']);
        expect(client.send).not.toHaveBeenCalledWith(expect.any(HeadObjectCommand));
        expect(client.send).not.toHaveBeenCalledWith(expect.any(DeleteObjectsCommand));
    });

    it('keeps same-tag mirror repair byte-identical with Windows ARM64 in the core set', async () => {
        const artifactDirectory = await createTestTemporaryDirectory('evb-mirror-repair-');
        await writeFile(join(artifactDirectory, 'core.zip'), 'core');
        const stored = new Map<
            string,
            {
                bytes: Buffer;
                sha256: string;
            }
        >();
        const puts: PutObjectCommand[] = [];
        const client = {
            send: vi.fn(async (command: unknown) => {
                if (command instanceof PutObjectCommand) {
                    puts.push(command);
                    stored.set(command.input.Key!, {
                        bytes: await commandBodyBytes(command.input.Body),
                        sha256: command.input.Metadata!.sha256!,
                    });
                    return {};
                }
                if (command instanceof HeadObjectCommand) {
                    const object = stored.get(command.input.Key!);
                    return object
                        ? {
                              ContentLength: object.bytes.byteLength,
                              Metadata: { sha256: object.sha256 },
                          }
                        : { $metadata: { httpStatusCode: 404 } };
                }
                if (command instanceof ListObjectsV2Command) {
                    const prefix = command.input.Prefix ?? '';
                    return {
                        Contents: [...stored.entries()]
                            .filter(([key]) => key.startsWith(prefix))
                            .map(([Key, object]) => ({ Key, Size: object.bytes.byteLength })),
                    };
                }
                if (command instanceof GetObjectCommand) {
                    const object = stored.get(command.input.Key!);
                    if (!object) {
                        throw new Error('Unexpected missing repair object');
                    }
                    return { Body: objectBody(object.bytes) };
                }
                throw new Error(`Unexpected repair command: ${String(command)}`);
            }),
        };

        await writeFile(join(artifactDirectory, 'EVB-Viewer-2.1.0-arm64-setup.exe'), 'arm installer');
        await writeFile(join(artifactDirectory, 'EVB-Viewer-2.1.0-win-arm64-provenance.json'), '{}');
        const log = captureLog();
        const first = await publishReleaseMirror({
            artifactDirectory,
            releaseTag: 'v2.1.0',
            publishChannel: false,
            environment,
            client,
        });
        const repaired = await publishReleaseMirror({
            artifactDirectory,
            releaseTag: 'v2.1.0',
            publishChannel: false,
            environment,
            client,
        });

        expect(first.assets.map((asset) => asset.name)).toEqual([
            'core.zip',
            'EVB-Viewer-2.1.0-arm64-setup.exe',
            'EVB-Viewer-2.1.0-win-arm64-provenance.json',
        ]);
        expect(repaired.assets).toEqual(first.assets);
        const repairPutKeys = puts.map((command) => command.input.Key);
        expect(new Set(repairPutKeys.slice(0, 3))).toEqual(
            new Set([
                'evb-viewer/releases/v2.1.0/core.zip',
                'evb-viewer/releases/v2.1.0/EVB-Viewer-2.1.0-arm64-setup.exe',
                'evb-viewer/releases/v2.1.0/EVB-Viewer-2.1.0-win-arm64-provenance.json',
            ]),
        );
        expect(repairPutKeys.slice(3)).toEqual(['evb-viewer/releases/v2.1.0/manifest.json']);
        expect(log.filter((line) => line.includes('core.zip'))).toEqual([
            'Uploading core.zip (4 bytes)',
            expect.stringMatching(/^Uploaded core\.zip in \d+\.\ds \(upload \d+\.\ds, read-back \d+\.\ds\)$/u),
            expect.stringMatching(/^Already verified core\.zip \(4 bytes, read-back \d+\.\ds\)$/u),
        ]);
    });

    it('completes an interrupted same-tag mirror from the same bytes without re-uploading finished objects', async () => {
        const artifactDirectory = await createTestTemporaryDirectory('evb-mirror-resume-');
        await writeFile(join(artifactDirectory, 'core.zip'), 'core-payload-largest');
        await writeFile(join(artifactDirectory, 'EVB-Viewer-2.1.0-x64-setup.exe'), 'installer');
        await writeFile(join(artifactDirectory, 'SHA256SUMS'), 'sums');
        const stored = new Map<
            string,
            {
                bytes: Buffer;
                sha256: string;
            }
        >();
        const puts: string[] = [];
        let rejectedInstaller = false;
        const client = {
            send: vi.fn(async (command: unknown) => {
                if (command instanceof PutObjectCommand) {
                    const key = command.input.Key!;
                    if (key.endsWith('EVB-Viewer-2.1.0-x64-setup.exe') && !rejectedInstaller) {
                        rejectedInstaller = true;
                        throw Object.assign(new Error('AccessDenied'), { $metadata: { httpStatusCode: 403 } });
                    }
                    puts.push(key);
                    stored.set(key, {
                        bytes: await commandBodyBytes(command.input.Body),
                        sha256: command.input.Metadata!.sha256!,
                    });
                    return {};
                }
                if (command instanceof HeadObjectCommand) {
                    const object = stored.get(command.input.Key!);
                    return object
                        ? {
                              ContentLength: object.bytes.byteLength,
                              Metadata: { sha256: object.sha256 },
                          }
                        : { $metadata: { httpStatusCode: 404 } };
                }
                if (command instanceof ListObjectsV2Command) {
                    const prefix = command.input.Prefix ?? '';
                    return {
                        Contents: [...stored.entries()]
                            .filter(([key]) => key.startsWith(prefix))
                            .map(([Key, object]) => ({ Key, Size: object.bytes.byteLength })),
                    };
                }
                if (command instanceof GetObjectCommand) {
                    const object = stored.get(command.input.Key!);
                    if (!object) {
                        throw new Error('Unexpected missing repair object');
                    }
                    return { Body: objectBody(object.bytes) };
                }
                throw new Error(`Unexpected resume command: ${String(command)}`);
            }),
        };
        const publishOptions = {
            artifactDirectory,
            releaseTag: 'v2.1.0',
            publishChannel: false,
            environment,
            client,
            fileConcurrency: 1,
        };

        await expect(publishReleaseMirror(publishOptions)).rejects.toThrow('AccessDenied');
        expect(puts).toEqual(['evb-viewer/releases/v2.1.0/core.zip']);

        const resumed = await publishReleaseMirror(publishOptions);

        expect(resumed.assets.map((asset) => asset.name)).toEqual(['core.zip', 'EVB-Viewer-2.1.0-x64-setup.exe', 'SHA256SUMS']);
        expect(puts.slice(1)).toEqual([
            'evb-viewer/releases/v2.1.0/EVB-Viewer-2.1.0-x64-setup.exe',
            'evb-viewer/releases/v2.1.0/SHA256SUMS',
            'evb-viewer/releases/v2.1.0/manifest.json',
        ]);
        expect(stored.get('evb-viewer/releases/v2.1.0/core.zip')?.bytes.toString()).toBe('core-payload-largest');
        expect(stored.get('evb-viewer/releases/v2.1.0/EVB-Viewer-2.1.0-x64-setup.exe')?.bytes.toString()).toBe('installer');
    });

    it('rejects invalid input, missing credentials, empty folders, and verification mismatches', async () => {
        await expect(
            publishReleaseMirror({
                artifactDirectory: '',
                releaseTag: '',
                environment,
                client: { send: vi.fn() },
            }),
        ).rejects.toThrow('Usage:');
        await expect(
            publishReleaseMirror({
                artifactDirectory: '/tmp',
                releaseTag: 'latest',
                environment,
                client: { send: vi.fn() },
            }),
        ).rejects.toThrow('Invalid release tag');
        expect(() => requireEnvironment({}, 'MIRROR_S3_BUCKET')).toThrow('Missing required environment variable');

        const emptyDirectory = await createTestTemporaryDirectory('evb-mirror-empty-');
        await writeFile(join(emptyDirectory, '.ignored'), 'hidden');
        await expect(
            publishReleaseMirror({
                artifactDirectory: emptyDirectory,
                releaseTag: 'v1.0.0',
                environment,
                client: { send: vi.fn() },
            }),
        ).rejects.toThrow('No release artifacts');

        const directoryOnly = await createTestTemporaryDirectory('evb-mirror-directory-');
        await mkdir(join(directoryOnly, 'nested'));
        await expect(
            publishReleaseMirror({
                artifactDirectory: directoryOnly,
                releaseTag: 'v1.0.0',
                environment,
                client: { send: vi.fn() },
            }),
        ).rejects.toThrow('No regular release artifact files');

        const artifactDirectory = await createTestTemporaryDirectory('evb-mirror-invalid-');
        await writeFile(join(artifactDirectory, 'asset.zip'), 'zip');
        const client = {
            send: vi.fn(async (command: unknown) => {
                if (command instanceof ListObjectsV2Command) {
                    return { Contents: [{ Key: 'evb-viewer/releases/v1.0.0/asset.zip' }] };
                }
                if (command instanceof HeadObjectCommand) {
                    return {
                        ContentLength: 999,
                        Metadata: { sha256: 'wrong' },
                    };
                }
                if (command instanceof GetObjectCommand) {
                    return { Body: objectBody(Buffer.from('wrong')) };
                }
                return {};
            }),
        };
        await expect(
            publishReleaseMirror({
                artifactDirectory,
                releaseTag: 'v1.0.0',
                environment,
                client,
            }),
        ).rejects.toThrow('Immutable mirror object mismatch');
    });

    it('rejects an existing object whose trusted-looking metadata hides different bytes', async () => {
        const artifactDirectory = await createTestTemporaryDirectory('evb-mirror-forged-metadata-');
        const artifact = Buffer.from('intended bytes');
        await writeFile(join(artifactDirectory, 'asset.zip'), artifact);
        const sha256 = createHash('sha256').update(artifact).digest('hex');
        const puts: PutObjectCommand[] = [];
        const client = {
            send: vi.fn(async (command: unknown) => {
                if (command instanceof ListObjectsV2Command) {
                    return { Contents: [{ Key: 'evb-viewer/releases/v3.0.1/asset.zip', Size: artifact.byteLength }] };
                }
                if (command instanceof HeadObjectCommand) {
                    return {
                        ContentLength: artifact.byteLength,
                        Metadata: { sha256 },
                    };
                }
                if (command instanceof GetObjectCommand) {
                    return { Body: objectBody(Buffer.from('tampered bytes')) };
                }
                if (command instanceof PutObjectCommand) {
                    puts.push(command);
                    return {};
                }
                throw new Error(`Unexpected command: ${String(command)}`);
            }),
        };

        await expect(
            publishReleaseMirror({
                artifactDirectory,
                releaseTag: 'v3.0.1',
                publishChannel: false,
                environment,
                client,
            }),
        ).rejects.toThrow('Immutable mirror object mismatch');
        expect(puts).toEqual([]);
    });

    it('rejects a concurrent conditional creator according to its downloaded bytes', async () => {
        const racingBytes = Buffer.from('racing attacker');
        const artifactDirectory = await createTestTemporaryDirectory('evb-mirror-race-');
        const intendedBytes = Buffer.from('release bytes');
        await writeFile(join(artifactDirectory, 'asset.zip'), intendedBytes);
        const stored = new Map<string, Buffer>();
        const puts: PutObjectCommand[] = [];
        const client = {
            send: vi.fn(async (command: unknown) => {
                if (command instanceof ListObjectsV2Command) {
                    return { Contents: [] };
                }
                const key =
                    command instanceof HeadObjectCommand || command instanceof GetObjectCommand || command instanceof PutObjectCommand
                        ? command.input.Key!
                        : '';
                if (command instanceof ListObjectsV2Command) {
                    return { Contents: [] };
                }
                if (command instanceof HeadObjectCommand) {
                    const bytes = stored.get(key);
                    return bytes ? { ContentLength: bytes.byteLength } : { $metadata: { httpStatusCode: 404 } };
                }
                if (command instanceof PutObjectCommand) {
                    puts.push(command);
                    expect(command.input.IfNoneMatch).toBe('*');
                    if (key.endsWith('/asset.zip')) {
                        stored.set(key, racingBytes);
                        const conflict = new Error('conditional conflict');
                        Object.assign(conflict, { $metadata: { httpStatusCode: 412 } });
                        throw conflict;
                    }
                    stored.set(key, await commandBodyBytes(command.input.Body));
                    return {};
                }
                if (command instanceof GetObjectCommand) {
                    const bytes = stored.get(key);
                    if (!bytes) {
                        throw new Error(`Missing object: ${key}`);
                    }
                    return { Body: objectBody(bytes) };
                }
                throw new Error(`Unexpected command: ${String(command)}`);
            }),
        };

        const result = publishReleaseMirror({
            artifactDirectory,
            releaseTag: 'v3.0.2',
            publishChannel: false,
            environment,
            client,
        });
        await expect(result).rejects.toThrow('Immutable mirror object mismatch');
        expect(puts[0]?.input.IfNoneMatch).toBe('*');
        expect(stored.get('evb-viewer/releases/v3.0.2/asset.zip')).toEqual(racingBytes);
    });

    it('refuses to move the stable channel backward', async () => {
        const artifactDirectory = await createTestTemporaryDirectory('evb-mirror-downgrade-');
        await writeFile(join(artifactDirectory, 'asset.zip'), 'release');
        const puts: PutObjectCommand[] = [];
        const stored = new Map<
            string,
            {
                bytes: Buffer;
                sha256: string;
            }
        >();
        const client = {
            send: vi.fn(async (command: unknown) => {
                if (command instanceof ListObjectsV2Command) {
                    return { Contents: [] };
                }
                if (command instanceof HeadObjectCommand) {
                    const object = stored.get(command.input.Key!);
                    return object
                        ? {
                              ContentLength: object.bytes.byteLength,
                              Metadata: { sha256: object.sha256 },
                          }
                        : { $metadata: { httpStatusCode: 404 } };
                }
                if (command instanceof PutObjectCommand) {
                    puts.push(command);
                    stored.set(command.input.Key!, {
                        bytes: await commandBodyBytes(command.input.Body),
                        sha256: command.input.Metadata!.sha256!,
                    });
                    return {};
                }
                if (command instanceof GetObjectCommand) {
                    const storedObject = stored.get(command.input.Key!);
                    if (storedObject) {
                        return { Body: objectBody(storedObject.bytes) };
                    }
                    return { Body: { transformToString: async () => JSON.stringify({ release: { tag: 'v3.0.0' } }) } };
                }
                throw new Error(`Unexpected command: ${String(command)}`);
            }),
        };

        await expect(
            publishReleaseMirror({
                artifactDirectory,
                releaseTag: 'v2.9.0',
                environment,
                client,
            }),
        ).rejects.toThrow('Refusing to move stable mirror backward');
        expect(puts.map((command) => command.input.Key)).not.toContain('evb-viewer/channels/stable.json');
    });

    it('uses the stable channel ETag and rejects a concurrent downgrade race', async () => {
        const artifactDirectory = await createTestTemporaryDirectory('evb-mirror-channel-race-');
        await writeFile(join(artifactDirectory, 'asset.zip'), 'release');
        const stored = new Map<string, Buffer>();
        let stableReadCount = 0;
        const client = {
            send: vi.fn(async (command: unknown) => {
                if (command instanceof ListObjectsV2Command) {
                    return { Contents: [] };
                }
                const key =
                    command instanceof HeadObjectCommand || command instanceof GetObjectCommand || command instanceof PutObjectCommand
                        ? command.input.Key!
                        : '';
                if (command instanceof HeadObjectCommand) {
                    const bytes = stored.get(key);
                    return bytes ? { ContentLength: bytes.byteLength } : { $metadata: { httpStatusCode: 404 } };
                }
                if (command instanceof GetObjectCommand) {
                    if (key === 'evb-viewer/channels/stable.json') {
                        stableReadCount += 1;
                        const tag = stableReadCount === 1 ? 'v1.9.0' : 'v2.1.0';
                        return {
                            Body: objectBody(Buffer.from(JSON.stringify({ release: { tag } }))),
                            ETag: stableReadCount === 1 ? '"old"' : '"new"',
                        };
                    }
                    const bytes = stored.get(key);
                    if (!bytes) {
                        throw new Error(`Missing object: ${key}`);
                    }
                    return { Body: objectBody(bytes) };
                }
                if (command instanceof PutObjectCommand) {
                    if (key === 'evb-viewer/channels/stable.json') {
                        expect(command.input.IfMatch).toBe('"old"');
                        const conflict = new Error('conditional conflict');
                        Object.assign(conflict, { $metadata: { httpStatusCode: 412 } });
                        throw conflict;
                    }
                    stored.set(key, await commandBodyBytes(command.input.Body));
                    return {};
                }
                throw new Error(`Unexpected command: ${String(command)}`);
            }),
        };

        await expect(
            publishReleaseMirror({
                artifactDirectory,
                releaseTag: 'v2.0.0',
                environment,
                client,
            }),
        ).rejects.toThrow('Refusing to move stable mirror backward from v2.1.0 to v2.0.0');
        expect(stableReadCount).toBe(2);
    });

    it('reconciles public, draft, and unresolved promotion outcomes without an unsafe rollback', async () => {
        async function createFixture() {
            const artifactDirectory = await createTestTemporaryDirectory('evb-mirror-transaction-');
            await writeFile(join(artifactDirectory, 'asset.zip'), 'release');
            const stored = new Map<string, Buffer>([
                ['evb-viewer/channels/stable.json', Buffer.from(JSON.stringify({ release: { tag: 'v1.0.0' } }))],
            ]);
            const etags = new Map<string, string>();
            let nextEtag = 1;
            for (const key of stored.keys()) {
                etags.set(key, `"etag-${nextEtag++}"`);
            }
            const client = {
                send: vi.fn(async (command: unknown) => {
                    const key =
                        command instanceof HeadObjectCommand ||
                        command instanceof GetObjectCommand ||
                        command instanceof PutObjectCommand ||
                        command instanceof DeleteObjectCommand
                            ? command.input.Key!
                            : '';
                    if (command instanceof HeadObjectCommand) {
                        const bytes = stored.get(key);
                        return bytes ? { ContentLength: bytes.byteLength } : { $metadata: { httpStatusCode: 404 } };
                    }
                    if (command instanceof GetObjectCommand) {
                        const bytes = stored.get(key);
                        if (!bytes) {
                            throw Object.assign(new Error('missing'), { $metadata: { httpStatusCode: 404 } });
                        }
                        return {
                            Body: objectBody(bytes),
                            ETag: etags.get(key),
                        };
                    }
                    if (command instanceof PutObjectCommand) {
                        const existing = etags.get(key);
                        if (command.input.IfNoneMatch === '*' && existing) {
                            throw Object.assign(new Error('conditional conflict'), { $metadata: { httpStatusCode: 412 } });
                        }
                        if (command.input.IfMatch && command.input.IfMatch !== existing) {
                            throw Object.assign(new Error('conditional conflict'), { $metadata: { httpStatusCode: 412 } });
                        }
                        const bytes = await commandBodyBytes(command.input.Body);
                        stored.set(key, bytes);
                        const etag = `"${createHash('md5').update(bytes).digest('hex')}"`;
                        etags.set(key, etag);
                        return { ETag: etag };
                    }
                    if (command instanceof DeleteObjectCommand) {
                        if (command.input.IfMatch && command.input.IfMatch !== etags.get(key)) {
                            throw Object.assign(new Error('conditional conflict'), { $metadata: { httpStatusCode: 412 } });
                        }
                        stored.delete(key);
                        etags.delete(key);
                        return {};
                    }
                    if (command instanceof ListObjectsV2Command) {
                        return { Contents: [] };
                    }
                    throw new Error(`Unexpected command: ${String(command)}`);
                }),
            };
            return {
                artifactDirectory,
                client,
                stored,
            };
        }

        const publicFixture = await createFixture();
        await publishReleaseMirror({
            artifactDirectory: publicFixture.artifactDirectory,
            environment,
            releaseTag: 'v2.0.0',
            durableTransaction: true,
            client: publicFixture.client,
        });
        await expect(
            reconcileReleasePromotion({
                environment,
                releaseTag: 'v2.0.0',
                githubState: {
                    tagName: 'v2.0.0',
                    isDraft: false,
                    assets: [{ name: 'SHA256SUMS' }],
                },
                client: publicFixture.client,
            }),
        ).resolves.toBe('public');
        expect(JSON.parse(publicFixture.stored.get('evb-viewer/channels/stable.json')!.toString()).release.tag).toBe('v2.0.0');

        const draftFixture = await createFixture();
        await publishReleaseMirror({
            artifactDirectory: draftFixture.artifactDirectory,
            environment,
            releaseTag: 'v2.0.0',
            durableTransaction: true,
            client: draftFixture.client,
        });
        await expect(
            reconcileReleasePromotion({
                environment,
                releaseTag: 'v2.0.0',
                githubState: {
                    tagName: 'v2.0.0',
                    isDraft: true,
                    assets: [{ name: 'SHA256SUMS' }],
                },
                client: draftFixture.client,
            }),
        ).resolves.toBe('draft-restored');
        expect(JSON.parse(draftFixture.stored.get('evb-viewer/channels/stable.json')!.toString()).release.tag).toBe('v1.0.0');

        const unresolvedFixture = await createFixture();
        await publishReleaseMirror({
            artifactDirectory: unresolvedFixture.artifactDirectory,
            environment,
            releaseTag: 'v2.0.0',
            durableTransaction: true,
            client: unresolvedFixture.client,
        });
        await expect(
            reconcileReleasePromotion({
                environment,
                releaseTag: 'v2.0.0',
                githubState: {
                    tagName: 'v2.0.0',
                    isDraft: true,
                    assets: [],
                },
                client: unresolvedFixture.client,
            }),
        ).resolves.toBe('unresolved');
        expect(JSON.parse(unresolvedFixture.stored.get('evb-viewer/channels/stable.json')!.toString()).release.tag).toBe('v2.0.0');
    });

    it('excludes the internal Store shared-build tarball from the public mirror', async () => {
        expect(MIRROR_EXCLUDED_ASSETS.has(RELEASE_SHARED_ARCHIVE)).toBe(true);
        const artifactDirectory = await createTestTemporaryDirectory('evb-mirror-exclude-tar-');
        await writeFile(join(artifactDirectory, 'asset.zip'), 'payload');
        await writeFile(join(artifactDirectory, RELEASE_SHARED_ARCHIVE), 'store-only-shared-build');
        const stored = new Map<string, Buffer>();
        const puts: string[] = [];
        const client = {
            send: vi.fn(async (command: unknown) => {
                if (command instanceof ListObjectsV2Command) {
                    return { Contents: [] };
                }
                if (command instanceof HeadObjectCommand) {
                    const bytes = stored.get(command.input.Key!);
                    return bytes ? { ContentLength: bytes.byteLength } : { $metadata: { httpStatusCode: 404 } };
                }
                if (command instanceof GetObjectCommand) {
                    const bytes = stored.get(command.input.Key!);
                    if (!bytes) {
                        throw Object.assign(new Error('missing'), { $metadata: { httpStatusCode: 404 } });
                    }
                    return { Body: objectBody(bytes) };
                }
                if (command instanceof PutObjectCommand) {
                    puts.push(command.input.Key!);
                    stored.set(command.input.Key!, await commandBodyBytes(command.input.Body));
                    return {};
                }
                throw new Error(`Unexpected command: ${String(command)}`);
            }),
        };

        const result = await publishReleaseMirror({
            artifactDirectory,
            releaseTag: 'v2.2.0',
            publishChannel: false,
            environment,
            client,
        });

        expect(result.assets.map((asset) => asset.name)).toEqual(['asset.zip']);
        expect(puts).toEqual(['evb-viewer/releases/v2.2.0/asset.zip', 'evb-viewer/releases/v2.2.0/manifest.json']);
        expect(stored.has(`evb-viewer/releases/v2.2.0/${RELEASE_SHARED_ARCHIVE}`)).toBe(false);
    });

    it('keeps manifest asset order deterministic when concurrent uploads finish out of order', async () => {
        const artifactDirectory = await createTestTemporaryDirectory('evb-mirror-concurrent-order-');
        await writeFile(join(artifactDirectory, 'a-slow.zip'), 'slow-file');
        await writeFile(join(artifactDirectory, 'b-mid.zip'), 'mid-file');
        await writeFile(join(artifactDirectory, 'c-fast.zip'), 'fast-file');
        const stored = new Map<string, Buffer>();
        const putKeys: string[] = [];
        let activeUploads = 0;
        let maxActiveUploads = 0;
        const delays: Record<string, number> = {
            'a-slow.zip': 40,
            'b-mid.zip': 20,
            'c-fast.zip': 0,
        };
        const client = {
            send: vi.fn(async (command: unknown) => {
                if (command instanceof ListObjectsV2Command) {
                    return { Contents: [] };
                }
                if (command instanceof HeadObjectCommand) {
                    const bytes = stored.get(command.input.Key!);
                    return bytes ? { ContentLength: bytes.byteLength } : { $metadata: { httpStatusCode: 404 } };
                }
                if (command instanceof GetObjectCommand) {
                    const bytes = stored.get(command.input.Key!);
                    if (!bytes) {
                        throw Object.assign(new Error('missing'), { $metadata: { httpStatusCode: 404 } });
                    }
                    return { Body: objectBody(bytes) };
                }
                if (command instanceof PutObjectCommand) {
                    const key = command.input.Key!;
                    const fileName = key.split('/').at(-1) ?? '';
                    const waitMs = delays[fileName];
                    if (waitMs !== undefined) {
                        activeUploads += 1;
                        maxActiveUploads = Math.max(maxActiveUploads, activeUploads);
                        if (waitMs > 0) {
                            await new Promise((resolvePromise) => setTimeout(resolvePromise, waitMs));
                        }
                        activeUploads -= 1;
                    }
                    putKeys.push(key);
                    stored.set(key, await commandBodyBytes(command.input.Body));
                    return {};
                }
                throw new Error(`Unexpected command: ${String(command)}`);
            }),
        };

        const result = await publishReleaseMirror({
            artifactDirectory,
            releaseTag: 'v2.3.0',
            publishChannel: false,
            environment,
            client,
            fileConcurrency: 3,
        });

        expect(maxActiveUploads).toBeGreaterThan(1);
        expect(result.assets.map((asset) => asset.name)).toEqual(['a-slow.zip', 'b-mid.zip', 'c-fast.zip']);
        expect(JSON.parse(result.manifest).assets.map((asset: { name: string }) => asset.name)).toEqual([
            'a-slow.zip',
            'b-mid.zip',
            'c-fast.zip',
        ]);
        expect(putKeys.at(-1)).toBe('evb-viewer/releases/v2.3.0/manifest.json');
    });

    it('stops admitting new files and drains active uploads when a concurrent upload fails', async () => {
        const artifactDirectory = await createTestTemporaryDirectory('evb-mirror-concurrent-fail-');
        await writeFile(join(artifactDirectory, '1-fail.zip'), 'fail-largest-1');
        await writeFile(join(artifactDirectory, '2-active.zip'), 'active-next');
        await writeFile(join(artifactDirectory, '3-unstarted.zip'), 'wait');
        const stored = new Map<string, Buffer>();
        const startedKeys: string[] = [];
        let activeDrained = false;
        const client = {
            send: vi.fn(async (command: unknown) => {
                if (command instanceof ListObjectsV2Command) {
                    return { Contents: [] };
                }
                if (command instanceof HeadObjectCommand) {
                    const bytes = stored.get(command.input.Key!);
                    return bytes ? { ContentLength: bytes.byteLength } : { $metadata: { httpStatusCode: 404 } };
                }
                if (command instanceof GetObjectCommand) {
                    const bytes = stored.get(command.input.Key!);
                    if (!bytes) {
                        throw Object.assign(new Error('missing'), { $metadata: { httpStatusCode: 404 } });
                    }
                    return { Body: objectBody(bytes) };
                }
                if (command instanceof PutObjectCommand) {
                    const key = command.input.Key!;
                    startedKeys.push(key);
                    if (key.endsWith('/1-fail.zip')) {
                        throw Object.assign(new Error('AccessDenied'), { $metadata: { httpStatusCode: 403 } });
                    }
                    if (key.endsWith('/2-active.zip')) {
                        await new Promise((resolvePromise) => setTimeout(resolvePromise, 30));
                        activeDrained = true;
                    }
                    stored.set(key, await commandBodyBytes(command.input.Body));
                    return {};
                }
                throw new Error(`Unexpected command: ${String(command)}`);
            }),
        };

        await expect(
            publishReleaseMirror({
                artifactDirectory,
                releaseTag: 'v2.4.0',
                publishChannel: false,
                environment,
                client,
                fileConcurrency: 2,
                uploadRetryDelayMs: 0,
            }),
        ).rejects.toThrow('AccessDenied');

        expect(activeDrained).toBe(true);
        expect(startedKeys).not.toContain('evb-viewer/releases/v2.4.0/3-unstarted.zip');
        expect(startedKeys).not.toContain('evb-viewer/releases/v2.4.0/manifest.json');
    });

    it('verifies large single-part and multipart binaries via ContentMD5, ETag, and HeadObject without GetObject read-back', async () => {
        expect(LARGE_ASSET_READ_BACK_THRESHOLD_BYTES).toBe(1024 * 1024);
        const artifactDirectory = await createTestTemporaryDirectory('evb-mirror-large-head-verify-');
        const largeMultipart = Buffer.alloc(1024 * 1024 + 37, 0xab);
        const largeSinglePart = Buffer.alloc(1024 * 1024 + 5, 0xcd);
        const smallControl = Buffer.from('version: 1.0.0\n');
        await writeFile(join(artifactDirectory, 'big-multi.dmg'), largeMultipart);
        await writeFile(join(artifactDirectory, 'big-single.exe'), largeSinglePart);
        await writeFile(join(artifactDirectory, 'latest-mac.yml'), smallControl);

        const fixture = createMultipartFixture();
        await publishReleaseMirror({
            artifactDirectory,
            client: fixture.client,
            drill: true,
            environment: {
                ...environment,
                MIRROR_CHANNEL_KEY: 'evb-viewer/drill/123/channels/stable.json',
                MIRROR_RELEASE_PREFIX: 'evb-viewer/drill/123/releases/',
            },
            partBytes: 512 * 1024,
            publishChannel: false,
            readBackThresholdBytes: 1024 * 1024,
            releaseTag: 'v0.0.0-drill.123',
            uploadRetryDelayMs: 0,
        });

        const getKeys = fixture.commands
            .filter((command): command is GetObjectCommand => command instanceof GetObjectCommand)
            .map((command) => command.input.Key);
        const headKeys = fixture.commands
            .filter((command): command is HeadObjectCommand => command instanceof HeadObjectCommand)
            .map((command) => command.input.Key);

        // Large binaries verify via HeadObject (ContentLength + ETag + Metadata.sha256) with zero GetObject read-back.
        expect(getKeys).not.toContain('evb-viewer/drill/123/releases/v0.0.0-drill.123/big-multi.dmg');
        expect(getKeys).not.toContain('evb-viewer/drill/123/releases/v0.0.0-drill.123/big-single.exe');
        expect(headKeys).toContain('evb-viewer/drill/123/releases/v0.0.0-drill.123/big-multi.dmg');
        expect(headKeys).toContain('evb-viewer/drill/123/releases/v0.0.0-drill.123/big-single.exe');
        // Small control-plane files (< 1 MiB) keep full GetObject byte read-back.
        expect(getKeys).toContain('evb-viewer/drill/123/releases/v0.0.0-drill.123/latest-mac.yml');
        expect(getKeys).toContain('evb-viewer/drill/123/releases/v0.0.0-drill.123/manifest.json');
    });

    it('rejects a corrupted multipart part ETag immediately before completion', async () => {
        const artifactDirectory = await createTestTemporaryDirectory('evb-mirror-bad-part-etag-');
        await writeFile(join(artifactDirectory, 'asset.zip'), Buffer.alloc(32, 0x33));
        const abortedUploads: string[] = [];
        const client = {
            send: vi.fn(async (command: unknown) => {
                if (command instanceof ListObjectsV2Command) {
                    return { Contents: [] };
                }
                if (command instanceof CreateMultipartUploadCommand) {
                    return { UploadId: 'u-bad' };
                }
                if (command instanceof UploadPartCommand) {
                    return { ETag: '"00000000000000000000000000000000"' };
                }
                if (command instanceof AbortMultipartUploadCommand) {
                    abortedUploads.push(command.input.UploadId);
                    return {};
                }
                throw new Error(`Unexpected command: ${String(command)}`);
            }),
        };

        await expect(
            publishReleaseMirror({
                artifactDirectory,
                client,
                environment,
                partBytes: 16,
                publishChannel: false,
                releaseTag: 'v2.5.0',
                uploadRetryDelayMs: 0,
            }),
        ).rejects.toThrow('mismatched ETag for part');
        expect(abortedUploads).toEqual(['u-bad']);
    });

    it('dispatches uploads in LPT size-descending order with default concurrency 6 while keeping sorted manifest order', async () => {
        expect(FILE_UPLOAD_CONCURRENCY).toBe(6);
        const artifactDirectory = await createTestTemporaryDirectory('evb-mirror-lpt-');
        await writeFile(join(artifactDirectory, 'a-tiny.yml'), 'a');
        await writeFile(join(artifactDirectory, 'b-medium.deb'), 'b'.repeat(50));
        await writeFile(join(artifactDirectory, 'z-largest.zip'), 'z'.repeat(200));
        const putOrder: string[] = [];
        const stored = new Map<string, Buffer>();
        const client = {
            send: vi.fn(async (command: unknown) => {
                if (command instanceof ListObjectsV2Command) {
                    return { Contents: [] };
                }
                if (command instanceof PutObjectCommand) {
                    const key = command.input.Key!;
                    putOrder.push(key.split('/').at(-1)!);
                    stored.set(key, await commandBodyBytes(command.input.Body));
                    return {};
                }
                if (command instanceof GetObjectCommand) {
                    return { Body: objectBody(stored.get(command.input.Key!)!) };
                }
                throw new Error(`Unexpected command: ${String(command)}`);
            }),
        };

        const result = await publishReleaseMirror({
            artifactDirectory,
            client,
            environment,
            fileConcurrency: 1,
            publishChannel: false,
            releaseTag: 'v2.6.0',
        });

        expect(putOrder).toEqual(['z-largest.zip', 'b-medium.deb', 'a-tiny.yml', 'manifest.json']);
        expect(result.assets.map((asset) => asset.name)).toEqual(['a-tiny.yml', 'b-medium.deb', 'z-largest.zip']);
    });

    it('aborts stalled small-object read-back streams via explicit idle timeout and retries', async () => {
        const stalledBody = {
            [Symbol.asyncIterator]() {
                let sentFirst = false;
                return {
                    async next() {
                        if (!sentFirst) {
                            sentFirst = true;
                            return { done: false, value: Buffer.from('chunk') };
                        }
                        return new Promise<IteratorResult<Buffer>>(() => {});
                    },
                    async return() {
                        return { done: true, value: undefined };
                    },
                };
            },
        };
        await expect(hashObjectBody(stalledBody, { idleTimeoutMs: 30, totalTimeoutMs: 5_000 })).rejects.toMatchObject({
            name: 'TimeoutError',
            message: expect.stringContaining('stalled for 30ms'),
        });

        const artifactDirectory = await createTestTemporaryDirectory('evb-mirror-readback-retry-');
        await writeFile(join(artifactDirectory, 'latest.yml'), 'version: 2.7.0\n');
        const stored = new Map<string, Buffer>();
        let getAttempts = 0;
        const warnSpy = vi.spyOn(console, 'warn').mockImplementation(() => {});
        try {
            const client = {
                send: vi.fn(async (command: unknown) => {
                    if (command instanceof ListObjectsV2Command) {
                        return { Contents: [] };
                    }
                    if (command instanceof PutObjectCommand) {
                        stored.set(command.input.Key!, await commandBodyBytes(command.input.Body));
                        return {};
                    }
                    if (command instanceof GetObjectCommand) {
                        if (command.input.Key!.endsWith('/latest.yml')) {
                            getAttempts += 1;
                            if (getAttempts === 1) {
                                return { Body: stalledBody };
                            }
                        }
                        return { Body: objectBody(stored.get(command.input.Key!)!) };
                    }
                    throw new Error(`Unexpected command: ${String(command)}`);
                }),
            };

            await publishReleaseMirror({
                artifactDirectory,
                bodyReadTimeouts: { idleTimeoutMs: 25, totalTimeoutMs: 5_000 },
                client,
                environment,
                publishChannel: false,
                releaseTag: 'v2.7.0',
                uploadRetryDelayMs: 0,
            });
            expect(getAttempts).toBe(2);
        } finally {
            warnSpy.mockRestore();
        }
    });

    it('supports staging followed by --activate-only with durable transaction without re-uploading assets', async () => {
        const artifactDirectory = await createTestTemporaryDirectory('evb-mirror-activate-only-');
        await writeFile(join(artifactDirectory, 'installer.zip'), 'staged-installer-bytes');
        const stored = new Map<string, { bytes: Buffer; etag: string }>([
            [
                'evb-viewer/channels/stable.json',
                { bytes: Buffer.from(JSON.stringify({ release: { tag: 'v1.0.0' } })), etag: '"prev-channel"' },
            ],
        ]);
        const puts: string[] = [];
        const client = {
            send: vi.fn(async (command: unknown) => {
                if (command instanceof ListObjectsV2Command) {
                    const prefix = command.input.Prefix ?? '';
                    return {
                        Contents: [...stored.entries()]
                            .filter(([key]) => key.startsWith(prefix))
                            .map(([Key, entry]) => ({ Key, Size: entry.bytes.byteLength, ETag: entry.etag })),
                    };
                }
                if (command instanceof PutObjectCommand) {
                    const key = command.input.Key!;
                    puts.push(key);
                    const bytes = await commandBodyBytes(command.input.Body);
                    const etag = `"${createHash('md5').update(bytes).digest('hex')}"`;
                    stored.set(key, { bytes, etag });
                    return { ETag: etag };
                }
                if (command instanceof HeadObjectCommand) {
                    const entry = stored.get(command.input.Key!);
                    if (!entry) {
                        throw Object.assign(new Error('missing'), { $metadata: { httpStatusCode: 404 } });
                    }
                    return {
                        ContentLength: entry.bytes.byteLength,
                        ETag: entry.etag,
                        Metadata: { sha256: createHash('sha256').update(entry.bytes).digest('hex') },
                    };
                }
                if (command instanceof GetObjectCommand) {
                    const entry = stored.get(command.input.Key!);
                    if (!entry) {
                        throw Object.assign(new Error('missing'), { $metadata: { httpStatusCode: 404 } });
                    }
                    return { Body: objectBody(entry.bytes), ETag: entry.etag };
                }
                if (command instanceof DeleteObjectsCommand) {
                    return {};
                }
                throw new Error(`Unexpected command: ${String(command)}`);
            }),
        };

        // Step 1: --stage uploads immutable assets + manifest without touching stable.json.
        const staged = await publishReleaseMirror({
            artifactDirectory,
            client,
            environment,
            publishChannel: false,
            releaseTag: 'v2.8.0',
        });
        expect(puts).toEqual(['evb-viewer/releases/v2.8.0/installer.zip', 'evb-viewer/releases/v2.8.0/manifest.json']);
        expect(JSON.parse(stored.get('evb-viewer/channels/stable.json')!.bytes.toString()).release.tag).toBe('v1.0.0');

        // Step 2: --activate-only publishes transaction + stable.json without re-uploading installer or manifest.
        puts.length = 0;
        const activated = await publishReleaseMirror({
            activateOnly: true,
            artifactDirectory,
            client,
            durableTransaction: true,
            environment,
            releaseTag: 'v2.8.0',
        });
        expect(activated.assets).toEqual(staged.assets);
        expect(puts).toEqual([
            'evb-viewer/transactions/v2.8.0.json',
            'evb-viewer/channels/stable.json',
            'evb-viewer/transactions/v2.8.0.json',
        ]);
        expect(JSON.parse(stored.get('evb-viewer/channels/stable.json')!.bytes.toString()).release.tag).toBe('v2.8.0');

        // Rejects combining --stage and --activate-only.
        await expect(
            publishReleaseMirror({
                activateOnly: true,
                artifactDirectory,
                client,
                environment,
                publishChannel: false,
                releaseTag: 'v2.8.0',
            }),
        ).rejects.toThrow('Cannot combine --stage and --activate-only');
    });
});
