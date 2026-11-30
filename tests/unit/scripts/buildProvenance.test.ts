import {afterEach, describe, expect, it} from 'vitest';
import {execFileSync} from 'node:child_process';
import {mkdtemp, rm, writeFile} from 'node:fs/promises';
import {join} from 'node:path';
import {tmpdir} from 'node:os';
import {readBuildEnvironment, resolveBuildGitSha} from '@scripts/lib/build-environment.mjs';
import {assertMatchingBuildProvenance} from '@scripts/release/build-provenance.mjs';

const dirs: string[] = [];

async function writeProvenance(overrides: Record<string, unknown> = {}) {
    const dir = await mkdtemp(join(tmpdir(), 'evb-provenance-'));
    dirs.push(dir);
    const path = join(dir, 'provenance.json');
    await writeFile(
        path,
        JSON.stringify({
            schemaVersion: 2,
            commitSha: 'abc',
            version: '1.2.3',
            arch: 'x64',
            channel: 'direct',
            appAsar: {sha256: 'asar-hash'},
            payload: {
                byteLength: 17,
                fileCount: 1,
                files: [
                    {
                        path: 'resources/app.asar',
                        sha256: 'asar-hash',
                        size: 17,
                    },
                ],
                sha256: 'payload-hash',
            },
            lockfileSha256: 'lock-hash',
            ...overrides,
        }),
    );
    return path;
}

afterEach(async () =>
    Promise.all(
        dirs.splice(0).map((dir) =>
            rm(dir, {
                recursive: true,
                force: true,
            }),
        ),
    ),
);

describe('release build provenance', () => {
    it('accepts independently packaged applications with identical inputs and ASAR', async () => {
        await expect(
            assertMatchingBuildProvenance(await writeProvenance({channel: 'direct'}), await writeProvenance({channel: 'store'})),
        ).resolves.toBeDefined();
    });

    it('rejects a Store package whose application payload differs', async () => {
        await expect(
            assertMatchingBuildProvenance(await writeProvenance(), await writeProvenance({appAsar: {sha256: 'different'}})),
        ).rejects.toThrow('app.asar hash mismatch');
    });

    it('rejects a Store package whose non-ASAR packaged payload differs', async () => {
        await expect(
            assertMatchingBuildProvenance(
                await writeProvenance(),
                await writeProvenance({
                    payload: {
                        byteLength: 17,
                        fileCount: 1,
                        files: [
                            {
                                path: 'resources/app.asar',
                                sha256: 'asar-hash',
                                size: 17,
                            },
                            {
                                path: 'native/ocr-model.dat',
                                sha256: 'different',
                                size: 1,
                            },
                        ],
                        sha256: 'payload-hash',
                    },
                }),
            ),
        ).rejects.toThrow('direct=<missing> store=native/ocr-model.dat');
    });

    it('embeds HEAD git SHA on a clean checkout and when only package.json version is stamped for release', async () => {
        const repoDir = await mkdtemp(join(tmpdir(), 'evb-build-git-sha-'));
        dirs.push(repoDir);
        const runGit = (args: string[]) => execFileSync('git', args, {cwd: repoDir, encoding: 'utf8'}).trim();
        runGit(['init', '-q']);
        runGit(['config', 'user.email', 'test@example.com']);
        runGit(['config', 'user.name', 'Test User']);
        const basePackage = {name: 'evb-viewer', version: '0.1.459', private: true};
        await writeFile(join(repoDir, 'package.json'), `${JSON.stringify(basePackage, null, 2)}\n`);
        runGit(['add', 'package.json']);
        runGit(['commit', '-q', '-m', 'init']);
        const headSha = runGit(['rev-parse', 'HEAD']);
        const env = readBuildEnvironment({});

        expect(resolveBuildGitSha(env, {cwd: repoDir})).toBe(headSha);

        // Release workflow stamps package.json version from the tag before building.
        await writeFile(join(repoDir, 'package.json'), `${JSON.stringify({...basePackage, version: '0.1.531'}, null, 2)}\n`);
        expect(resolveBuildGitSha(env, {cwd: repoDir})).toBe(headSha);

        // Staged-only version stamp (porcelain `M  package.json`) also resolves HEAD SHA.
        runGit(['add', 'package.json']);
        expect(resolveBuildGitSha(env, {cwd: repoDir})).toBe(headSha);
        runGit(['reset', '-q', 'HEAD', '--', 'package.json']);

        // Any non-version edit to package.json must withhold the git SHA.
        await writeFile(
            join(repoDir, 'package.json'),
            `${JSON.stringify({...basePackage, version: '0.1.531', description: 'modified'}, null, 2)}\n`,
        );
        expect(resolveBuildGitSha(env, {cwd: repoDir})).toBeNull();

        // Restore version-only package.json, then add an untracked file: must withhold the git SHA.
        await writeFile(join(repoDir, 'package.json'), `${JSON.stringify({...basePackage, version: '0.1.531'}, null, 2)}\n`);
        await writeFile(join(repoDir, 'extra.txt'), 'dirty\n');
        expect(resolveBuildGitSha(env, {cwd: repoDir})).toBeNull();
    });
});
