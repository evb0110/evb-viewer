import { createHash } from 'node:crypto';
import { existsSync, mkdirSync, mkdtempSync, readFileSync, rmSync, statSync, symlinkSync, utimesSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import path from 'node:path';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { ArtifactCacheMissError } from '@scripts/lib/local-artifact-cache.mjs';
import { stageWasmArtifact } from '@scripts/build-wasm-tool.mjs';
import { readDesktopWasmPins } from '@scripts/desktopWasmManifest.mjs';
import type { IWasmArtifact } from '@scripts/wasm-artifacts.mjs';
import { getPrebuiltWasmPublicPaths, PREBUILT_WASM_FILES, WASM_ARTIFACTS } from '@scripts/wasm-artifacts.mjs';
import {
    computeWasmCacheKey,
    ensureWasmArtifacts,
    findWasmArtifactsToBuild,
    parseEnsureWasmArgs,
    partitionWasmBuildLanes,
    resolveWasmLaneConcurrency,
    restoreCachedWasmArtifact,
    storeCachedWasmArtifact,
    WASM_LOCAL_CACHE_KEEP_COUNT,
} from '@scripts/ensure-wasm-artifacts.mjs';
import { readStagedBrowserWasmCohorts, stageBrowserWasmCohorts } from '@scripts/stage-browser-wasm.mjs';
import { VERIFIED_WASM_RECEIPT } from '@scripts/wasm-transfer.mjs';
import { readWasmStageRecords, wasmStageRecordsPath } from '../../../packages/node-runtime/wasmStageRecords.mjs';

const { fakeBytes } = vi.hoisted(() => ({ fakeBytes: (label: string) => `fake bytes of ${label}` }));

// Pin each prebuilt file to small stand-in bytes, so the test does not need the real engines on disk.
vi.mock('@scripts/wasm-artifacts.mjs', async (importOriginal) => {
    const original = await importOriginal<typeof import('@scripts/wasm-artifacts.mjs')>();
    const { createHash } = await import('node:crypto');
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
    mkdirSync(path.dirname(file), { recursive: true });
    writeFileSync(file, content);
}

afterEach(() => {
    vi.unstubAllEnvs();
    vi.unstubAllGlobals();
    for (const root of tempRoots.splice(0)) {
        rmSync(root, { force: true, recursive: true });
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
                exports: { memory: { kind: 'memory' }, ping: { kind: 'func', params: ['i32'], results: [] } },
                imports: [],
                memory: { direction: 'defined', shared: false, memory64: false },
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

        // Missing companion `.sha256` (e.g. concurrent writer in progress) returns a miss without deleting `.wasm`.
        const digestPath = path.join(sharedCacheDir, 'wasm', 'built', artifact.id, 'key-1.sha256');
        writeFileSync(cachedPath, minimalWasm);
        rmSync(digestPath, { force: true });
        expect(restoreCachedWasmArtifact(cacheOptions)).toBeNull();
        expect(existsSync(cachedPath)).toBe(true);
    });

    it('leaves current browser WASM alone and repairs same-size damage in the last block', async () => {
        const tempWorktree = mkdtempSync(path.join(tmpdir(), 'evb-stage-cohorts-idempotent-'));
        tempRoots.push(tempWorktree);

        for (const file of PREBUILT_WASM_FILES) {
            const bytes = fakeBytes(file.label);
            for (const publicPath of getPrebuiltWasmPublicPaths(file)) {
                writeFixtureFile(tempWorktree, publicPath, bytes);
            }
        }
        for (const artifact of WASM_ARTIFACTS) {
            writeFixtureFile(tempWorktree, artifact.publicRelativePath, `wasm-${artifact.id}`);
        }

        const source = WASM_ARTIFACTS[0]!.publicRelativePath;
        const bytes = Buffer.alloc(1024 * 1024 + 7, 42);
        writeFixtureFile(tempWorktree, source, bytes);
        stageBrowserWasmCohorts(tempWorktree);
        const byContentDir = path.join(tempWorktree, 'public', 'wasm', 'by-content');
        const mapFile = path.join(tempWorktree, 'app', 'platform', 'browser', 'browserWasmAssets.generated.json');
        const dirInodeBefore = statSync(byContentDir).ino;
        const mapMtimeBefore = statSync(mapFile).mtimeMs;

        stageBrowserWasmCohorts(tempWorktree);
        expect(statSync(byContentDir).ino).toBe(dirInodeBefore);
        expect(statSync(mapFile).mtimeMs).toBe(mapMtimeBefore);

        // Damage only the tail of a multi-block member, without changing its length.
        const member = readStagedBrowserWasmCohorts(tempWorktree)
            .flatMap(({ members }) => members)
            .find((entry) => entry.sourcePath === source)!;
        expect(member.sha256).toBe(createHash('sha256').update(bytes).digest('hex'));
        const staged = path.join(tempWorktree, 'public', member.key);
        const damaged = Buffer.from(bytes);
        damaged[damaged.length - 1] = 0;
        writeFileSync(staged, damaged);
        stageBrowserWasmCohorts(tempWorktree);
        expect(readFileSync(staged).equals(bytes)).toBe(true);
    });

    it('fails fast with an actionable message in --restore-only mode when cache misses', async () => {
        const emptyCacheDir = mkdtempSync(path.join(tmpdir(), 'evb-empty-wasm-cache-'));
        const tempWorktree = mkdtempSync(path.join(tmpdir(), 'evb-restore-only-wt-'));
        tempRoots.push(emptyCacheDir, tempWorktree);

        for (const rel of ['native', 'packages', 'scripts', 'public/fonts']) {
            const target = path.join(process.cwd(), rel);
            const dest = path.join(tempWorktree, rel);
            mkdirSync(path.dirname(dest), { recursive: true });
            symlinkSync(target, dest);
        }
        for (const file of PREBUILT_WASM_FILES) {
            const bytes = fakeBytes(file.label);
            writeFixtureFile(tempWorktree, path.join('.cache', 'prebuilt-wasm', file.sha256), bytes);
            for (const publicPath of getPrebuiltWasmPublicPaths(file)) {
                writeFixtureFile(tempWorktree, publicPath, bytes);
            }
        }

        const cacheMissEnv: NodeJS.ProcessEnv = { ...process.env, EVB_LOCAL_ARTIFACT_CACHE_DIR: emptyCacheDir };
        delete cacheMissEnv.EVB_CONSUME_WASM_TRANSFER;
        const staleReceipt = JSON.stringify({
            schemaVersion: 1,
            files: [{ path: 'public/wasm/evb-pdf-search.wasm', sha256: '0'.repeat(64) }],
        });
        writeFixtureFile(tempWorktree, VERIFIED_WASM_RECEIPT, staleReceipt);

        await expect(
            ensureWasmArtifacts({
                env: cacheMissEnv,
                restoreOnly: true,
                root: tempWorktree,
            }),
        ).rejects.toThrow(ArtifactCacheMissError);
        expect(existsSync(path.join(tempWorktree, VERIFIED_WASM_RECEIPT))).toBe(true);
    });

    it('clears a stale verified WASM transfer receipt when local staging restores or verifies artifacts', async () => {
        const localCacheDir = mkdtempSync(path.join(tmpdir(), 'evb-local-wasm-cache-'));
        const tempWorktree = mkdtempSync(path.join(tmpdir(), 'evb-stale-transfer-wt-'));
        tempRoots.push(localCacheDir, tempWorktree);

        for (const rel of ['native', 'packages', 'scripts', 'public/fonts']) {
            const target = path.join(process.cwd(), rel);
            const dest = path.join(tempWorktree, rel);
            mkdirSync(path.dirname(dest), { recursive: true });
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
        const localEnv: NodeJS.ProcessEnv = { ...process.env, EVB_LOCAL_ARTIFACT_CACHE_DIR: localCacheDir };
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
            files: [
                { path: 'public/wasm/evb-pdf-search.wasm', sha256: '0'.repeat(64) },
                { path: 'public/wasm/evb-djvu.wasm', sha256: '0'.repeat(64) },
            ],
        });
        writeFixtureFile(tempWorktree, VERIFIED_WASM_RECEIPT, staleTransferReceipt);

        // Case 1: restoring stale artifacts from the local cache invalidates the stale transfer receipt.
        expect(readDesktopWasmPins(tempWorktree)['pdf-search']).toBe('0'.repeat(64));
        expect(readDesktopWasmPins(tempWorktree).djvu).toBe('0'.repeat(64));
        await ensureWasmArtifacts({
            env: localEnv,
            restoreOnly: true,
            root: tempWorktree,
        });
        expect(existsSync(path.join(tempWorktree, VERIFIED_WASM_RECEIPT))).toBe(false);
        expect(readDesktopWasmPins(tempWorktree)['pdf-search']).toBe(expectedSha256ById.get('pdf-search'));
        expect(readDesktopWasmPins(tempWorktree).djvu).toBe(expectedSha256ById.get('djvu'));
        expect(
            createHash('sha256')
                .update(readFileSync(path.join(tempWorktree, 'public/wasm/evb-pdf-search.wasm')))
                .digest('hex'),
        ).toBe(expectedSha256ById.get('pdf-search'));

        // Already-current files must also pass restore-only with an empty cache.
        rmSync(localCacheDir, { recursive: true });
        writeFixtureFile(tempWorktree, VERIFIED_WASM_RECEIPT, staleTransferReceipt);
        expect(readDesktopWasmPins(tempWorktree)['pdf-search']).toBe('0'.repeat(64));

        await ensureWasmArtifacts({
            env: localEnv,
            restoreOnly: true,
            root: tempWorktree,
        });
        expect(existsSync(path.join(tempWorktree, VERIFIED_WASM_RECEIPT))).toBe(false);
        expect(readDesktopWasmPins(tempWorktree)['pdf-search']).toBe(expectedSha256ById.get('pdf-search'));
        expect(readDesktopWasmPins(tempWorktree).djvu).toBe(expectedSha256ById.get('djvu'));

        // Even a matching stage record cannot make an incompatible binary current.
        const records = readWasmStageRecords(tempWorktree);
        const bad = Buffer.from('incompatible');
        const artifact = WASM_ARTIFACTS[0]!;
        const previous = records[artifact.id]!;
        records[artifact.id] = { ...previous, sha256: createHash('sha256').update(bad).digest('hex') };
        writeFileSync(wasmStageRecordsPath(tempWorktree), JSON.stringify(records));
        writeFixtureFile(tempWorktree, artifact.publicRelativePath, bad);
        await expect(ensureWasmArtifacts({ env: localEnv, root: tempWorktree, restoreOnly: true })).rejects.toThrow(
            'expected a valid supported WASM binary',
        );
    });

    it('selects every Cargo WASM artifact under --rebuild-all and skips the local cache restore', async () => {
        const localCacheDir = mkdtempSync(path.join(tmpdir(), 'evb-rebuild-all-cache-'));
        const tempWorktree = mkdtempSync(path.join(tmpdir(), 'evb-rebuild-all-wt-'));
        tempRoots.push(localCacheDir, tempWorktree);

        for (const rel of ['native', 'packages', 'scripts', 'public/fonts']) {
            const dest = path.join(tempWorktree, rel);
            mkdirSync(path.dirname(dest), { recursive: true });
            symlinkSync(path.join(process.cwd(), rel), dest);
        }
        for (const file of PREBUILT_WASM_FILES) {
            const bytes = fakeBytes(file.label);
            writeFixtureFile(tempWorktree, path.join('.cache', 'prebuilt-wasm', file.sha256), bytes);
            for (const publicPath of getPrebuiltWasmPublicPaths(file)) {
                writeFixtureFile(tempWorktree, publicPath, bytes);
            }
        }
        const localEnv: NodeJS.ProcessEnv = { ...process.env, EVB_LOCAL_ARTIFACT_CACHE_DIR: localCacheDir };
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
        await ensureWasmArtifacts({ env: localEnv, restoreOnly: true, root: tempWorktree });
        expect(findWasmArtifactsToBuild(tempWorktree, { env: localEnv })).toEqual([]);

        const allIds = WASM_ARTIFACTS.map(({ id }) => id);
        expect(findWasmArtifactsToBuild(tempWorktree, { env: localEnv, rebuildAll: true }).map(({ artifact }) => artifact.id)).toEqual(
            allIds,
        );
        // The cache holds every artifact, so only skipping the restore leaves all of them to build.
        const missing = WASM_ARTIFACTS.map(({ label }) => label).join(', ');
        await expect(ensureWasmArtifacts({ env: localEnv, rebuildAll: true, restoreOnly: true, root: tempWorktree })).rejects.toThrow(
            `WASM cache miss in --restore-only mode for: ${missing}.`,
        );
    });
});

