import { createHash } from 'node:crypto';
import { writeFile } from 'node:fs/promises';
import { join } from 'node:path';
import { afterEach, describe, expect, it, vi } from 'vitest';
import {
    DeleteObjectsCommand,
    GetObjectCommand,
    HeadObjectCommand,
    ListObjectsV2Command,
    PutObjectCommand,
} from '@scripts/release/s3-sigv4-client.mjs';
import { publishReleaseMirror } from '@scripts/release/publish-release-mirror.mjs';
import { createTestTemporaryDirectory } from '@tests/helpers/removeTemporaryDirectory';

const channelKey = 'evb-viewer/channels/stable.json';
const releases = 'evb-viewer/releases/';
const environment = {
    MIRROR_S3_ENDPOINT: 'https://storage.invalid',
    MIRROR_S3_BUCKET: 'releases',
    MIRROR_S3_ACCESS_KEY_ID: 'access',
    MIRROR_S3_SECRET_KEY: 'secret',
};

afterEach(() => vi.restoreAllMocks());

async function bytesOf(body: unknown) {
    if (typeof body === 'string' || Buffer.isBuffer(body)) {
        return Buffer.from(body);
    }
    const chunks: Uint8Array[] = [];
    for await (const chunk of body as AsyncIterable<Uint8Array>) {
        chunks.push(chunk);
    }
    return Buffer.concat(chunks);
}

/** A bucket that already holds the given releases, with the channel on one of them. `staged` were never live. */
function mirror(live: string, tags: string[], staged: Record<string, 'no record' | 'not activated'> = {}) {
    const objects = new Map<string, { bytes: Buffer; etag: string; metadata: Record<string, string> | undefined }>();
    const put = (key: string, bytes: Buffer, metadata?: Record<string, string>) => {
        const etag = `"${createHash('md5').update(bytes).digest('hex')}"`;
        objects.set(key, { bytes, etag, metadata });
        return { ETag: etag };
    };
    for (const tag of [...tags, ...Object.keys(staged)]) {
        put(`${releases}${tag}/setup.exe`, Buffer.from(tag));
        put(`${releases}${tag}/manifest.json`, Buffer.from('{}'));
        if (staged[tag] !== 'no record') {
            const activatedChannel = staged[tag] ? null : { tag, body: '{}', sha256: 'x', size: 2 };
            const record = { schemaVersion: 1, releaseTag: tag, previousChannel: null, activatedChannel, promotion: 'pending' };
            put(`evb-viewer/transactions/${tag}.json`, Buffer.from(JSON.stringify(record)));
        }
    }
    put(channelKey, Buffer.from(JSON.stringify({ schemaVersion: 1, release: { tag: live }, assets: [] })));
    const state = {
        failDeletes: false,
        send: async (command: unknown) => {
            if (command instanceof ListObjectsV2Command) {
                return {
                    Contents: [...objects.keys()].filter((key) => key.startsWith(command.input.Prefix ?? '')).map((Key) => ({ Key })),
                };
            }
            if (command instanceof PutObjectCommand) {
                return put(command.input.Key!, await bytesOf(command.input.Body), command.input.Metadata);
            }
            if (command instanceof DeleteObjectsCommand) {
                const [first, ...rest] = command.input.Delete?.Objects ?? [];
                objects.delete(first?.Key ?? '');
                if (state.failDeletes) {
                    return { Errors: rest.map(({ Key }) => ({ Key })) };
                }
                rest.forEach(({ Key }) => objects.delete(Key ?? ''));
                return {};
            }
            if (command instanceof GetObjectCommand || command instanceof HeadObjectCommand) {
                const found = objects.get(command.input.Key!);
                if (!found) {
                    throw Object.assign(new Error('missing'), { $metadata: { httpStatusCode: 404 } });
                }
                return {
                    ETag: found.etag,
                    ContentLength: found.bytes.byteLength,
                    Metadata: found.metadata,
                    Body: { transformToByteArray: async () => found.bytes, transformToString: async () => found.bytes.toString('utf8') },
                };
            }
            throw new Error(`Unexpected command: ${String(command)}`);
        },
    };
    return {
        state,
        live: () => JSON.parse(objects.get(channelKey)?.bytes.toString('utf8') ?? '{}').release?.tag as string,
        tags: () => [
            ...new Set(
                [...objects.keys()].filter((key) => key.startsWith(releases)).map((key) => key.slice(releases.length).split('/')[0] ?? ''),
            ),
        ],
    };
}

