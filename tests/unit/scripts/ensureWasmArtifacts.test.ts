import {createHash} from 'node:crypto';
import {existsSync, mkdirSync, mkdtempSync, readFileSync, rmSync, symlinkSync, writeFileSync} from 'node:fs';
import {tmpdir} from 'node:os';
import path from 'node:path';
import {afterEach, describe, expect, it, vi} from 'vitest';
import {stageWasmArtifact} from '@scripts/build-wasm-tool.mjs';
import {readDesktopWasmPins} from '@scripts/desktopWasmManifest.mjs';
import type {IWasmArtifact} from '@scripts/wasm-artifacts.mjs';
import {getPrebuiltWasmPublicPaths, PREBUILT_WASM_FILES, WASM_ARTIFACTS} from '@scripts/wasm-artifacts.mjs';
import {
    computeWasmCacheKey,
    ensureWasmArtifacts,
    findWasmArtifactsToBuild,
    partitionWasmBuildLanes,
    restoreCachedWasmArtifact,
    storeCachedWasmArtifact,
} from '@scripts/ensure-wasm-artifacts.mjs';
import {VERIFIED_WASM_RECEIPT} from '@scripts/wasm-transfer.mjs';

const {fakeBytes} = vi.hoisted(() => ({fakeBytes: (label: string) => `fake bytes of ${label}`}));

// Pin each prebuilt file to small stand-in bytes, so the test does not need the real engines on disk.
vi.mock('@scripts/wasm-artifacts.mjs', async (importOriginal) => {
    const original = await importOriginal<typeof import('@scripts/wasm-artifacts.mjs')>();
    const {createHash} = await import('node:crypto');
    return {
        ...original,
        PREBUILT_WASM_FILES: original.PREBUILT_WASM_FILES.map((file) => ({
            ...file,
            bytes: Buffer.byteLength(fakeBytes(file.label)),
            sha256: createHash('sha256').update(fakeBytes(file.label)).digest('hex'),
        })),
    };
});

const tempRoots: string[] = [];

function writeFixtureFile(root: string, relativePath: string, content: string | Uint8Array) {
    const file = path.join(root, relativePath);
    mkdirSync(path.dirname(file), {recursive: true});
    writeFileSync(file, content);
}

afterEach(() => {
    vi.unstubAllEnvs();
    vi.unstubAllGlobals();
    for (const root of tempRoots.splice(0)) {
        rmSync(root, {force: true, recursive: true});
    }
});

