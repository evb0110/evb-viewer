import { createHash } from 'node:crypto';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { basename, join } from 'node:path';
import { mkdtemp, readFile, rm, writeFile } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { assertImmutableAsset, ensureGithubReleaseAssets, UPLOAD_CONCURRENCY } from '@scripts/release/ensure-github-release-assets.mjs';
import { shippedUpdaterLimits } from '@scripts/release/desktopReleaseFiles.mjs';

const directories: string[] = [];

afterEach(async () => {
    vi.restoreAllMocks();
    await Promise.all(directories.splice(0).map((directory) => rm(directory, { force: true, recursive: true })));
});

const digest = (content: string) => `sha256:${createHash('sha256').update(content).digest('hex')}`;

/** A release on GitHub that takes uploads and lists what it has. */
async function githubRelease(local: Record<string, string>, remote: Record<string, string>, releaseRecordBody?: () => string) {
    vi.spyOn(console, 'log').mockImplementation(() => {});
    const directory = await mkdtemp(join(tmpdir(), 'evb-gh-assets-set-'));
    directories.push(directory);
    await Promise.all(Object.entries(local).map(([name, content]) => writeFile(join(directory, name), content)));
    const assets = new Map(Object.entries(remote).map(([name, content]) => [name, { name, digest: digest(content), state: 'uploaded' }]));
    const uploads: string[] = [];
    const runAsync = async (args: string[]) => {
        if (args[0] === 'release' && args[1] === 'view') {
            return JSON.stringify({ databaseId: 101, assets: [...assets.values()] });
        }
        if (args[0] === 'api' && args[1] === 'repos/owner/repo/releases/101') {
            return releaseRecordBody ? releaseRecordBody() : JSON.stringify({ id: 101, tag_name: 'v0.2.0', assets: [...assets.values()] });
        }
        const file = args[3] ?? '';
        uploads.push(basename(file));
        assets.set(basename(file), { name: basename(file), digest: digest(await readFile(file, 'utf8')), state: 'uploaded' });
        return '';
    };
    const options = {
        assetPaths: Object.keys(local).map((name) => join(directory, name)),
        repo: 'owner/repo',
        runAsync,
        tag: 'v0.2.0',
        uploadRetryDelayMs: 0,
    };
    return { assets, options, uploads };
}

describe('the draft holds exactly the files of this run', () => {
    const local = { 'app.exe': 'new app', SHA256SUMS: 'sums' };

    it('refuses a reused draft with a file of an earlier try, and uploads nothing', async () => {
        const { options, uploads } = await githubRelease(local, { SHA256SUMS: 'sums', 'app-ia32.exe': 'old app' });
        await expect(ensureGithubReleaseAssets(options)).rejects.toThrow('files that are not part of this release: app-ia32.exe');
        expect(uploads).toEqual([]);
    });

    it('completes a draft whose upload was cut off', async () => {
        const { options, uploads } = await githubRelease(local, { SHA256SUMS: 'sums' });
        await ensureGithubReleaseAssets(options);
        expect(uploads).toEqual(['app.exe']);
    });

    it('checks the draft again right before the promotion without changing it', async () => {
        const { assets, options, uploads } = await githubRelease(local, local);
        await ensureGithubReleaseAssets({ ...options, verifyOnly: true });

        assets.set('notes.txt', { name: 'notes.txt', digest: digest('late'), state: 'uploaded' });
        await expect(ensureGithubReleaseAssets({ ...options, verifyOnly: true })).rejects.toThrow('notes.txt');

        assets.delete('notes.txt');
        assets.set('app.exe', { name: 'app.exe', digest: digest('other bytes'), state: 'uploaded' });
        await expect(ensureGithubReleaseAssets({ ...options, verifyOnly: true })).rejects.toThrow('mismatch for app.exe');

        assets.set('app.exe', { name: 'app.exe', digest: digest('new app'), state: 'starter' });
        await expect(ensureGithubReleaseAssets({ ...options, verifyOnly: true })).rejects.toThrow('not completely uploaded: app.exe');

        assets.delete('app.exe');
        await expect(ensureGithubReleaseAssets({ ...options, verifyOnly: true })).rejects.toThrow('is missing app.exe');
        expect(uploads).toEqual([]);
    });

    it('accepts a GitHub release record at 2 MiB and refuses 2 MiB + 1 byte before promotion', async () => {
        const limit = shippedUpdaterLimits.releaseRecordBytes;
        const makeRecord = (targetBytes: number) => {
            const base = JSON.stringify({ id: 101, tag_name: 'v0.2.0', body: '' });
            const record = JSON.stringify({ id: 101, tag_name: 'v0.2.0', body: 'x'.repeat(targetBytes - Buffer.byteLength(base, 'utf8')) });
            expect(Buffer.byteLength(record, 'utf8')).toBe(targetBytes);
            return record;
        };
        let record = makeRecord(limit);
        const { options } = await githubRelease(local, local, () => record);

        await expect(ensureGithubReleaseAssets({ ...options, verifyOnly: true })).resolves.toBeUndefined();

        record = makeRecord(limit + 1);
        await expect(ensureGithubReleaseAssets({ ...options, verifyOnly: true })).rejects.toThrow(String(limit));
    });
});

