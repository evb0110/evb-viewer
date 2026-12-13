import { afterEach, describe, expect, it } from 'vitest';
import { execFileSync } from 'node:child_process';
import { mkdir, mkdtemp, rm, writeFile } from 'node:fs/promises';
import { dirname, join, resolve } from 'node:path';
import { tmpdir } from 'node:os';
import { readBuildEnvironment, resolveBuildChunkHashSalt, resolveBuildGitSha } from '@scripts/lib/build-environment.mjs';
import { assertMatchingBuildProvenance, verifyInstalledPayload } from '@scripts/release/build-provenance.mjs';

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
            appAsar: { sha256: 'asar-hash' },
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
    it('rejects a Store package whose application payload differs', async () => {
        await expect(
            assertMatchingBuildProvenance(await writeProvenance(), await writeProvenance({ appAsar: { sha256: 'different' } })),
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
        const runGit = (args: string[]) => execFileSync('git', args, { cwd: repoDir, encoding: 'utf8' }).trim();
        runGit(['init', '-q']);
        runGit(['config', 'user.email', 'test@example.com']);
        runGit(['config', 'user.name', 'Test User']);
        const basePackage = { name: 'evb-viewer', version: '0.1.459', private: true };
        await writeFile(join(repoDir, 'package.json'), `${JSON.stringify(basePackage, null, 2)}\n`);
        runGit(['add', 'package.json']);
        runGit(['commit', '-q', '-m', 'init']);
        const headSha = runGit(['rev-parse', 'HEAD']);
        const env = readBuildEnvironment({});

        expect(resolveBuildGitSha(env, { cwd: repoDir })).toBe(headSha);

        // Release workflow stamps package.json version from the tag before building.
        await writeFile(join(repoDir, 'package.json'), `${JSON.stringify({ ...basePackage, version: '0.1.531' }, null, 2)}\n`);
        expect(resolveBuildGitSha(env, { cwd: repoDir })).toBe(headSha);

        // Staged-only version stamp (porcelain `M  package.json`) also resolves HEAD SHA.
        runGit(['add', 'package.json']);
        expect(resolveBuildGitSha(env, { cwd: repoDir })).toBe(headSha);
        runGit(['reset', '-q', 'HEAD', '--', 'package.json']);

        // Any non-version edit to package.json must withhold the git SHA.
        await writeFile(
            join(repoDir, 'package.json'),
            `${JSON.stringify({ ...basePackage, version: '0.1.531', description: 'modified' }, null, 2)}\n`,
        );
        expect(resolveBuildGitSha(env, { cwd: repoDir })).toBeNull();

        // Restore version-only package.json, then add an untracked file: must withhold the git SHA.
        await writeFile(join(repoDir, 'package.json'), `${JSON.stringify({ ...basePackage, version: '0.1.531' }, null, 2)}\n`);
        await writeFile(join(repoDir, 'extra.txt'), 'dirty\n');
        expect(resolveBuildGitSha(env, { cwd: repoDir })).toBeNull();
    });

    it('derives deterministic per-release chunk hash salts that separate distinct versions and commits', () => {
        const shaA = 'a'.repeat(40);
        const shaB = 'b'.repeat(40);

        expect(resolveBuildChunkHashSalt({ appVersion: ' 0.1.588 ', buildGitSha: shaA.toUpperCase() })).toBe(`0.1.588:${shaA}`);
        expect(resolveBuildChunkHashSalt({ appVersion: '0.1.588', buildGitSha: shaA })).not.toBe(
            resolveBuildChunkHashSalt({ appVersion: '0.1.589', buildGitSha: shaA }),
        );
        expect(resolveBuildChunkHashSalt({ appVersion: '0.1.588', buildGitSha: shaA })).not.toBe(
            resolveBuildChunkHashSalt({ appVersion: '0.1.588', buildGitSha: shaB }),
        );
        expect(resolveBuildChunkHashSalt({ appVersion: '0.1.588', buildGitSha: null })).toBe('0.1.588');
    });

    describe('installed NSIS payload verification', () => {
        async function createPayloadDir(files: Record<string, string>) {
            const dir = await mkdtemp(join(tmpdir(), 'evb-nsis-payload-'));
            dirs.push(dir);
            for (const [relativePath, content] of Object.entries(files)) {
                const filePath = join(dir, relativePath);
                await mkdir(dirname(filePath), { recursive: true });
                await writeFile(filePath, content);
            }
            return dir;
        }

        const basePayload = {
            'EVB Viewer.exe': 'electron-exe-bytes',
            'ffmpeg.dll': 'ffmpeg-bytes',
            'resources/app.asar': 'asar-archive-bytes',
            'resources/app.asar.unpacked/native/evb-pdf-tool.exe': 'native-binary-bytes',
        };

        it('passes when the installed payload matches the unpacked build and allows NSIS uninstaller files', async () => {
            const unpackedDir = await createPayloadDir(basePayload);
            const installedDir = await createPayloadDir({
                ...basePayload,
                'Uninstall EVB Viewer.exe': 'nsis-uninstaller-bytes',
                'uninstallerIcon.ico': 'nsis-icon-bytes',
            });

            const result = await verifyInstalledPayload(unpackedDir, installedDir);
            expect(result.fileCount).toBe(4);
            expect(result.allowedInstalledOnly).toEqual(['Uninstall EVB Viewer.exe', 'uninstallerIcon.ico']);
            expect(result.sha256).toMatch(/^[0-9a-f]{64}$/u);

            const cliOutput = execFileSync(
                process.execPath,
                [resolve('scripts/release/build-provenance.mjs'), '--verify-installed-payload', unpackedDir, installedDir],
                { encoding: 'utf8' },
            );
            expect(cliOutput).toContain('Installed payload matches unpacked build (4 files');
        });

        it('fails when resources/app.asar is modified in the installed directory', async () => {
            const unpackedDir = await createPayloadDir(basePayload);
            const installedDir = await createPayloadDir({
                ...basePayload,
                'resources/app.asar': 'tampered-asar-bytes',
            });

            await expect(verifyInstalledPayload(unpackedDir, installedDir)).rejects.toThrow(/modified files \(1\): resources\/app\.asar/u);
        });

        it('fails when an unpacked native binary is missing from the installed directory', async () => {
            const unpackedDir = await createPayloadDir(basePayload);
            const { 'resources/app.asar.unpacked/native/evb-pdf-tool.exe': _omitted, ...installedFiles } = basePayload;
            const installedDir = await createPayloadDir(installedFiles);

            await expect(verifyInstalledPayload(unpackedDir, installedDir)).rejects.toThrow(
                /missing files \(1\): resources\/app\.asar\.unpacked\/native\/evb-pdf-tool\.exe/u,
            );
        });

        it('fails when an unexpected extra app file is present in the installed directory', async () => {
            const unpackedDir = await createPayloadDir(basePayload);
            const installedDir = await createPayloadDir({
                ...basePayload,
                'Uninstall EVB Viewer.exe': 'nsis-uninstaller-bytes',
                'Uninstall Backup.exe': 'unexpected-top-level-uninstall-exe',
                'resources/Uninstall EVB Viewer.exe': 'not-allowed-nested',
                'resources/unexpected.bin': 'extra-app-file',
            });

            await expect(verifyInstalledPayload(unpackedDir, installedDir)).rejects.toThrow(
                /unexpected installed files \(3\): Uninstall Backup\.exe, resources\/Uninstall EVB Viewer\.exe, resources\/unexpected\.bin/u,
            );
        });
    });
});
