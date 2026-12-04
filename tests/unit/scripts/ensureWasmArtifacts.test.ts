import {existsSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync} from 'node:fs';
import {tmpdir} from 'node:os';
import path from 'node:path';
import {afterEach, describe, expect, it, vi} from 'vitest';
import {DJVU_ENGINE_REVISION} from '@contracts/djvuEngine';
import {
    assertWasmArtifactsCurrent,
    computeWasmCacheKey,
    ensurePrebuiltWasmFiles,
    findPrebuiltWasmFilesToFetch,
    findWasmArtifactsToBuild,
    restoreCachedWasmArtifact,
    storeCachedWasmArtifact,
} from '@scripts/ensure-wasm-artifacts.mjs';
import {
    BROWSER_WASM_PUBLIC_PATHS,
    getPrebuiltWasmPublicPaths,
    PREBUILT_WASM_FILES,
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

    it('stages desktop-only host WASM outside public/wasm and keeps it out of browser/web checks', () => {
        const hostArtifact = WASM_ARTIFACTS.find((artifact) => artifact.id === 'pdf-image-combine-host');
        expect(hostArtifact?.desktopOnly).toBe(true);
        expect(hostArtifact?.publicRelativePath).toBe('resources/wasm/evb-pdf-image-combine-host.wasm');
        expect(hostArtifact?.publicRelativePath.startsWith('public/')).toBe(false);
        expect(BROWSER_WASM_PUBLIC_PATHS.some((entry) => entry.includes('evb-pdf-image-combine-host.wasm'))).toBe(false);
        expect(BROWSER_WASM_PUBLIC_PATHS.every((entry) => entry.startsWith('public/wasm/'))).toBe(true);

        const root = createCurrentRoot();
        rmSync(path.join(root, hostArtifact!.publicRelativePath));
        expect(findWasmArtifactsToBuild(root, {browserOnly: true})).toEqual([]);
        expect(() => assertWasmArtifactsCurrent(root)).not.toThrow();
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

    it('stores, validates, restores, and evicts corrupt built WASM modules in the local cache', () => {
        const sharedCacheDir = mkdtempSync(path.join(tmpdir(), 'evb-built-wasm-cache-'));
        const rootA = mkdtempSync(path.join(tmpdir(), 'evb-built-wasm-a-'));
        const rootB = mkdtempSync(path.join(tmpdir(), 'evb-built-wasm-b-'));
        tempRoots.push(sharedCacheDir, rootA, rootB);

        // Minimal valid WebAssembly module exporting a single empty function named `ping`.
        const minimalWasm = Uint8Array.from([
            0x00, 0x61, 0x73, 0x6d, 0x01, 0x00, 0x00, 0x00, 0x01, 0x04, 0x01, 0x60, 0x00, 0x00, 0x03, 0x02, 0x01, 0x00, 0x07, 0x08, 0x01,
            0x04, 0x70, 0x69, 0x6e, 0x67, 0x00, 0x00, 0x0a, 0x04, 0x01, 0x02, 0x00, 0x0b,
        ]);
        const artifact = {
            builtFileName: 'demo.wasm',
            crateName: 'demo',
            id: 'demo-wasm',
            label: 'Demo WASM',
            lowerBulkMemory: false,
            manifestPath: 'native/demo/Cargo.toml',
            packageName: 'demo',
            publicRelativePath: 'public/wasm/demo.wasm',
            requiredExports: ['ping'],
            rustTarget: 'wasm32-unknown-unknown',
            rustflags: [],
        };

        mkdirSync(path.join(rootA, 'public', 'wasm'), {recursive: true});
        writeFileSync(path.join(rootA, artifact.publicRelativePath), minimalWasm);
        storeCachedWasmArtifact({
            artifact,
            cacheDir: sharedCacheDir,
            cacheKey: 'key-1',
            root: rootA,
        });

        expect(
            restoreCachedWasmArtifact({
                artifact,
                cacheDir: sharedCacheDir,
                cacheKey: 'key-1',
                root: rootB,
            }),
        ).toBe(true);
        expect(readFileSync(path.join(rootB, artifact.publicRelativePath)).equals(Buffer.from(minimalWasm))).toBe(true);

        // Corrupt cached bytes must be rejected and evicted rather than staged.
        const cachedPath = path.join(sharedCacheDir, 'wasm', 'built', artifact.id, 'key-1.wasm');
        writeFileSync(cachedPath, Buffer.from('not-a-valid-wasm-binary'));
        expect(
            restoreCachedWasmArtifact({
                artifact,
                cacheDir: sharedCacheDir,
                cacheKey: 'key-1',
                root: rootB,
            }),
        ).toBe(false);
        expect(existsSync(cachedPath)).toBe(false);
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