describe('ensure-wasm-artifacts prebuilt staleness', () => {
    it('stages and restores valid WASM, and preserves it when a new build or cache entry drifts', async () => {
        const sharedCacheDir = mkdtempSync(path.join(tmpdir(), 'evb-built-wasm-cache-'));
        const rootA = mkdtempSync(path.join(tmpdir(), 'evb-built-wasm-a-'));
        const rootB = mkdtempSync(path.join(tmpdir(), 'evb-built-wasm-b-'));
        tempRoots.push(sharedCacheDir, rootA, rootB);

        // A module exporting memory and ping: (i32) -> ().
        const header = [0x00, 0x61, 0x73, 0x6d, 0x01, 0x00, 0x00, 0x00];
        const pingModule = (paramCode: number) =>
            Uint8Array.from([
                ...header,
                1,
                5,
                1,
                0x60,
                1,
                paramCode,
                0, // type
                3,
                2,
                1,
                0, // function
                5,
                3,
                1,
                0,
                1, // memory
                7,
                17,
                2,
                4,
                ...Buffer.from('ping'),
                0,
                0,
                6,
                ...Buffer.from('memory'),
                2,
                0, // exports
                10,
                4,
                1,
                2,
                0,
                0x0b, // code
            ]);
        const minimalWasm = pingModule(0x7f);
        const driftedWasm = pingModule(0x7e);
        const artifact: IWasmArtifact = {
            abi: {
                exports: {memory: {kind: 'memory'}, ping: {kind: 'func', params: ['i32'], results: []}},
                imports: [],
                memory: {direction: 'defined', shared: false, memory64: false},
            },
            builtFileName: 'demo.wasm',
            crateName: 'demo',
            id: 'demo-wasm',
            label: 'Demo WASM',
            lowerBulkMemory: false,
            manifestPath: 'native/demo/Cargo.toml',
            packageName: 'demo',
            publicRelativePath: 'public/wasm/demo.wasm',
            requiredExports: ['memory', 'ping'],
            rustTarget: 'wasm32-unknown-unknown',
            rustflags: [],
        };

        writeFixtureFile(rootB, artifact.manifestPath, '[package]\nname = "demo"\n');
        const cargoOutput = path.join(rootA, artifact.builtFileName);
        const stagedPath = path.join(rootA, artifact.publicRelativePath);
        writeFileSync(cargoOutput, minimalWasm);
        await stageWasmArtifact(cargoOutput, artifact, stagedPath);
        writeFileSync(cargoOutput, driftedWasm);
        await expect(stageWasmArtifact(cargoOutput, artifact, stagedPath)).rejects.toThrow(
            'export "ping" signature expected (i32) -> (), got (i64) -> ()',
        );
        expect(readFileSync(stagedPath).equals(minimalWasm)).toBe(true);
        const sha256 = createHash('sha256').update(minimalWasm).digest('hex');
        const cacheOptions = {
            artifact,
            cacheDir: sharedCacheDir,
            cacheKey: 'key-1',
            root: rootB,
        };
        storeCachedWasmArtifact({
            ...cacheOptions,
            bytes: minimalWasm,
            sha256,
        });

        expect(restoreCachedWasmArtifact(cacheOptions)).toBe(sha256);
        expect(readFileSync(path.join(rootB, artifact.publicRelativePath)).equals(Buffer.from(minimalWasm))).toBe(true);

        // A different valid module with the same exports must still be evicted.
        const cachedPath = path.join(sharedCacheDir, 'wasm', 'built', artifact.id, 'key-1.wasm');
        writeFileSync(cachedPath, Buffer.concat([minimalWasm, Buffer.from([0, 1, 0])]));
        expect(restoreCachedWasmArtifact(cacheOptions)).toBeNull();
        expect(existsSync(cachedPath)).toBe(false);

        // An intact digest does not replace compiled ABI validation.
        storeCachedWasmArtifact({
            ...cacheOptions,
            bytes: driftedWasm,
            sha256: createHash('sha256').update(driftedWasm).digest('hex'),
        });
        expect(restoreCachedWasmArtifact(cacheOptions)).toBeNull();
        expect(existsSync(cachedPath)).toBe(false);
        expect(readFileSync(path.join(rootB, artifact.publicRelativePath)).equals(minimalWasm)).toBe(true);
    });

    it('fails fast with an actionable message in --restore-only mode when cache misses', async () => {
        const emptyCacheDir = mkdtempSync(path.join(tmpdir(), 'evb-empty-wasm-cache-'));
        const tempWorktree = mkdtempSync(path.join(tmpdir(), 'evb-restore-only-wt-'));
        tempRoots.push(emptyCacheDir, tempWorktree);

        for (const rel of ['native', 'packages', 'scripts', 'public/fonts', 'public/pdf']) {
            const target = path.join(process.cwd(), rel);
            const dest = path.join(tempWorktree, rel);
            mkdirSync(path.dirname(dest), {recursive: true});
            symlinkSync(target, dest);
        }
        for (const file of PREBUILT_WASM_FILES) {
            const bytes = fakeBytes(file.label);
            writeFixtureFile(tempWorktree, path.join('.cache', 'prebuilt-wasm', file.sha256), bytes);
            for (const publicPath of getPrebuiltWasmPublicPaths(file)) {
                writeFixtureFile(tempWorktree, publicPath, bytes);
            }
        }

        const cacheMissEnv: NodeJS.ProcessEnv = {...process.env, EVB_LOCAL_ARTIFACT_CACHE_DIR: emptyCacheDir};
        delete cacheMissEnv.EVB_CONSUME_WASM_TRANSFER;
        const staleReceipt = JSON.stringify({
            schemaVersion: 1,
            files: [{path: 'public/wasm/evb-pdf-page-ops.wasm', sha256: '0'.repeat(64)}],
        });
        writeFixtureFile(tempWorktree, VERIFIED_WASM_RECEIPT, staleReceipt);

        await expect(
            ensureWasmArtifacts({
                env: cacheMissEnv,
                restoreOnly: true,
                root: tempWorktree,
            }),
        ).rejects.toThrow(/WASM cache miss in --restore-only mode for:/u);
        expect(existsSync(path.join(tempWorktree, VERIFIED_WASM_RECEIPT))).toBe(true);

        const {spawnSync} = await import('node:child_process');
        const scriptPath = path.resolve(process.cwd(), 'scripts/ensure-wasm-artifacts.mjs');
        const result = spawnSync(process.execPath, [scriptPath, '--restore-only'], {
            cwd: process.cwd(),
            encoding: 'utf8',
            env: {
                ...process.env,
                EVB_LOCAL_ARTIFACT_CACHE_DIR: emptyCacheDir,
            },
        });
        // On a worktree that already has current staged WASM files, --restore-only exits 0 cleanly without building.
        expect(result.status, result.stderr).toBe(0);
    });

    it('clears a stale verified WASM transfer receipt when local staging restores or verifies artifacts', async () => {
        const localCacheDir = mkdtempSync(path.join(tmpdir(), 'evb-local-wasm-cache-'));
        const tempWorktree = mkdtempSync(path.join(tmpdir(), 'evb-stale-transfer-wt-'));
        tempRoots.push(localCacheDir, tempWorktree);

        for (const rel of ['native', 'packages', 'scripts', 'public/fonts', 'public/pdf']) {
            const target = path.join(process.cwd(), rel);
            const dest = path.join(tempWorktree, rel);
            mkdirSync(path.dirname(dest), {recursive: true});
            symlinkSync(target, dest);
        }
        for (const file of PREBUILT_WASM_FILES) {
            const bytes = fakeBytes(file.label);
            writeFixtureFile(tempWorktree, path.join('.cache', 'prebuilt-wasm', file.sha256), bytes);
            for (const publicPath of getPrebuiltWasmPublicPaths(file)) {
                writeFixtureFile(tempWorktree, publicPath, bytes);
            }
        }

        vi.stubEnv('EVB_CONSUME_WASM_TRANSFER', undefined);
        const localEnv: NodeJS.ProcessEnv = {...process.env, EVB_LOCAL_ARTIFACT_CACHE_DIR: localCacheDir};
        delete localEnv.EVB_CONSUME_WASM_TRANSFER;

        const expectedSha256ById = new Map<string, string>();
        for (const artifact of WASM_ARTIFACTS) {
            const bytes = readFileSync(path.join(process.cwd(), artifact.publicRelativePath));
            const sha256 = createHash('sha256').update(bytes).digest('hex');
            expectedSha256ById.set(artifact.id, sha256);
            storeCachedWasmArtifact({
                artifact,
                bytes,
                cacheDir: localCacheDir,
                cacheKey: computeWasmCacheKey(tempWorktree, artifact, localEnv),
                sha256,
            });
        }

        const staleTransferReceipt = JSON.stringify({
            schemaVersion: 1,
            files: [{path: 'public/wasm/evb-pdf-page-ops.wasm', sha256: '0'.repeat(64)}],
        });
        writeFixtureFile(tempWorktree, VERIFIED_WASM_RECEIPT, staleTransferReceipt);

        // Case 1: restoring stale artifacts from the local cache invalidates the stale transfer receipt.
        expect(readDesktopWasmPins(tempWorktree)['page-ops']).toBe('0'.repeat(64));
        await ensureWasmArtifacts({
            env: localEnv,
            restoreOnly: true,
            root: tempWorktree,
        });
        expect(existsSync(path.join(tempWorktree, VERIFIED_WASM_RECEIPT))).toBe(false);
        expect(readDesktopWasmPins(tempWorktree)['page-ops']).toBe(expectedSha256ById.get('pdf-page-ops'));
        expect(
            createHash('sha256')
                .update(readFileSync(path.join(tempWorktree, 'public/wasm/evb-pdf-page-ops.wasm')))
                .digest('hex'),
        ).toBe(expectedSha256ById.get('pdf-page-ops'));

        // Case 2: a leftover transfer receipt on an already-current local checkout is also cleared.
        writeFixtureFile(tempWorktree, VERIFIED_WASM_RECEIPT, staleTransferReceipt);
        expect(readDesktopWasmPins(tempWorktree)['page-ops']).toBe('0'.repeat(64));

        await ensureWasmArtifacts({
            env: localEnv,
            restoreOnly: true,
            root: tempWorktree,
        });
        expect(existsSync(path.join(tempWorktree, VERIFIED_WASM_RECEIPT))).toBe(false);
        expect(readDesktopWasmPins(tempWorktree)['page-ops']).toBe(expectedSha256ById.get('pdf-page-ops'));
    });

    it('selects every Cargo WASM artifact under --rebuild-all and skips the local cache restore', async () => {
        const localCacheDir = mkdtempSync(path.join(tmpdir(), 'evb-rebuild-all-cache-'));
        const tempWorktree = mkdtempSync(path.join(tmpdir(), 'evb-rebuild-all-wt-'));
        tempRoots.push(localCacheDir, tempWorktree);

        for (const rel of ['native', 'packages', 'scripts', 'public/fonts', 'public/pdf']) {
            const dest = path.join(tempWorktree, rel);
            mkdirSync(path.dirname(dest), {recursive: true});
            symlinkSync(path.join(process.cwd(), rel), dest);
        }
        for (const file of PREBUILT_WASM_FILES) {
            const bytes = fakeBytes(file.label);
            writeFixtureFile(tempWorktree, path.join('.cache', 'prebuilt-wasm', file.sha256), bytes);
            for (const publicPath of getPrebuiltWasmPublicPaths(file)) {
                writeFixtureFile(tempWorktree, publicPath, bytes);
            }
        }
        const localEnv: NodeJS.ProcessEnv = {...process.env, EVB_LOCAL_ARTIFACT_CACHE_DIR: localCacheDir};
        delete localEnv.EVB_CONSUME_WASM_TRANSFER;
        for (const artifact of WASM_ARTIFACTS) {
            const bytes = readFileSync(path.join(process.cwd(), artifact.publicRelativePath));
            storeCachedWasmArtifact({
                artifact,
                bytes,
                cacheDir: localCacheDir,
                cacheKey: computeWasmCacheKey(tempWorktree, artifact, localEnv),
                sha256: createHash('sha256').update(bytes).digest('hex'),
            });
        }
        await ensureWasmArtifacts({env: localEnv, restoreOnly: true, root: tempWorktree});
        expect(findWasmArtifactsToBuild(tempWorktree, {env: localEnv})).toEqual([]);

        const allIds = WASM_ARTIFACTS.map(({id}) => id);
        expect(findWasmArtifactsToBuild(tempWorktree, {env: localEnv, rebuildAll: true}).map(({artifact}) => artifact.id)).toEqual(allIds);
        // The cache holds every artifact, so only skipping the restore leaves all of them to build.
        const missing = WASM_ARTIFACTS.map(({label}) => label).join(', ');
        await expect(ensureWasmArtifacts({env: localEnv, rebuildAll: true, restoreOnly: true, root: tempWorktree})).rejects.toThrow(
            `WASM cache miss in --restore-only mode for: ${missing}.`,
        );
    });
});

