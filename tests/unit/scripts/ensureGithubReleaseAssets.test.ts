import {afterEach, describe, expect, it} from 'vitest';
import {execFileSync} from 'node:child_process';
import {createHash} from 'node:crypto';
import {copyFile, mkdir, mkdtemp, readFile, rm, writeFile} from 'node:fs/promises';
import {basename, join} from 'node:path';
import {tmpdir} from 'node:os';
import {pathToFileURL} from 'node:url';
import {
    assertImmutableAsset,
    ensureGithubReleaseAssets,
    getReleaseAssetNames,
    parseSha256Digest,
} from '@scripts/release/ensure-github-release-assets.mjs';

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
    it('looks up draft releases through gh release view', () => {
        const calls: string[][] = [];
        const assetNames = getReleaseAssetNames('evb0110/evb-viewer', 'v0.1.444', (args) => {
            calls.push(args);
            return JSON.stringify({assets: [{name: 'EVB-Viewer-0.1.444-arm64.dmg'}, {name: 'SHA256SUMS'}]});
        });

        expect(calls).toEqual([['release', 'view', 'v0.1.444', '--repo', 'evb0110/evb-viewer', '--json', 'assets']]);
        expect([...assetNames]).toEqual(['EVB-Viewer-0.1.444-arm64.dmg', 'SHA256SUMS']);
    });

    it('accepts byte-identical retries', async () => {
        const directory = await mkdtemp(join(tmpdir(), 'evb-immutable-assets-'));
        directories.push(directory);
        const localPath = join(directory, 'local.zip');
        const remotePath = join(directory, 'remote.zip');
        await writeFile(localPath, 'release bytes\n');
        await writeFile(remotePath, 'release bytes\n');

        await expect(assertImmutableAsset(localPath, remotePath)).resolves.toMatch(/^[a-f\d]{64}$/u);
    });

    it('rejects a same-name replacement with different bytes', async () => {
        const directory = await mkdtemp(join(tmpdir(), 'evb-immutable-assets-'));
        directories.push(directory);
        const localPath = join(directory, 'local.zip');
        const remotePath = join(directory, 'remote.zip');
        await writeFile(localPath, 'new release bytes\n');
        await writeFile(remotePath, 'old release bytes\n');

        await expect(assertImmutableAsset(localPath, remotePath)).rejects.toThrow('Immutable release asset mismatch');
    });

    it('rejects release tags outside the shared release-tag grammar', async () => {
        await expect(
            ensureGithubReleaseAssets({
                assetPaths: ['missing.dmg'],
                repo: 'evb0110/evb-viewer',
                tag: '../latest',
            }),
        ).rejects.toThrow('Usage: ensure-github-release-assets.mjs');
    });

    it('keeps drill tags opt-in and separate from production tags', async () => {
        await expect(
            ensureGithubReleaseAssets({
                assetPaths: ['missing.dmg'],
                drill: true,
                repo: 'evb0110/evb-viewer',
                tag: 'v1.2.3',
            }),
        ).rejects.toThrow('Usage: ensure-github-release-assets.mjs');
        await expect(
            ensureGithubReleaseAssets({
                assetPaths: ['missing.dmg'],
                repo: 'evb0110/evb-viewer',
                tag: 'v0.0.0-drill.42',
            }),
        ).rejects.toThrow('Usage: ensure-github-release-assets.mjs');
    });

    it('loads without the optional S3 mirror dependency in a clean checkout', async () => {
        const directory = await mkdtemp(join(tmpdir(), 'evb-release-asset-import-'));
        directories.push(directory);
        const scriptsDirectory = join(process.cwd(), 'scripts');
        const copiedScripts = [
            'release/ensure-github-release-assets.mjs',
            'release/policy.mjs',
            'release/publish-release-mirror.mjs',
            'release/release-hash.mjs',
            'release/releaseTag.mjs',
            'lib/cli-error.mjs',
        ];
        await Promise.all([mkdir(join(directory, 'release')), mkdir(join(directory, 'lib'))]);
        await Promise.all(copiedScripts.map((name) => copyFile(join(scriptsDirectory, name), join(directory, name))));

        const output = execFileSync(
            process.execPath,
            [
                '--input-type=module',
                '--eval',
                'await import(process.argv[1]); process.stdout.write("loaded")',
                pathToFileURL(join(directory, 'release', 'ensure-github-release-assets.mjs')).href,
            ],
            {encoding: 'utf8'},
        );

        expect(output).toBe('loaded');
    });

    it('verifies uploaded and existing assets via GitHub sha256 digests without downloading', async () => {
        const directory = await mkdtemp(join(tmpdir(), 'evb-release-digest-'));
        directories.push(directory);
        const existingPath = join(directory, 'existing.dmg');
        const freshOne = join(directory, 'fresh-a.exe');
        const freshTwo = join(directory, 'fresh-b.deb');
        await Promise.all([
            writeFile(existingPath, 'existing-bytes'),
            writeFile(freshOne, 'fresh-one-bytes'),
            writeFile(freshTwo, 'fresh-two-bytes'),
        ]);
        const sha256 = (value: string) => `sha256:${createHash('sha256').update(value).digest('hex')}`;
        const stored = new Map<string, {bytes: Buffer; digest: string | null}>([
            ['existing.dmg', {bytes: Buffer.from('existing-bytes'), digest: sha256('existing-bytes')}],
        ]);
        const calls: string[][] = [];

        await ensureGithubReleaseAssets({
            assetPaths: [existingPath, freshOne, freshTwo],
            concurrency: 2,
            repo: 'evb0110/evb-viewer',
            runAsync: async (args) => {
                calls.push(args);
                if (args[0] === 'release' && args[1] === 'view') {
                    return JSON.stringify({
                        assets: [...stored.entries()].map(([name, entry]) => ({digest: entry.digest, name})),
                    });
                }
                if (args[0] === 'release' && args[1] === 'upload') {
                    const localPath = args[3]!;
                    const bytes = await readFile(localPath);
                    stored.set(basename(localPath), {
                        bytes,
                        digest: `sha256:${createHash('sha256').update(bytes).digest('hex')}`,
                    });
                    return '';
                }
                throw new Error(`Unexpected gh invocation: ${args.join(' ')}`);
            },
            tag: 'v0.1.531',
        });

        expect(parseSha256Digest(sha256('existing-bytes'))).toHaveLength(64);
        expect(parseSha256Digest('md5:1234')).toBeNull();
        expect(calls.filter((args) => args[1] === 'download')).toEqual([]);
        expect(calls.filter((args) => args[1] === 'upload')).toHaveLength(2);
        expect(calls.filter((args) => args[1] === 'view')).toHaveLength(2);
    });

    it('falls back to downloading when a release asset omits a sha256 digest and rejects mismatches', async () => {
        const directory = await mkdtemp(join(tmpdir(), 'evb-release-fallback-'));
        directories.push(directory);
        const assetPath = join(directory, 'no-digest.zip');
        await writeFile(assetPath, 'expected-bytes');
        let downloadCount = 0;

        await ensureGithubReleaseAssets({
            assetPaths: [assetPath],
            repo: 'evb0110/evb-viewer',
            runAsync: async (args) => {
                if (args[1] === 'view') {
                    return JSON.stringify({assets: [{digest: null, name: 'no-digest.zip'}]});
                }
                if (args[1] === 'download') {
                    downloadCount += 1;
                    const outDir = args[args.indexOf('--dir') + 1]!;
                    await writeFile(join(outDir, 'no-digest.zip'), 'expected-bytes');
                    return '';
                }
                throw new Error(`Unexpected gh invocation: ${args.join(' ')}`);
            },
            tag: 'v0.1.531',
        });
        expect(downloadCount).toBe(1);

        await expect(
            ensureGithubReleaseAssets({
                assetPaths: [assetPath],
                repo: 'evb0110/evb-viewer',
                runAsync: async (args) => {
                    if (args[1] === 'view') {
                        return JSON.stringify({
                            assets: [
                                {
                                    digest: `sha256:${createHash('sha256').update('wrong-bytes').digest('hex')}`,
                                    name: 'no-digest.zip',
                                },
                            ],
                        });
                    }
                    throw new Error(`Unexpected gh invocation: ${args.join(' ')}`);
                },
                tag: 'v0.1.531',
            }),
        ).rejects.toThrow('Immutable release asset mismatch');
    });

    it('stops starting queued uploads on first error and waits for active workers to settle', async () => {
        const directory = await mkdtemp(join(tmpdir(), 'evb-release-pool-err-'));
        directories.push(directory);
        const files = await Promise.all(
            ['a.dmg', 'b.exe', 'c.deb'].map(async (name) => {
                const filePath = join(directory, name);
                await writeFile(filePath, name);
                return filePath;
            }),
        );
        const started: string[] = [];
        let slowWorkerSettled = false;
        let releaseSlowWorker!: () => void;
        const slowWorkerGate = new Promise<void>((resolve) => {
            releaseSlowWorker = resolve;
        });

        const promise = ensureGithubReleaseAssets({
            assetPaths: files,
            concurrency: 2,
            repo: 'evb0110/evb-viewer',
            runAsync: async (args) => {
                if (args[1] === 'view') {
                    return JSON.stringify({assets: []});
                }
                if (args[1] === 'upload') {
                    const name = basename(args[3]!);
                    started.push(name);
                    if (name === 'a.dmg') {
                        throw new Error('upload failed for a.dmg');
                    }
                    if (name === 'b.exe') {
                        await slowWorkerGate;
                        slowWorkerSettled = true;
                        return '';
                    }
                    return '';
                }
                throw new Error(`Unexpected gh invocation: ${args.join(' ')}`);
            },
            tag: 'v0.1.531',
        });

        let settled = false;
        const guarded = promise.then(
            () => {
                settled = true;
            },
            () => {
                settled = true;
            },
        );
        // Allow microtasks to run so `a.dmg` fails while `b.exe` is still blocked.
        await new Promise((resolve) => setTimeout(resolve, 25));
        expect(settled).toBe(false);
        expect(started).toEqual(['a.dmg', 'b.exe']);

        releaseSlowWorker();
        await guarded;
        expect(slowWorkerSettled).toBe(true);
        expect(started).toEqual(['a.dmg', 'b.exe']);
        await expect(promise).rejects.toThrow('upload failed for a.dmg');
    });
});
