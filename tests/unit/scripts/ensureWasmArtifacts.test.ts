import {createHash} from 'node:crypto';
import {cpSync, existsSync, mkdirSync, mkdtempSync, readdirSync, readFileSync, rmSync, writeFileSync} from 'node:fs';
import {tmpdir} from 'node:os';
import path from 'node:path';
import {afterEach, describe, expect, it, vi} from 'vitest';
import {DJVU_ENGINE_REVISION} from '@contracts/djvuEngine';
import {stageWasmArtifact} from '@scripts/build-wasm-tool.mjs';
import type {IWasmArtifact} from '@scripts/wasm-artifacts.mjs';
import {
    assertWasmArtifactsCurrent,
    computeWasmBuildIdentity,
    computeWasmCacheKey,
    ensurePrebuiltWasmFiles,
    findPrebuiltWasmFilesToFetch,
    findWasmArtifactsToBuild,
    restoreCachedWasmArtifact,
    storeCachedWasmArtifact,
    syncDesktopWasmCopies,
} from '@scripts/ensure-wasm-artifacts.mjs';
import {getNativeExternalBuildInputs} from '@scripts/native-build-id.mjs';
import {
    BROWSER_WASM_PUBLIC_PATHS,
    getPrebuiltWasmPublicPaths,
    PREBUILT_WASM_FILES,
    REQUIRED_WEB_WASM_ASSETS,
    TESSERACT_ENGINE_REVISION,
    WASM_ARTIFACTS,
} from '@scripts/wasm-artifacts.mjs';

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
const emptyWasm = Buffer.from([0, 97, 115, 109, 1, 0, 0, 0]);
const stageRecordPath = '.tmp/wasm-build-ids.json';
const codecRecipes = [
    {
        script: 'scripts/build-libjpeg-wasm32.sh',
        directory: 'jpeg_wasm',
        archive: 'libevb_jpeg.a',
    },
    {
        script: 'scripts/build-openjpeg-wasm32.sh',
        directory: 'jpx_wasm',
        archive: 'libevb_jpx.a',
    },
];

function writeFixtureFile(root: string, relativePath: string, content: string | Uint8Array) {
    const file = path.join(root, relativePath);
    mkdirSync(path.dirname(file), {recursive: true});
    writeFileSync(file, content);
}

function copyWorkspaceManifests(root: string) {
    for (const name of ['Cargo.toml', 'Cargo.lock', 'rust-toolchain.toml']) {
        writeFixtureFile(root, `native/${name}`, readFileSync(path.join('native', name)));
    }
    for (const name of readdirSync('native')) {
        const manifest = path.join('native', name, 'Cargo.toml');
        if (existsSync(manifest)) {
            writeFixtureFile(root, manifest, readFileSync(manifest));
            writeFixtureFile(root, `native/${name}/src/lib.rs`, '');
        }
    }
    for (const input of getNativeExternalBuildInputs('pdf-page-ops')) {
        writeFixtureFile(root, input, 'fixture font input');
    }
    for (const {directory, script} of codecRecipes) {
        const source = path.join('native', 'evb-image-codecs', 'src', directory);
        cpSync(source, path.join(root, source), {recursive: true});
        writeFixtureFile(root, script, readFileSync(script));
    }
}

afterEach(() => {
    vi.unstubAllGlobals();
    for (const root of tempRoots.splice(0)) {
        rmSync(root, {force: true, recursive: true});
    }
});

/** A checkout without native/ sources whose every browser WASM file is present and current. */
function createCurrentRoot() {
    const root = mkdtempSync(path.join(tmpdir(), 'evb-ensure-wasm-'));
    tempRoots.push(root);
    const write = (relativePath: string, content: string) => {
        mkdirSync(path.dirname(path.join(root, relativePath)), {recursive: true});
        writeFileSync(path.join(root, relativePath), content);
    };
    for (const artifact of WASM_ARTIFACTS) {
        write(artifact.publicRelativePath, 'built');
    }
    for (const file of PREBUILT_WASM_FILES) {
        for (const publicRelativePath of getPrebuiltWasmPublicPaths(file)) {
            write(publicRelativePath, fakeBytes(file.label));
        }
    }
    return root;
}