async function publish(releaseTag: string, bucket: ReturnType<typeof mirror>, pins = {}) {
    vi.spyOn(console, 'log').mockImplementation(() => {});
    const artifactDirectory = await createTestTemporaryDirectory('evb-mirror-retention-');
    await writeFile(join(artifactDirectory, 'setup.exe'), releaseTag);
    const options = {
        artifactDirectory,
        releaseTag,
        environment: { ...environment, ...pins },
        client: bucket.state,
        uploadRetryDelayMs: 0,
    };
    await publishReleaseMirror({ ...options, publishChannel: false });
    return await publishReleaseMirror({ ...options, activateOnly: true, durableTransaction: true });
}

describe('mirror retention', () => {
    it('retains pinned packages and refuses to move the common pointer onto a Mac-only set', async () => {
        const bucket = mirror('v0.2.4', ['v0.2.0', 'v0.2.1', 'v0.2.2', 'v0.2.3', 'v0.2.4']);
        await publish('v0.2.5', bucket, { NUXT_RELEASE_WINDOWS_TAG: 'v0.2.0', NUXT_RELEASE_MAC_CANARY_TAG: 'v0.2.1' });
        expect(bucket.tags()).toEqual(expect.arrayContaining(['v0.2.0', 'v0.2.1']));
        const artifactDirectory = await createTestTemporaryDirectory('evb-mirror-mac-');
        await writeFile(join(artifactDirectory, 'evb-viewer-mac-only.json'), '{}');
        const options = { artifactDirectory, releaseTag: 'v0.2.6', environment, client: bucket.state, uploadRetryDelayMs: 0 };
        await publishReleaseMirror({ ...options, publishChannel: false });
        await expect(publishReleaseMirror({ ...options, activateOnly: true, durableTransaction: true })).rejects.toThrow(
            /common mirror pointer/u,
        );
        expect(bucket.live()).toBe('v0.2.5');
    });

    it('stays on the new release when old files cannot be removed', async () => {
        const warn = vi.spyOn(console, 'warn').mockImplementation(() => {});
        const bucket = mirror('v0.2.4', ['v0.2.0', 'v0.2.1', 'v0.2.2', 'v0.2.3', 'v0.2.4']);
        bucket.state.failDeletes = true;

        await expect(publish('v0.2.5', bucket)).resolves.toMatchObject({ prunedTags: [] });

        expect(bucket.live()).toBe('v0.2.5');
        expect(warn).toHaveBeenCalledWith(expect.stringContaining('v0.2.5 is live'));
    });

    it('keeps the release that was live before, however old it is', async () => {
        const bucket = mirror('v0.2.0', ['v0.2.0', 'v0.2.1', 'v0.2.2', 'v0.2.3', 'v0.2.4']);

        await expect(publish('v0.2.5', bucket)).resolves.toMatchObject({ prunedTags: ['v0.2.1'] });
        // A second activation finds the new release live. Its record still names the one before.
        await expect(publish('v0.2.5', bucket)).resolves.toMatchObject({ prunedTags: [] });

        expect(bucket.tags()).toContain('v0.2.0');
    });

    it('keeps the last release of the line before, which the website can still offer', async () => {
        const bucket = mirror('v0.2.4', ['v0.1.636', 'v0.1.637', 'v0.2.0', 'v0.2.1', 'v0.2.2', 'v0.2.3', 'v0.2.4']);

        await publish('v0.2.5', bucket);

        expect(bucket.tags()).toEqual(['v0.1.637', 'v0.2.2', 'v0.2.3', 'v0.2.4', 'v0.2.5']);
    });

    it.each(['no record', 'not activated'] as const)(
        'is not misled by an abandoned higher release that was only staged (%s)',
        async (state) => {
            const live = ['v0.1.636', 'v0.1.637', 'v0.2.0', 'v0.2.1', 'v0.2.2', 'v0.2.3', 'v0.2.4'];
            const bucket = mirror('v0.2.4', live, { 'v0.1.638': state });

            await expect(publish('v0.2.5', bucket)).resolves.toMatchObject({ prunedTags: ['v0.2.1', 'v0.2.0', 'v0.1.636'] });

            expect(bucket.tags()).toContain('v0.1.637');
        },
    );

    it('removes nothing of the line before when no record shows which release was live', async () => {
        const bucket = mirror('v0.2.4', ['v0.2.0', 'v0.2.1', 'v0.2.2', 'v0.2.3', 'v0.2.4'], {
            'v0.1.636': 'no record',
            'v0.1.637': 'no record',
        });

        await expect(publish('v0.2.5', bucket)).resolves.toMatchObject({ prunedTags: ['v0.2.1', 'v0.2.0'] });
    });
});