describe('ensure-wasm-artifacts build lanes', () => {
    const entry = (id: string) => ({ artifact: WASM_ARTIFACTS.find((artifact) => artifact.id === id)! });

    it('builds each Cargo target directory in its own lane and batches artifacts that share flags', () => {
        const root = '/repo';
        const lanes = partitionWasmBuildLanes(['djvu', 'evb-engine', 'evb-engine-threads', 'pdf-search'].map(entry), {
            defaultTargetDirectory: '/repo/native/target',
            root,
        });
        expect(
            lanes.map(({ groups, targetDirectory }) => [targetDirectory, groups.map((group) => group.map(({ artifact }) => artifact.id))]),
        ).toEqual([
            ['/repo/native/target', [['djvu'], ['evb-engine', 'pdf-search']]],
            ['/repo/native/target/wasm-threads', [['evb-engine-threads']]],
        ]);
    });

    it('shares a lane when an explicit target directory resolves to the default one', () => {
        const explicit = { artifact: { ...entry('djvu').artifact, cargoTargetDir: 'native/target' } };
        const lanes = partitionWasmBuildLanes([entry('pdf-search'), explicit], {
            defaultTargetDirectory: '/repo/native/target',
            root: '/repo',
        });
        expect(lanes).toEqual([{ groups: [[entry('pdf-search')], [explicit]], targetDirectory: '/repo/native/target' }]);
    });

    it('needs the default target directory only for artifacts without their own', () => {
        expect(partitionWasmBuildLanes([entry('evb-engine-threads')], { defaultTargetDirectory: null, root: '/repo' })).toEqual([
            { groups: [[entry('evb-engine-threads')]], targetDirectory: '/repo/native/target/wasm-threads' },
        ]);
        expect(() => partitionWasmBuildLanes([entry('evb-engine')], { defaultTargetDirectory: null, root: '/repo' })).toThrow(
            'No Cargo target directory for Document engine WASM',
        );
    });

    it('splits Cargo jobs across parallel WASM lanes without oversubscribing and serializes single-job hosts', () => {
        expect(resolveWasmLaneConcurrency(2, { env: {}, budget: { cargoBuildJobs: null, cpuCount: 10 } })).toEqual({
            parallel: true,
            jobsPerLane: 5,
        });
        expect(resolveWasmLaneConcurrency(2, { env: {}, budget: { cargoBuildJobs: 4, cpuCount: 8 } })).toEqual({
            parallel: true,
            jobsPerLane: 2,
        });
        expect(resolveWasmLaneConcurrency(2, { env: {}, budget: { cargoBuildJobs: 1, cpuCount: 4 } })).toEqual({
            parallel: false,
            jobsPerLane: 1,
        });
        expect(resolveWasmLaneConcurrency(2, { env: { CARGO_BUILD_JOBS: '6' }, budget: { cargoBuildJobs: 4, cpuCount: 8 } })).toEqual({
            parallel: true,
            jobsPerLane: null,
        });
        expect(resolveWasmLaneConcurrency(1, { env: {}, budget: { cargoBuildJobs: 3, cpuCount: 8 } })).toEqual({
            parallel: false,
            jobsPerLane: 3,
        });
    });

    it('treats booked Cargo workers as a total shared by both WASM target directories', () => {
        const budget = { cargoBuildJobs: null, cpuCount: 16 };
        const booked = (jobs: string) => ({ AGENT_ENV_BOOKED: '1', CARGO_BUILD_JOBS: jobs });
        expect(resolveWasmLaneConcurrency(2, { env: booked('1'), budget })).toEqual({ parallel: false, jobsPerLane: 1 });
        expect(resolveWasmLaneConcurrency(2, { env: booked('4'), budget })).toEqual({ parallel: true, jobsPerLane: 2 });
        expect(resolveWasmLaneConcurrency(2, { env: booked('8'), budget: { ...budget, cargoBuildJobs: 3 } })).toEqual({
            parallel: true,
            jobsPerLane: 1,
        });
        expect(resolveWasmLaneConcurrency(1, { env: booked('4'), budget })).toEqual({ parallel: false, jobsPerLane: null });
    });

    it('accepts supported ensure-wasm-artifacts flags and rejects unknown or retired flags', () => {
        expect(parseEnsureWasmArgs([])).toEqual({ rebuildAll: false, restoreOnly: false });
        expect(parseEnsureWasmArgs(['--rebuild-all', '--restore-only'])).toEqual({ rebuildAll: true, restoreOnly: true });
        expect(parseEnsureWasmArgs(['--part=threads'])).toMatchObject({ part: 'threads' });
        expect(() => parseEnsureWasmArgs(['--part=other'])).toThrow('Unsupported ensure-wasm-artifacts option(s): --part=other');
        expect(() => parseEnsureWasmArgs(['--browser-only'])).toThrow('Unsupported ensure-wasm-artifacts option(s): --browser-only');
    });
});