describe('immutable GitHub release assets', () => {
    it('rejects a same-name replacement with different bytes', async () => {
        const directory = await mkdtemp(join(tmpdir(), 'evb-immutable-assets-'));
        directories.push(directory);
        const localPath = join(directory, 'local.zip');
        const remotePath = join(directory, 'remote.zip');
        await writeFile(localPath, 'new release bytes\n');
        await writeFile(remotePath, 'old release bytes\n');

        await expect(assertImmutableAsset(localPath, remotePath)).rejects.toThrow('Immutable release asset mismatch');
    });

    it('uploads assets including SHA256SUMS in one LPT-ordered pass with deduplication and concurrency 8', async () => {
        expect(UPLOAD_CONCURRENCY).toBe(8);
        const directory = await mkdtemp(join(tmpdir(), 'evb-gh-assets-single-pass-'));
        directories.push(directory);
        const smallPath = join(directory, 'SHA256SUMS');
        const mediumPath = join(directory, 'app.yml');
        const largePath = join(directory, 'installer.dmg');
        await writeFile(smallPath, 's');
        await writeFile(mediumPath, 'medium-yaml');
        await writeFile(largePath, 'large-installer-bytes-0123456789');

        const uploaded = new Map<string, string>();
        const uploadOrder: string[] = [];
        const runAsync = vi.fn(async (args: string[]) => {
            if (args[0] === 'release' && args[1] === 'view') {
                return JSON.stringify({
                    databaseId: 101,
                    assets: [...uploaded.entries()].map(([name, digest]) => ({ name, digest: `sha256:${digest}` })),
                });
            }
            if (args[0] === 'api' && args[1] === 'repos/owner/repo/releases/101') {
                return JSON.stringify({ id: 101, tag_name: 'v1.2.3', assets: [] });
            }
            if (args[0] === 'release' && args[1] === 'upload') {
                const assetPath = args[3]!;
                const assetName = basename(assetPath);
                uploadOrder.push(assetName);
                const bytes = await readFile(assetPath);
                uploaded.set(assetName, createHash('sha256').update(bytes).digest('hex'));
                return '';
            }
            throw new Error(`Unexpected gh invocation: ${args.join(' ')}`);
        });

        await ensureGithubReleaseAssets({
            // Intentionally include SHA256SUMS twice to verify path deduplication.
            assetPaths: [smallPath, mediumPath, largePath, smallPath],
            concurrency: 1,
            repo: 'owner/repo',
            runAsync,
            tag: 'v1.2.3',
            uploadRetryDelayMs: 0,
        });

        expect(uploadOrder).toEqual(['installer.dmg', 'app.yml', 'SHA256SUMS']);
        expect([...uploaded.keys()].sort()).toEqual(['SHA256SUMS', 'app.yml', 'installer.dmg']);
    });

    it('retries transient upload failures and recovers safely when an interrupted attempt already created the asset', async () => {
        const directory = await mkdtemp(join(tmpdir(), 'evb-gh-assets-retry-'));
        directories.push(directory);
        const transientPath = join(directory, 'transient.deb');
        const alreadyCreatedPath = join(directory, 'partial.exe');
        await writeFile(transientPath, 'deb-bytes');
        await writeFile(alreadyCreatedPath, 'exe-bytes');

        const uploaded = new Map<string, string>();
        let transientAttempts = 0;
        let partialAttempts = 0;
        const warnSpy = vi.spyOn(console, 'warn').mockImplementation(() => {});
        try {
            const runAsync = vi.fn(async (args: string[]) => {
                if (args[0] === 'release' && args[1] === 'view') {
                    return JSON.stringify({
                        databaseId: 101,
                        assets: [...uploaded.entries()].map(([name, digest]) => ({ name, digest: `sha256:${digest}` })),
                    });
                }
                if (args[0] === 'api' && args[1] === 'repos/owner/repo/releases/101') {
                    return JSON.stringify({ id: 101, tag_name: 'v1.2.4', assets: [] });
                }
                if (args[0] === 'release' && args[1] === 'upload') {
                    const assetPath = args[3]!;
                    const assetName = basename(assetPath);
                    const bytes = await readFile(assetPath);
                    const sha = createHash('sha256').update(bytes).digest('hex');
                    if (assetName === 'transient.deb') {
                        transientAttempts += 1;
                        if (transientAttempts === 1) {
                            throw new Error('HTTP 503 Service Unavailable');
                        }
                        uploaded.set(assetName, sha);
                        return '';
                    }
                    if (assetName === 'partial.exe') {
                        partialAttempts += 1;
                        uploaded.set(assetName, sha);
                        throw new Error('HTTP 422: already_exists');
                    }
                }
                throw new Error(`Unexpected gh invocation: ${args.join(' ')}`);
            });

            await ensureGithubReleaseAssets({
                assetPaths: [transientPath, alreadyCreatedPath],
                repo: 'owner/repo',
                runAsync,
                tag: 'v1.2.4',
                uploadRetryDelayMs: 0,
            });

            expect(transientAttempts).toBe(2);
            expect(partialAttempts).toBe(1);
            expect([...uploaded.keys()].sort()).toEqual(['partial.exe', 'transient.deb']);
        } finally {
            warnSpy.mockRestore();
        }
    });
});
