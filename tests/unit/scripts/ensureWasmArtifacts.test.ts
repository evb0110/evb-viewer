import {mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync} from 'node:fs';
import {tmpdir} from 'node:os';
import path from 'node:path';
import {afterEach, describe, expect, it, vi} from 'vitest';
import {DJVU_ENGINE_REVISION} from '@contracts/djvuEngine';
import {
    assertWasmArtifactsCurrent,
    ensurePrebuiltWasmFiles,
    findPrebuiltWasmFilesToFetch,
    findWasmArtifactsToBuild,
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
});
