import {createHash} from 'node:crypto';
import {mkdir, writeFile} from 'node:fs/promises';
import {join} from 'node:path';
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
} from '@aws-sdk/client-s3';
import {afterEach, describe, expect, it, vi} from 'vitest';
import {
    cleanupMirrorPrefix,
    MIRROR_EXCLUDED_ASSETS,
    publishReleaseMirror,
    reconcileReleasePromotion,
    requireEnvironment,
    resolveMirrorPaths,
} from '@scripts/release/publish-release-mirror.mjs';
import {RELEASE_SHARED_ARCHIVE} from '@scripts/wasm-transfer.mjs';
import {createTestTemporaryDirectory} from '@tests/helpers/removeTemporaryDirectory';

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
                {drill: true},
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
                {drill: true},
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
                const key =
                    command instanceof HeadObjectCommand || command instanceof GetObjectCommand || command instanceof PutObjectCommand
                        ? command.input.Key!
                        : '';
                if (command instanceof HeadObjectCommand) {
                    const bytes = stored.get(key);
                    return bytes ? {ContentLength: bytes.byteLength} : {$metadata: {httpStatusCode: 404}};
                }
                if (command instanceof GetObjectCommand) {
                    const bytes = stored.get(key);
                    if (!bytes) {
                        const missing = new Error('missing');
                        Object.assign(missing, {$metadata: {httpStatusCode: 404}});
                        throw missing;
                    }
                    return {Body: objectBody(bytes)};
                }
                if (command instanceof PutObjectCommand) {
                    puts.push(command);
                    const bytes = await commandBodyBytes(command.input.Body);
                    stored.set(key, bytes);
                    return {};
                }
                if (command instanceof ListObjectsV2Command) {
                    return {Contents: []};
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
        ).resolves.toMatchObject({assets: [{name: 'asset.zip'}]});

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
                    return bytes ? {ContentLength: bytes.byteLength} : {$metadata: {httpStatusCode: 404}};
                }
                if (command instanceof GetObjectCommand) {
                    const bytes = stored.get(command.input.Key!);
                    if (!bytes) {
                        throw Object.assign(new Error('missing'), {$metadata: {httpStatusCode: 404}});
                    }
                    return {Body: objectBody(bytes)};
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
                    return {Contents: []};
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
        const {publish, putBodies} = createRetryFixture(() => Object.assign(new Error('AccessDenied'), {$metadata: {httpStatusCode: 403}}));

        await expect(publish()).rejects.toThrow('AccessDenied');

        expect(putBodies).toHaveLength(1);
    });

    function createMultipartFixture() {
        const stored = new Map<string, Buffer>();
        const openUploads = new Map<
            string,
            {
                key: string;
                parts: Map<number, Buffer>;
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
                    const bytes = stored.get(command.input.Key!);
                    return bytes ? {ContentLength: bytes.byteLength} : {$metadata: {httpStatusCode: 404}};
                }
                if (command instanceof GetObjectCommand) {
                    const bytes = stored.get(command.input.Key!);
                    if (!bytes) {
                        throw Object.assign(new Error('missing'), {$metadata: {httpStatusCode: 404}});
                    }
                    return {Body: objectBody(bytes)};
                }
                if (command instanceof PutObjectCommand) {
                    stored.set(command.input.Key!, await commandBodyBytes(command.input.Body));
                    return {};
                }
                if (command instanceof CreateMultipartUploadCommand) {
                    createdUploads += 1;
                    const uploadId = `upload-${createdUploads}`;
                    openUploads.set(uploadId, {
                        key: command.input.Key!,
                        parts: new Map(),
                    });
                    return {UploadId: uploadId};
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
                    upload.parts.set(command.input.PartNumber!, bytes);
                    return {ETag: `"${command.input.UploadId}-${command.input.PartNumber}"`};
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
                    const assembled = listed.map((part, index) => {
                        if (part.PartNumber !== index + 1 || part.ETag !== `"${command.input.UploadId}-${index + 1}"`) {
                            throw new Error(`Completion part ${index + 1} is out of order or mislabelled`);
                        }
                        return upload.parts.get(index + 1) ?? Buffer.alloc(0);
                    });
                    stored.set(upload.key, Buffer.concat(assembled));
                    openUploads.delete(command.input.UploadId!);
                    return {};
                }
                if (command instanceof AbortMultipartUploadCommand) {
                    openUploads.delete(command.input.UploadId!);
                    return {};
                }
                if (command instanceof ListObjectsV2Command) {
                    return {Contents: []};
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
            publish: async (artifact: Buffer, partBytes: number) => {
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
                });
            },
        };
    }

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
            Metadata: {sha256: createHash('sha256').update(artifact).digest('hex')},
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
        expect(fixture.stored.get(multipartAssetKey)?.equals(artifact)).toBe(true);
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
                    return {Contents: [{Key: 'evb-viewer/drill/123/releases/asset'}, {Key: 'evb-viewer/drill/123/channels/stable.json'}]};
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
                environment,
                prefix: 'evb-viewer/drill/123/',
                client,
            }),
        ).resolves.toMatchObject({deletedKeys: ['evb-viewer/drill/123/releases/asset', 'evb-viewer/drill/123/channels/stable.json']});
        expect(deletions[0]?.input.Delete?.Objects).toEqual([
            {Key: 'evb-viewer/drill/123/releases/asset'},
            {Key: 'evb-viewer/drill/123/channels/stable.json'},
        ]);
        await expect(
            cleanupMirrorPrefix({
                environment,
                prefix: 'evb-viewer/releases/',
                client,
            }),
        ).rejects.toThrow('non-drill mirror prefix');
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
                        Metadata: {sha256: object?.sha256},
                    };
                }
                if (command instanceof ListObjectsV2Command) {
                    listPage += 1;
                    return listPage === 1
                        ? {
                              Contents: ['v1.0.0', 'v1.1.0', 'v1.2.0'].map((tag) => ({Key: `evb-viewer/releases/${tag}/asset`})),
                              NextContinuationToken: 'page-2',
                          }
                        : {
                              Contents: [
                                  {Key: 'evb-viewer/releases/v1.3.0/asset'},
                                  {Key: 'evb-viewer/releases/v2.0.0/asset'},
                                  {Key: 'evb-viewer/releases/not-a-version/asset'},
                              ],
                          };
                }
                if (command instanceof GetObjectCommand) {
                    const object = stored.get(command.input.Key!);
                    if (object) {
                        return {Body: objectBody(object.bytes)};
                    }
                    const missing = new Error('missing');
                    Object.assign(missing, {$metadata: {httpStatusCode: 404}});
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
        expect(deletions[0]?.input.Delete?.Objects).toEqual([{Key: 'evb-viewer/releases/v1.0.0/asset'}]);
        expect(client.send).toHaveBeenCalledTimes(16);
    });

    it('stages immutable release objects without publishing the stable channel', async () => {
        const artifactDirectory = await createTestTemporaryDirectory('evb-mirror-stage-');
        await writeFile(join(artifactDirectory, 'asset.zip'), 'staged');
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
                        return {$metadata: {httpStatusCode: 404}};
                    }
                    return {
                        ContentLength: object.bytes.byteLength,
                        Metadata: {sha256: object.sha256},
                    };
                }
                if (command instanceof GetObjectCommand) {
                    const object = stored.get(command.input.Key!);
                    if (!object) {
                        throw new Error('Unexpected missing staged object');
                    }
                    return {Body: objectBody(object.bytes)};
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
        expect(client.send).not.toHaveBeenCalledWith(expect.any(ListObjectsV2Command));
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
                              Metadata: {sha256: object.sha256},
                          }
                        : {$metadata: {httpStatusCode: 404}};
                }
                if (command instanceof GetObjectCommand) {
                    const object = stored.get(command.input.Key!);
                    if (!object) {
                        throw new Error('Unexpected missing repair object');
                    }
                    return {Body: objectBody(object.bytes)};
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
        await writeFile(join(artifactDirectory, 'core.zip'), 'core');
        await writeFile(join(artifactDirectory, 'EVB-Viewer-2.1.0-x64-setup.exe'), 'installer');
        await writeFile(join(artifactDirectory, 'SHA256SUMS'), 'checksums');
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
                        throw Object.assign(new Error('AccessDenied'), {$metadata: {httpStatusCode: 403}});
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
                              Metadata: {sha256: object.sha256},
                          }
                        : {$metadata: {httpStatusCode: 404}};
                }
                if (command instanceof GetObjectCommand) {
                    const object = stored.get(command.input.Key!);
                    if (!object) {
                        throw new Error('Unexpected missing repair object');
                    }
                    return {Body: objectBody(object.bytes)};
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
        expect(stored.get('evb-viewer/releases/v2.1.0/core.zip')?.bytes.toString()).toBe('core');
        expect(stored.get('evb-viewer/releases/v2.1.0/EVB-Viewer-2.1.0-x64-setup.exe')?.bytes.toString()).toBe('installer');
    });

    it('rejects invalid input, missing credentials, empty folders, and verification mismatches', async () => {
        await expect(
            publishReleaseMirror({
                artifactDirectory: '',
                releaseTag: '',
                environment,
                client: {send: vi.fn()},
            }),
        ).rejects.toThrow('Usage:');
        await expect(
            publishReleaseMirror({
                artifactDirectory: '/tmp',
                releaseTag: 'latest',
                environment,
                client: {send: vi.fn()},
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
                client: {send: vi.fn()},
            }),
        ).rejects.toThrow('No release artifacts');

        const directoryOnly = await createTestTemporaryDirectory('evb-mirror-directory-');
        await mkdir(join(directoryOnly, 'nested'));
        await expect(
            publishReleaseMirror({
                artifactDirectory: directoryOnly,
                releaseTag: 'v1.0.0',
                environment,
                client: {send: vi.fn()},
            }),
        ).rejects.toThrow('No regular release artifact files');

        const artifactDirectory = await createTestTemporaryDirectory('evb-mirror-invalid-');
        await writeFile(join(artifactDirectory, 'asset.zip'), 'zip');
        const client = {
            send: vi.fn(async (command: unknown) => {
                if (command instanceof HeadObjectCommand) {
                    return {
                        ContentLength: 999,
                        Metadata: {sha256: 'wrong'},
                    };
                }
                if (command instanceof GetObjectCommand) {
                    return {Body: objectBody(Buffer.from('wrong'))};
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
                if (command instanceof HeadObjectCommand) {
                    return {
                        ContentLength: artifact.byteLength,
                        Metadata: {sha256},
                    };
                }
                if (command instanceof GetObjectCommand) {
                    return {Body: objectBody(Buffer.from('tampered bytes'))};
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
                const key =
                    command instanceof HeadObjectCommand || command instanceof GetObjectCommand || command instanceof PutObjectCommand
                        ? command.input.Key!
                        : '';
                if (command instanceof HeadObjectCommand) {
                    const bytes = stored.get(key);
                    return bytes ? {ContentLength: bytes.byteLength} : {$metadata: {httpStatusCode: 404}};
                }
                if (command instanceof PutObjectCommand) {
                    puts.push(command);
                    expect(command.input.IfNoneMatch).toBe('*');
                    if (key.endsWith('/asset.zip')) {
                        stored.set(key, racingBytes);
                        const conflict = new Error('conditional conflict');
                        Object.assign(conflict, {$metadata: {httpStatusCode: 412}});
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
                    return {Body: objectBody(bytes)};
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
                if (command instanceof HeadObjectCommand) {
                    const object = stored.get(command.input.Key!);
                    return object
                        ? {
                              ContentLength: object.bytes.byteLength,
                              Metadata: {sha256: object.sha256},
                          }
                        : {$metadata: {httpStatusCode: 404}};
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
                        return {Body: objectBody(storedObject.bytes)};
                    }
                    return {Body: {transformToString: async () => JSON.stringify({release: {tag: 'v3.0.0'}})}};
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
                const key =
                    command instanceof HeadObjectCommand || command instanceof GetObjectCommand || command instanceof PutObjectCommand
                        ? command.input.Key!
                        : '';
                if (command instanceof HeadObjectCommand) {
                    const bytes = stored.get(key);
                    return bytes ? {ContentLength: bytes.byteLength} : {$metadata: {httpStatusCode: 404}};
                }
                if (command instanceof GetObjectCommand) {
                    if (key === 'evb-viewer/channels/stable.json') {
                        stableReadCount += 1;
                        const tag = stableReadCount === 1 ? 'v1.9.0' : 'v2.1.0';
                        return {
                            Body: objectBody(Buffer.from(JSON.stringify({release: {tag}}))),
                            ETag: stableReadCount === 1 ? '"old"' : '"new"',
                        };
                    }
                    const bytes = stored.get(key);
                    if (!bytes) {
                        throw new Error(`Missing object: ${key}`);
                    }
                    return {Body: objectBody(bytes)};
                }
                if (command instanceof PutObjectCommand) {
                    if (key === 'evb-viewer/channels/stable.json') {
                        expect(command.input.IfMatch).toBe('"old"');
                        const conflict = new Error('conditional conflict');
                        Object.assign(conflict, {$metadata: {httpStatusCode: 412}});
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
                ['evb-viewer/channels/stable.json', Buffer.from(JSON.stringify({release: {tag: 'v1.0.0'}}))],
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
                        return bytes ? {ContentLength: bytes.byteLength} : {$metadata: {httpStatusCode: 404}};
                    }
                    if (command instanceof GetObjectCommand) {
                        const bytes = stored.get(key);
                        if (!bytes) {
                            throw Object.assign(new Error('missing'), {$metadata: {httpStatusCode: 404}});
                        }
                        return {
                            Body: objectBody(bytes),
                            ETag: etags.get(key),
                        };
                    }
                    if (command instanceof PutObjectCommand) {
                        const existing = etags.get(key);
                        if (command.input.IfNoneMatch === '*' && existing) {
                            throw Object.assign(new Error('conditional conflict'), {$metadata: {httpStatusCode: 412}});
                        }
                        if (command.input.IfMatch && command.input.IfMatch !== existing) {
                            throw Object.assign(new Error('conditional conflict'), {$metadata: {httpStatusCode: 412}});
                        }
                        stored.set(key, await commandBodyBytes(command.input.Body));
                        const etag = `"etag-${nextEtag++}"`;
                        etags.set(key, etag);
                        return {ETag: etag};
                    }
                    if (command instanceof DeleteObjectCommand) {
                        if (command.input.IfMatch && command.input.IfMatch !== etags.get(key)) {
                            throw Object.assign(new Error('conditional conflict'), {$metadata: {httpStatusCode: 412}});
                        }
                        stored.delete(key);
                        etags.delete(key);
                        return {};
                    }
                    if (command instanceof ListObjectsV2Command) {
                        return {Contents: []};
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
                    assets: [{name: 'SHA256SUMS'}],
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
                    assets: [{name: 'SHA256SUMS'}],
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
                if (command instanceof HeadObjectCommand) {
                    const bytes = stored.get(command.input.Key!);
                    return bytes ? {ContentLength: bytes.byteLength} : {$metadata: {httpStatusCode: 404}};
                }
                if (command instanceof GetObjectCommand) {
                    const bytes = stored.get(command.input.Key!);
                    if (!bytes) {
                        throw Object.assign(new Error('missing'), {$metadata: {httpStatusCode: 404}});
                    }
                    return {Body: objectBody(bytes)};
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
                if (command instanceof HeadObjectCommand) {
                    const bytes = stored.get(command.input.Key!);
                    return bytes ? {ContentLength: bytes.byteLength} : {$metadata: {httpStatusCode: 404}};
                }
                if (command instanceof GetObjectCommand) {
                    const bytes = stored.get(command.input.Key!);
                    if (!bytes) {
                        throw Object.assign(new Error('missing'), {$metadata: {httpStatusCode: 404}});
                    }
                    return {Body: objectBody(bytes)};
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
        expect(JSON.parse(result.manifest).assets.map((asset: {name: string}) => asset.name)).toEqual([
            'a-slow.zip',
            'b-mid.zip',
            'c-fast.zip',
        ]);
        expect(putKeys.at(-1)).toBe('evb-viewer/releases/v2.3.0/manifest.json');
    });

    it('stops admitting new files and drains active uploads when a concurrent upload fails', async () => {
        const artifactDirectory = await createTestTemporaryDirectory('evb-mirror-concurrent-fail-');
        await writeFile(join(artifactDirectory, '1-fail.zip'), 'fail');
        await writeFile(join(artifactDirectory, '2-active.zip'), 'active');
        await writeFile(join(artifactDirectory, '3-unstarted.zip'), 'unstarted');
        const stored = new Map<string, Buffer>();
        const startedKeys: string[] = [];
        let activeDrained = false;
        const client = {
            send: vi.fn(async (command: unknown) => {
                if (command instanceof HeadObjectCommand) {
                    const bytes = stored.get(command.input.Key!);
                    return bytes ? {ContentLength: bytes.byteLength} : {$metadata: {httpStatusCode: 404}};
                }
                if (command instanceof GetObjectCommand) {
                    const bytes = stored.get(command.input.Key!);
                    if (!bytes) {
                        throw Object.assign(new Error('missing'), {$metadata: {httpStatusCode: 404}});
                    }
                    return {Body: objectBody(bytes)};
                }
                if (command instanceof PutObjectCommand) {
                    const key = command.input.Key!;
                    startedKeys.push(key);
                    if (key.endsWith('/1-fail.zip')) {
                        throw Object.assign(new Error('AccessDenied'), {$metadata: {httpStatusCode: 403}});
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
});