describe('ensure-wasm-artifacts prebuilt staleness', () => {
    const revisionedEnginePath = `public/wasm/evb-tesseract-${TESSERACT_ENGINE_REVISION}.wasm`;

    it('accepts a checkout whose prebuilt files all match their pins', () => {
        const root = createCurrentRoot();
        expect(findPrebuiltWasmFilesToFetch(root)).toEqual([]);
        expect(() => assertWasmArtifactsCurrent(root)).not.toThrow();
    });

    it('reports the missing revisioned path when only that copy is missing', () => {
        const root = createCurrentRoot();
        rmSync(path.join(root, revisionedEnginePath));

        expect(findPrebuiltWasmFilesToFetch(root).map((file) => file.revisionedPublicRelativePath)).toEqual([revisionedEnginePath]);
        expect(() => assertWasmArtifactsCurrent(root)).toThrow(`not the pinned download: ${revisionedEnginePath}.`);
    });

    it('restores all public copies from the verified cache without a download', async () => {
        const root = createCurrentRoot();
        const file = PREBUILT_WASM_FILES.find((entry) => entry.revisionedPublicRelativePath === revisionedEnginePath)!;
        const fetch = vi.fn();
        vi.stubGlobal('fetch', fetch);
        await ensurePrebuiltWasmFiles(root);
        for (const publicPath of getPrebuiltWasmPublicPaths(file)) {
            rmSync(path.join(root, publicPath));
        }

        await ensurePrebuiltWasmFiles(root);

        expect(fetch).not.toHaveBeenCalled();
        expect(() => assertWasmArtifactsCurrent(root)).not.toThrow();
    });

    it('replaces corrupt cached bytes with a verified download', async () => {
        const root = createCurrentRoot();
        const file = PREBUILT_WASM_FILES.find((entry) => entry.revisionedPublicRelativePath === revisionedEnginePath)!;
        const cachePath = path.join(root, '.cache', 'prebuilt-wasm', file.sha256);
        await ensurePrebuiltWasmFiles(root);
        writeFileSync(cachePath, Buffer.alloc(file.bytes));
        for (const publicPath of getPrebuiltWasmPublicPaths(file)) {
            rmSync(path.join(root, publicPath));
        }
        const fetch = vi.fn().mockResolvedValue(new Response(fakeBytes(file.label)));
        vi.stubGlobal('fetch', fetch);

        await ensurePrebuiltWasmFiles(root);

        expect(fetch).toHaveBeenCalledExactlyOnceWith(file.url, {signal: expect.any(AbortSignal)});
        expect(readFileSync(cachePath, 'utf8')).toBe(fakeBytes(file.label));
        expect(() => assertWasmArtifactsCurrent(root)).not.toThrow();
    });

    it('ships the host-I/O combiner in public/wasm and mirrors the same build to resources/wasm for desktop', () => {
        const hostArtifact = WASM_ARTIFACTS.find((artifact) => artifact.id === 'pdf-image-combine-host')!;
        expect(hostArtifact.publicRelativePath).toBe('public/wasm/evb-pdf-image-combine-host.wasm');
        expect(hostArtifact.desktopRelativePath).toBe('resources/wasm/evb-pdf-image-combine-host.wasm');
        expect(BROWSER_WASM_PUBLIC_PATHS).toContain('public/wasm/evb-pdf-image-combine-host.wasm');
        expect(BROWSER_WASM_PUBLIC_PATHS.every((entry) => entry.startsWith('public/wasm/'))).toBe(true);
        const hostWebAsset = REQUIRED_WEB_WASM_ASSETS.find((asset) => asset.relativePath === 'wasm/evb-pdf-image-combine-host.wasm');
        expect(hostWebAsset?.abi).toBe(hostArtifact.abi);
        expect(hostWebAsset?.abi?.imports.map(({module, name}) => `${module}.${name}`)).toEqual([
            'evb_host.evb_host_input_close',
            'evb_host.evb_host_input_len',
            'evb_host.evb_host_input_open',
            'evb_host.evb_host_input_read',
            'evb_host.evb_host_last_error',
            'evb_host.evb_host_progress',
            'evb_host.evb_host_sink_write',
            'evb_host.evb_host_sink_zero_fill',
        ]);
        expect(REQUIRED_WEB_WASM_ASSETS.find((asset) => asset.relativePath === 'wasm/evb-pdf-image-combine.wasm')?.abi?.imports).toEqual(
            [],
        );

        const root = createCurrentRoot();
        rmSync(path.join(root, hostArtifact.publicRelativePath));
        expect(findWasmArtifactsToBuild(root).map(({artifact}) => artifact.id)).toEqual(['pdf-image-combine-host']);
        expect(() => assertWasmArtifactsCurrent(root)).toThrow('public/wasm/evb-pdf-image-combine-host.wasm');

        // A missing or stale desktop copy is restaged from the browser build, and a current one is left alone.
        const current = createCurrentRoot();
        const hostPublicPath = path.join(current, hostArtifact.publicRelativePath);
        const hostDesktopPath = path.join(current, hostArtifact.desktopRelativePath!);
        const hostBytes = readFileSync(path.join(process.cwd(), hostArtifact.publicRelativePath));
        writeFileSync(hostPublicPath, hostBytes);
        syncDesktopWasmCopies(current);
        expect(readFileSync(hostDesktopPath).equals(hostBytes)).toBe(true);
        writeFileSync(hostDesktopPath, 'stale');
        syncDesktopWasmCopies(current);
        expect(readFileSync(hostDesktopPath).equals(hostBytes)).toBe(true);

        // Even an identical desktop copy must pass ABI validation.
        writeFileSync(hostPublicPath, 'invalid');
        writeFileSync(hostDesktopPath, 'invalid');
        expect(() => syncDesktopWasmCopies(current)).toThrow('resources/wasm/evb-pdf-image-combine-host.wasm');
        expect(WASM_ARTIFACTS.filter((artifact) => artifact.desktopRelativePath).map((artifact) => artifact.id)).toEqual([
            'pdf-image-combine-host',
        ]);
    });

    it('pins both prebuilt DjVuLibre engine asset URLs to DJVU_ENGINE_REVISION', () => {
        const djvuWasm = PREBUILT_WASM_FILES.find((file) => file.publicRelativePath === 'public/wasm/evb-djvulibre.wasm');
        const djvuModule = PREBUILT_WASM_FILES.find((file) => file.publicRelativePath === 'public/wasm/evb-djvulibre.mjs');
        expect(djvuWasm?.url).toContain(`evb-djvulibre-${DJVU_ENGINE_REVISION}.wasm`);
        expect(djvuModule?.url).toContain(`evb-djvulibre-${DJVU_ENGINE_REVISION}.mjs`);
    });

    it('shares verified prebuilt WASM bytes across sibling worktrees via the local artifact cache', async () => {
        const sharedCacheDir = mkdtempSync(path.join(tmpdir(), 'evb-shared-wasm-cache-'));
        tempRoots.push(sharedCacheDir);
        const env = {EVB_LOCAL_ARTIFACT_CACHE_DIR: sharedCacheDir};

        const rootA = createCurrentRoot();
        const fetchA = vi.fn();
        vi.stubGlobal('fetch', fetchA);
        await ensurePrebuiltWasmFiles(rootA, {env});
        expect(fetchA).not.toHaveBeenCalled();

        // A fresh second worktree with empty public/ and .cache/ restores from the shared cache with zero network fetches.
        const rootB = mkdtempSync(path.join(tmpdir(), 'evb-ensure-wasm-b-'));
        tempRoots.push(rootB);
        const fetchB = vi.fn();
        vi.stubGlobal('fetch', fetchB);
        await ensurePrebuiltWasmFiles(rootB, {env});
        expect(fetchB).not.toHaveBeenCalled();
        expect(findPrebuiltWasmFilesToFetch(rootB)).toEqual([]);

        // Corrupting a shared cache entry falls back to fetch and heals the shared cache atomically.
        const file = PREBUILT_WASM_FILES.find((entry) => entry.revisionedPublicRelativePath === revisionedEnginePath)!;
        const sharedPath = path.join(sharedCacheDir, 'wasm', 'prebuilt', file.sha256);
        writeFileSync(sharedPath, Buffer.alloc(file.bytes));
        const rootC = mkdtempSync(path.join(tmpdir(), 'evb-ensure-wasm-c-'));
        tempRoots.push(rootC);
        const fetchC = vi.fn().mockResolvedValue(new Response(fakeBytes(file.label)));
        vi.stubGlobal('fetch', fetchC);
        await ensurePrebuiltWasmFiles(rootC, {env});
        expect(fetchC).toHaveBeenCalledExactlyOnceWith(file.url, {signal: expect.any(AbortSignal)});
        expect(readFileSync(sharedPath, 'utf8')).toBe(fakeBytes(file.label));
    });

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

    it('computes identical WASM cache keys across sibling worktrees and invalidates on source or flag changes', () => {
        const rootA = mkdtempSync(path.join(tmpdir(), 'evb-wasm-key-a-'));
        const rootB = mkdtempSync(path.join(tmpdir(), 'evb-wasm-key-b-'));
        tempRoots.push(rootA, rootB);

        const artifact = WASM_ARTIFACTS.find((entry) => entry.id === 'evb-raster-io')!;
        for (const root of [rootA, rootB]) {
            mkdirSync(path.join(root, 'native', artifact.crateName, 'src'), {recursive: true});
            writeFileSync(path.join(root, 'native', 'Cargo.toml'), '[workspace]\nmembers = ["raster-io"]\n');
            writeFileSync(path.join(root, 'native', 'Cargo.lock'), '# lock\n');
            writeFileSync(path.join(root, 'native', 'rust-toolchain.toml'), '[toolchain]\nchannel = "1.85.0"\n');
            writeFileSync(path.join(root, 'native', artifact.crateName, 'Cargo.toml'), '[package]\nname = "evb-raster-io"\n');
            writeFileSync(path.join(root, 'native', artifact.crateName, 'src', 'lib.rs'), 'pub fn a() -> u32 { 1 }\n');
        }

        const keyA = computeWasmCacheKey(rootA, artifact, {});
        const keyB = computeWasmCacheKey(rootB, artifact, {});
        expect(keyA).toBe(keyB);

        // Changing RUSTFLAGS must invalidate the cache key.
        expect(computeWasmCacheKey(rootB, artifact, {RUSTFLAGS: '-C opt-level=z'})).not.toBe(keyB);

        // Changing native source bytes must invalidate the cache key.
        writeFileSync(path.join(rootB, 'native', artifact.crateName, 'src', 'lib.rs'), 'pub fn a() -> u32 { 2 }\n');
        expect(computeWasmCacheKey(rootB, artifact, {})).not.toBe(keyB);
    });
});

