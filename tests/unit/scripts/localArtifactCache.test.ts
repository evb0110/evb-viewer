import {createHash} from 'node:crypto';
import {existsSync, mkdirSync, mkdtempSync, readFileSync, rmSync, utimesSync, writeFileSync} from 'node:fs';
import {homedir, tmpdir} from 'node:os';
import path from 'node:path';
import {afterEach, describe, expect, it} from 'vitest';
import {
    normalizeCacheInputLabel,
    normalizeProjectRootForCache,
    pruneLocalCacheDirectory,
    readLocalCacheFile,
    resolveLocalArtifactCacheDir,
    writeLocalCacheFileAtomic,
} from '@scripts/lib/local-artifact-cache.mjs';
import {computeNativeToolCacheKey, restoreCachedNativeTool, storeCachedNativeTool} from '@scripts/build-native-tool.mjs';
import {readValidCargoBuildReceipt} from '@scripts/cargo-artifacts.mjs';
import {resolveDefaultRuntimeBinaryCacheDirectory} from '@scripts/fetchRuntimeBinaries';

const tempDirs: string[] = [];

function makeTempDir(prefix: string) {
    const dir = mkdtempSync(path.join(tmpdir(), prefix));
    tempDirs.push(dir);
    return dir;
}

afterEach(() => {
    for (const dir of tempDirs.splice(0)) {
        rmSync(dir, {force: true, recursive: true});
    }
});

