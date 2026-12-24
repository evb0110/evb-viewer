import { existsSync, mkdirSync, mkdtempSync, readFileSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import path from 'node:path';
import { fileURLToPath, pathToFileURL } from 'node:url';
import { removeTemporaryDirectorySync } from '@tests/helpers/removeTemporaryDirectory';
import { describe, expect, it } from 'vitest';

const repoRoot = fileURLToPath(new URL('../../../', import.meta.url));

interface IBuildFixtureCodecExports {
    buildFixtureCodec: (options?: {
        env?: NodeJS.ProcessEnv;
        root?: string;
        runCommand?: (command: string, args: string[], options?: object) => { error?: Error; status?: number | null };
    }) => Promise<{ binaryPath: string; cacheKey: string; exitCode?: number; status: string }>;
    computeFixtureCodecCacheKey: (root?: string, options?: { arch?: string; platform?: string }) => Promise<string>;
}

const buildFixtureCodecModule = (await import(
    pathToFileURL(path.resolve(repoRoot, 'scripts/build-fixture-codec.mjs')).href
)) as IBuildFixtureCodecExports;

function createMinimalFixtureCodecRepo(root: string, content = 'fn main() {}\n') {
    mkdirSync(path.join(root, 'native', 'evb-raster-io', 'examples'), { recursive: true });
    mkdirSync(path.join(root, 'native', 'scan-primitives', 'src'), { recursive: true });
    writeFileSync(path.join(root, 'native', 'Cargo.toml'), '[workspace]\n');
    writeFileSync(path.join(root, 'native', 'Cargo.lock'), 'version = 4\n');
    writeFileSync(path.join(root, 'rust-toolchain.toml'), '[toolchain]\nchannel = "1.90.0"\n');
    writeFileSync(path.join(root, 'native', 'evb-raster-io', 'examples', 'fixture-codec.rs'), content);
    writeFileSync(path.join(root, 'native', 'scan-primitives', 'src', 'lib.rs'), 'pub fn x() {}\n');
}

describe('build-fixture-codec caching', () => {
    it('reuses a worktree receipt and restores across worktrees from the local artifact cache', async () => {
        const sandbox = mkdtempSync(path.join(tmpdir(), 'evb-fixture-codec-cache-'));
        const worktreeA = path.join(sandbox, 'wt-a');
        const worktreeB = path.join(sandbox, 'wt-b');
        const cacheDir = path.join(sandbox, 'cache');
        const env: NodeJS.ProcessEnv = { ...process.env, EVB_LOCAL_ARTIFACT_CACHE_DIR: cacheDir };
        const binaryName = process.platform === 'win32' ? 'fixture-codec.exe' : 'fixture-codec';

        try {
            createMinimalFixtureCodecRepo(worktreeA);
            createMinimalFixtureCodecRepo(worktreeB);

            let cargoInvocations = 0;
            const fakeCargo = (_command: string, _args: string[], options?: { cwd?: string }) => {
                cargoInvocations += 1;
                const cwd = options?.cwd ?? worktreeA;
                const outDir = path.join(cwd, 'native', 'target', 'test-fast', 'examples');
                mkdirSync(outDir, { recursive: true });
                writeFileSync(path.join(outDir, binaryName), 'FAKE_FIXTURE_CODEC_BINARY');
                return { status: 0 };
            };

            const first = await buildFixtureCodecModule.buildFixtureCodec({ env, root: worktreeA, runCommand: fakeCargo });
            expect(first.status).toBe('built');
            expect(cargoInvocations).toBe(1);
            expect(existsSync(first.binaryPath)).toBe(true);

            // Second run in the same worktree reuses the receipt without invoking cargo.
            const second = await buildFixtureCodecModule.buildFixtureCodec({ env, root: worktreeA, runCommand: fakeCargo });
            expect(second.status).toBe('reused-worktree');
            expect(cargoInvocations).toBe(1);

            // A fresh worktree with identical inputs restores from the local cache without invoking cargo.
            const crossWorktree = await buildFixtureCodecModule.buildFixtureCodec({ env, root: worktreeB, runCommand: fakeCargo });
            expect(crossWorktree.status).toBe('restored-cache');
            expect(cargoInvocations).toBe(1);
            expect(readFileSync(crossWorktree.binaryPath, 'utf8')).toBe('FAKE_FIXTURE_CODEC_BINARY');

            // Editing an input invalidates the cache key and triggers a fresh build.
            writeFileSync(path.join(worktreeB, 'native', 'evb-raster-io', 'examples', 'fixture-codec.rs'), 'fn main() { /* v2 */ }\n');
            const rebuilt = await buildFixtureCodecModule.buildFixtureCodec({ env, root: worktreeB, runCommand: fakeCargo });
            expect(rebuilt.status).toBe('built');
            expect(rebuilt.cacheKey).not.toBe(first.cacheKey);
            expect(cargoInvocations).toBe(2);

            // Builds from other worktrees must not evict inputs that an older branch still uses.
            for (let version = 3; version <= 10; version += 1) {
                writeFileSync(
                    path.join(worktreeB, 'native', 'evb-raster-io', 'examples', 'fixture-codec.rs'),
                    `fn main() { /* v${version} */ }\n`,
                );
                const other = await buildFixtureCodecModule.buildFixtureCodec({ env, root: worktreeB, runCommand: fakeCargo });
                expect(other.status).toBe('built');
            }
            const olderBranch = path.join(sandbox, 'wt-older');
            createMinimalFixtureCodecRepo(olderBranch);
            const restored = await buildFixtureCodecModule.buildFixtureCodec({ env, root: olderBranch, runCommand: fakeCargo });
            expect(restored.status).toBe('restored-cache');
        } finally {
            removeTemporaryDirectorySync(sandbox);
        }
    });
});