describe('codec WASM build receipts', () => {
    const affectedIds = ['pdf-image-combine', 'pdf-image-combine-host', 'pdf-page-ops'];
    const sha256 = createHash('sha256').update(emptyWasm).digest('hex');

    function createStagedWorkspace() {
        const root = createCurrentRoot();
        copyWorkspaceManifests(root);
        const records = Object.fromEntries(
            WASM_ARTIFACTS.map((artifact) => {
                writeFixtureFile(root, artifact.publicRelativePath, emptyWasm);
                return [artifact.id, {buildId: computeWasmBuildIdentity(root, artifact, {}), sha256}];
            }),
        );
        writeFixtureFile(root, stageRecordPath, JSON.stringify(records));
        return root;
    }

    it.each(codecRecipes)('invalidates warm stage and local cache after editing $script alone', ({script, directory, archive}) => {
        const root = createStagedWorkspace();
        const cacheDir = mkdtempSync(path.join(tmpdir(), 'evb-codec-wasm-cache-'));
        tempRoots.push(cacheDir);
        const artifact = WASM_ARTIFACTS.find(({id}) => id === 'pdf-image-combine')!;
        const realBytes = readFileSync(path.join(process.cwd(), artifact.publicRelativePath));
        const realSha256 = createHash('sha256').update(realBytes).digest('hex');
        const keys = WASM_ARTIFACTS.map((entry) => ({
            artifact: entry,
            buildId: computeWasmBuildIdentity(root, entry, {}),
            cacheKey: computeWasmCacheKey(root, entry, {}),
        }));
        const cacheKey = computeWasmCacheKey(root, artifact, {});
        const cacheOptions = {artifact, cacheDir, cacheKey, root};
        storeCachedWasmArtifact({...cacheOptions, bytes: realBytes, sha256: realSha256});
        expect(findWasmArtifactsToBuild(root, {env: {}})).toEqual([]);
        expect(restoreCachedWasmArtifact(cacheOptions)).toBe(realSha256);

        writeFixtureFile(root, script, `${readFileSync(path.join(root, script), 'utf8')}\n# recipe-only edit\n`);

        expect(
            keys
                .filter((entry) => computeWasmBuildIdentity(root, entry.artifact, {}) !== entry.buildId)
                .map(({artifact: entry}) => entry.id),
        ).toEqual(affectedIds);
        expect(
            keys.filter((entry) => computeWasmCacheKey(root, entry.artifact, {}) !== entry.cacheKey).map(({artifact: entry}) => entry.id),
        ).toEqual(affectedIds);
        const error = `Stale WASM codec archive src/${directory}/${archive}`;
        expect(() => findWasmArtifactsToBuild(root, {env: {}})).toThrow(error);
        rmSync(path.join(root, artifact.publicRelativePath));
        expect(() => restoreCachedWasmArtifact(cacheOptions)).toThrow(`Run ${script}.`);
        expect(existsSync(path.join(root, artifact.publicRelativePath))).toBe(false);
    });

    it('invalidates a staged file whose digest differs from its receipt', () => {
        const root = createStagedWorkspace();
        const artifact = WASM_ARTIFACTS.find(({id}) => id === 'pdf-page-ops')!;
        writeFixtureFile(root, artifact.publicRelativePath, Buffer.concat([emptyWasm, Buffer.from([0, 1, 0])]));
        expect(findWasmArtifactsToBuild(root, {env: {}}).map(({artifact: entry}) => entry.id)).toEqual([artifact.id]);
    });
});