describe('local-artifact-cache', () => {
    it('resolves ~/.cache/evb-viewer locally and disables automatically under CI, Vitest, or explicit opt-out', () => {
        expect(resolveLocalArtifactCacheDir({})).toBe(path.join(homedir(), '.cache', 'evb-viewer'));
        expect(resolveLocalArtifactCacheDir({CI: 'true'})).toBeNull();
        expect(resolveLocalArtifactCacheDir({VITEST: 'true'})).toBeNull();
        expect(resolveLocalArtifactCacheDir({EVB_LOCAL_ARTIFACT_CACHE: '0', EVB_LOCAL_ARTIFACT_CACHE_DIR: '/tmp/custom'})).toBeNull();
        expect(resolveLocalArtifactCacheDir({VITEST: 'true', EVB_LOCAL_ARTIFACT_CACHE_DIR: '/tmp/custom-cache'})).toBe(
            path.resolve('/tmp/custom-cache'),
        );
    });

    it('normalizes checkout roots and external host input paths identically across sibling worktrees', () => {
        const rootA = path.resolve('/tmp/worktrees/a');
        const rootB = path.resolve('/tmp/nested/worktrees/b');
        const externalConfig = path.resolve('/tmp/shared-cargo/config.toml');

        const envA = {
            EVB_CARGO_RUSTFLAGS: JSON.stringify([`--remap-path-prefix=${rootA}=/evb-viewer`]),
            RUSTC_WRAPPER: path.join(rootA, 'scripts', 'lib', 'cargo-rustc-wrapper.mjs'),
        };
        const envB = {
            EVB_CARGO_RUSTFLAGS: JSON.stringify([`--remap-path-prefix=${rootB}=/evb-viewer`]),
            RUSTC_WRAPPER: path.join(rootB, 'scripts', 'lib', 'cargo-rustc-wrapper.mjs'),
        };

        expect(normalizeProjectRootForCache(envA, rootA)).toEqual(normalizeProjectRootForCache(envB, rootB));
        expect(normalizeCacheInputLabel(rootA, path.join(rootA, 'native', 'Cargo.toml'))).toBe('native/Cargo.toml');
        expect(normalizeCacheInputLabel(rootB, path.join(rootB, 'native', 'Cargo.toml'))).toBe('native/Cargo.toml');
        expect(normalizeCacheInputLabel(rootA, externalConfig)).toBe(normalizeCacheInputLabel(rootB, externalConfig));
    });

    it('writes atomically and prunes stale cache entries alongside companion files', () => {
        const cacheDir = makeTempDir('evb-local-cache-prune-');
        for (const [index, name] of ['a', 'b', 'c', 'd', 'e'].entries()) {
            const binPath = path.join(cacheDir, `${name}.bin`);
            const shaPath = path.join(cacheDir, `${name}.sha256`);
            expect(writeLocalCacheFileAtomic(binPath, `bin-${name}`)).toBe(true);
            expect(writeLocalCacheFileAtomic(shaPath, `sha-${name}`)).toBe(true);
            const timestamp = new Date(1_700_000_000_000 + index * 10_000);
            utimesSync(binPath, timestamp, timestamp);
        }

        pruneLocalCacheDirectory(cacheDir, {
            keepCount: 3,
            relatedExtensions: ['.sha256'],
            suffix: '.bin',
        });

        expect(existsSync(path.join(cacheDir, 'a.bin'))).toBe(false);
        expect(existsSync(path.join(cacheDir, 'a.sha256'))).toBe(false);
        expect(existsSync(path.join(cacheDir, 'b.bin'))).toBe(false);
        expect(existsSync(path.join(cacheDir, 'b.sha256'))).toBe(false);
        expect(readLocalCacheFile(path.join(cacheDir, 'c.bin'))?.toString('utf8')).toBe('bin-c');
        expect(readLocalCacheFile(path.join(cacheDir, 'd.bin'))?.toString('utf8')).toBe('bin-d');
        expect(readLocalCacheFile(path.join(cacheDir, 'e.bin'))?.toString('utf8')).toBe('bin-e');
    });

    it('computes identical native tool cache keys across worktrees, restores verified binaries, and evicts corrupt ones', async () => {
        const rootA = makeTempDir('evb-native-wt-a-');
        const rootB = makeTempDir('evb-native-wt-b-');
        const cacheDir = makeTempDir('evb-native-cache-');
        const externalConfig = path.join(makeTempDir('evb-cargo-home-'), 'config.toml');
        writeFileSync(externalConfig, '[net]\noffline = false\n');

        for (const root of [rootA, rootB]) {
            mkdirSync(path.join(root, 'native', 'demo', 'src'), {recursive: true});
            writeFileSync(path.join(root, 'native', 'demo', 'src', 'main.rs'), 'fn main() {}\n');
        }

        const toolchain = {
            cargo: 'cargo 1.85.0',
            rustc: 'rustc 1.85.0',
            target: 'x86_64-unknown-linux-gnu',
        };
        const keyA = await computeNativeToolCacheKey({
            cargoArgs: ['build', '--release'],
            environment: {
                EVB_CARGO_RUSTFLAGS: JSON.stringify([`--remap-path-prefix=${rootA}=/evb-viewer`]),
                RUSTC_WRAPPER: path.join(rootA, 'scripts', 'lib', 'cargo-rustc-wrapper.mjs'),
            },
            nativeBuildId: 'build-id-1',
            projectRoot: rootA,
            sourcePaths: [path.join(rootA, 'native', 'demo', 'src'), externalConfig],
            toolchain,
        });
        const baseOptionsB = {
            cargoArgs: ['build', '--release'],
            environment: {
                EVB_CARGO_RUSTFLAGS: JSON.stringify([`--remap-path-prefix=${rootB}=/evb-viewer`]),
                RUSTC_WRAPPER: path.join(rootB, 'scripts', 'lib', 'cargo-rustc-wrapper.mjs'),
            },
            nativeBuildId: 'build-id-1',
            projectRoot: rootB,
            sourcePaths: [path.join(rootB, 'native', 'demo', 'src'), externalConfig],
            toolchain,
        };
        const keyB = await computeNativeToolCacheKey(baseOptionsB);
        expect(keyA).toBe(keyB);

        // Changing nativeBuildId, cargoArgs, toolchain, or source content must invalidate the key.
        expect(await computeNativeToolCacheKey({...baseOptionsB, nativeBuildId: 'build-id-2'})).not.toBe(keyB);
        expect(await computeNativeToolCacheKey({...baseOptionsB, cargoArgs: ['build', '--release', '--features', 'x']})).not.toBe(keyB);
        expect(await computeNativeToolCacheKey({...baseOptionsB, toolchain: {...toolchain, rustc: 'rustc 1.86.0'}})).not.toBe(keyB);
        writeFileSync(path.join(rootB, 'native', 'demo', 'src', 'main.rs'), 'fn main() { println!("changed"); }\n');
        expect(await computeNativeToolCacheKey(baseOptionsB)).not.toBe(keyB);
        writeFileSync(path.join(rootB, 'native', 'demo', 'src', 'main.rs'), 'fn main() {}\n');

        const payload = Buffer.from('#!/bin/sh\necho ok\n');
        const payloadSha = createHash('sha256').update(payload).digest('hex');
        const planA = {
            binaryName: 'evb-demo',
            destinationPath: path.join(rootA, '.tmp', 'demo', 'linux-x64', 'bin', 'evb-demo'),
            input: {
                fileCount: 2,
                fingerprint: 'fp-a',
            },
            platform: 'linux',
            platformArch: 'linux-x64',
            receiptPath: path.join(rootA, '.tmp', 'demo', 'linux-x64', 'build-receipt.json'),
            tool: {familyId: 'demo'},
        };
        mkdirSync(path.dirname(planA.destinationPath), {recursive: true});
        writeFileSync(planA.destinationPath, payload);
        storeCachedNativeTool({
            cacheDir,
            cacheKey: keyA,
            plan: planA,
            sha256Hex: payloadSha,
        });

        const planB = {
            ...planA,
            destinationPath: path.join(rootB, '.tmp', 'demo', 'linux-x64', 'bin', 'evb-demo'),
            input: {
                fileCount: 2,
                fingerprint: 'fp-b',
            },
            receiptPath: path.join(rootB, '.tmp', 'demo', 'linux-x64', 'build-receipt.json'),
        };
        expect(
            await restoreCachedNativeTool({
                cacheDir,
                cacheKey: keyB,
                plan: planB,
                toolchain,
            }),
        ).toBe(true);
        expect(readFileSync(planB.destinationPath).equals(payload)).toBe(true);
        expect(
            await readValidCargoBuildReceipt({
                binaryPath: planB.destinationPath,
                fingerprint: 'fp-b',
                receiptPath: planB.receiptPath,
            }),
        ).not.toBeNull();

        // Corrupt the cached binary and confirm restore rejects and evicts it.
        const cachedBin = path.join(cacheDir, 'native', 'linux-x64', 'demo', `${keyB}.bin`);
        writeFileSync(cachedBin, 'corrupted-bytes');
        expect(
            await restoreCachedNativeTool({
                cacheDir,
                cacheKey: keyB,
                plan: planB,
                toolchain,
            }),
        ).toBe(false);
        expect(existsSync(cachedBin)).toBe(false);
    });

    it('routes runtime binary cache to ~/.cache/evb-viewer locally and keeps worktree .cache under CI', () => {
        const root = path.resolve('/tmp/evb-project');
        expect(resolveDefaultRuntimeBinaryCacheDirectory(root, {})).toBe(path.join(homedir(), '.cache', 'evb-viewer', 'runtime-binaries'));
        expect(resolveDefaultRuntimeBinaryCacheDirectory(root, {CI: 'true'})).toBe(path.join(root, '.cache', 'runtime-binaries'));
        expect(resolveDefaultRuntimeBinaryCacheDirectory(root, {EVB_LOCAL_ARTIFACT_CACHE: '0'})).toBe(
            path.join(root, '.cache', 'runtime-binaries'),
        );
    });
});
