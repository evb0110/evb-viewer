import { createHash } from 'node:crypto';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { basename, join } from 'node:path';
import { mkdtemp, readFile, rm, writeFile } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { assertImmutableAsset, ensureGithubReleaseAssets, UPLOAD_CONCURRENCY } from '@scripts/release/ensure-github-release-assets.mjs';

const directories: string[] = [];

afterEach(async () =>
    Promise.all(
        directories.splice(0).map((directory) =>
            rm(directory, {
                force: true,
                recursive: true,
            }),
        ),
    ),
);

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
                    assets: [...uploaded.entries()].map(([name, digest]) => ({ name, digest: `sha256:${digest}` })),
                });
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
                        assets: [...uploaded.entries()].map(([name, digest]) => ({ name, digest: `sha256:${digest}` })),
                    });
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