describe('local WASM cache retention', () => {
    it('refreshes cached WASM mtime on restore so active entries survive pruning up to keepCount', () => {
        const sharedCacheDir = mkdtempSync(path.join(tmpdir(), 'evb-lru-wasm-cache-'));
        const root = mkdtempSync(path.join(tmpdir(), 'evb-lru-wasm-root-'));
        tempRoots.push(sharedCacheDir, root);

        const minimalWasm = Uint8Array.from([
            0x00,
            0x61,
            0x73,
            0x6d,
            0x01,
            0x00,
            0x00,
            0x00,
            1,
            5,
            1,
            0x60,
            1,
            0x7f,
            0,
            3,
            2,
            1,
            0,
            5,
            3,
            1,
            0,
            1,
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
            0,
            10,
            4,
            1,
            2,
            0,
            0x0b,
        ]);
        const sha256 = createHash('sha256').update(minimalWasm).digest('hex');
        const artifact: IWasmArtifact = {
            abi: {
                exports: { memory: { kind: 'memory' }, ping: { kind: 'func', params: ['i32'], results: [] } },
                imports: [],
                memory: { direction: 'defined', shared: false, memory64: false },
            },
            builtFileName: 'demo.wasm',
            crateName: 'demo',
            id: 'demo-lru-wasm',
            label: 'Demo LRU WASM',
            lowerBulkMemory: false,
            manifestPath: 'native/demo/Cargo.toml',
            packageName: 'demo',
            publicRelativePath: 'public/wasm/demo.wasm',
            requiredExports: ['memory', 'ping'],
            rustTarget: 'wasm32-unknown-unknown',
            rustflags: [],
        };
        writeFixtureFile(root, artifact.manifestPath, '[package]\nname = "demo"\n');

        const artifactDir = path.join(sharedCacheDir, 'wasm', 'built', artifact.id);
        const totalInitial = WASM_LOCAL_CACHE_KEEP_COUNT;
        const baseTimeSec = Math.floor(Date.now() / 1000) - 3600;
        for (let index = 0; index < totalInitial; index += 1) {
            const key = `key-${index}`;
            storeCachedWasmArtifact({
                artifact,
                bytes: minimalWasm,
                cacheDir: sharedCacheDir,
                cacheKey: key,
                sha256,
            });
            const mtime = new Date((baseTimeSec + index * 10) * 1000);
            utimesSync(path.join(artifactDir, `${key}.wasm`), mtime, mtime);
        }

        // Restoring the oldest entry (`key-0`, e.g. `main`) refreshes its mtime so it survives eviction.
        expect(restoreCachedWasmArtifact({ artifact, cacheDir: sharedCacheDir, cacheKey: 'key-0', root })).toBe(sha256);

        // Storing one more entry evicts the least-recently-used (`key-1`), not `key-0`.
        storeCachedWasmArtifact({
            artifact,
            bytes: minimalWasm,
            cacheDir: sharedCacheDir,
            cacheKey: 'key-new',
            sha256,
        });
        expect(existsSync(path.join(artifactDir, 'key-0.wasm'))).toBe(true);
        expect(existsSync(path.join(artifactDir, 'key-1.wasm'))).toBe(false);
        expect(existsSync(path.join(artifactDir, 'key-new.wasm'))).toBe(true);
    });
});