describe('ensure-wasm-artifacts build lanes', () => {
    const entry = (id: string) => ({artifact: WASM_ARTIFACTS.find((artifact) => artifact.id === id)!});

    it('builds each Cargo target directory in its own lane and batches artifacts that share flags', () => {
        const root = '/repo';
        const lanes = partitionWasmBuildLanes(
            ['pdf-image-combine-host', 'pdf-page-ops', 'pdf-search', 'evb-raster-io', 'scan-cleanup', 'scan-cleanup-threads'].map(entry),
            {defaultTargetDirectory: '/repo/native/target', root},
        );
        expect(
            lanes.map(({groups, targetDirectory}) => [targetDirectory, groups.map((group) => group.map(({artifact}) => artifact.id))]),
        ).toEqual([
            ['/repo/native/target/wasm-host', [['pdf-image-combine-host']]],
            ['/repo/native/target', [['pdf-page-ops', 'pdf-search', 'scan-cleanup'], ['evb-raster-io']]],
            ['/repo/native/target/wasm-threads', [['scan-cleanup-threads']]],
        ]);
    });

    it('shares a lane when an explicit target directory resolves to the default one', () => {
        const explicit = {artifact: {...entry('evb-raster-io').artifact, cargoTargetDir: 'native/target'}};
        const lanes = partitionWasmBuildLanes([entry('pdf-search'), explicit], {
            defaultTargetDirectory: '/repo/native/target',
            root: '/repo',
        });
        expect(lanes).toEqual([{groups: [[entry('pdf-search')], [explicit]], targetDirectory: '/repo/native/target'}]);
    });

    it('needs the default target directory only for artifacts without their own', () => {
        expect(partitionWasmBuildLanes([entry('scan-cleanup-threads')], {defaultTargetDirectory: null, root: '/repo'})).toEqual([
            {groups: [[entry('scan-cleanup-threads')]], targetDirectory: '/repo/native/target/wasm-threads'},
        ]);
        expect(() => partitionWasmBuildLanes([entry('scan-cleanup')], {defaultTargetDirectory: null, root: '/repo'})).toThrow(
            'No Cargo target directory for Scan cleanup WASM',
        );
    });
});
