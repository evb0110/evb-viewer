import { createHash } from 'node:crypto';
import { mkdir, mkdtemp, rm, writeFile } from 'node:fs/promises';
import { createRequire } from 'node:module';
import { tmpdir } from 'node:os';
import { dirname, join, win32 } from 'node:path';
import { expect, it, vi } from 'vitest';
import {
    assertPackagedBrowserWasmAliases,
    assertPackagedDesktopWasm,
    readDesktopWasmManifest,
} from '../../../scripts/desktopWasmManifest.mjs';

// The shared test setup loads the WASM manifest before this file installs its path mock.
vi.hoisted(() => vi.resetModules());

vi.mock(import('node:path'), async (importOriginal) => {
    const path = await importOriginal();
    return { ...path, normalize: path.win32.normalize };
});

const rolePaths = {
    'pdf-reader': 'public/wasm/evb-pdf-reader.wasm',
    'pdf-tile': 'public/wasm/evb-pdf-tile.wasm',
    'pdf-search': 'public/wasm/evb-pdf-search.wasm',
    djvu: 'public/wasm/evb-djvu.wasm',
};

it('stats and extracts all Desktop WASM entries by their Windows ASAR names', () => {
    const asarPath = 'app.asar';
    const asar: typeof import('@electron/asar') = createRequire(import.meta.url)('@electron/asar');
    const manifest = Object.fromEntries(
        Object.entries(rolePaths).map(([role, path]) => [role, createHash('sha256').update(path).digest('hex')]),
    );
    const archive = new Map(
        Object.entries(rolePaths).map(([_role, path]) => {
            const name = path.startsWith('public/') ? `nuxt-output/${path}` : path;
            return [win32.normalize(name), { bytes: Buffer.from(path), unpacked: true }];
        }),
    );
    const lookup = (name: string) => {
        const file = archive.get(name);
        if (!file) {
            throw new Error(`No Windows ASAR entry named ${name}`);
        }
        return file;
    };
    const statFile = vi.fn<typeof asar.statFile>((_archive, name) => {
        const { bytes, unpacked } = lookup(name);
        const hash = createHash('sha256').update(bytes).digest('hex');
        return {
            size: bytes.length,
            offset: '0',
            executable: false,
            unpacked,
            integrity: { algorithm: 'SHA256', hash, blockSize: bytes.length, blocks: [hash] },
        };
    });
    const extractFile = vi.fn((_archive: string, name: string) => lookup(name).bytes);

    assertPackagedDesktopWasm(asarPath, manifest, { ...asar, statFile, extractFile });

    const expectedCalls = Array.from(archive.keys(), (name) => [asarPath, name]);
    expect(statFile.mock.calls).toEqual(expectedCalls);
    expect(extractFile.mock.calls).toEqual(expectedCalls);
});

it('looks up all desktop roles by exact staged path and ignores stale nuxt-output copies', async () => {
    const root = await mkdtemp(join(tmpdir(), 'desktop-wasm-manifest-'));
    const stage = async (path: string, content: string) => {
        const filePath = join(root, path);
        await mkdir(dirname(filePath), { recursive: true });
        await writeFile(filePath, content);
    };
    const cohortSha256ByPath = Object.fromEntries(
        Object.values(rolePaths).map((path) => [path, createHash('sha256').update(path).digest('hex')]),
    );
    const expectedManifest = Object.fromEntries(Object.entries(rolePaths).map(([role, path]) => [role, cohortSha256ByPath[path]]));
    try {
        vi.stubEnv('EVB_CONSUME_WASM_TRANSFER', undefined);
        expect(readDesktopWasmManifest(root, { allowMissing: true })).toEqual({});
        expect(() => readDesktopWasmManifest(root)).toThrow(/ENOENT/u);
        vi.stubEnv('EVB_CONSUME_WASM_TRANSFER', '1');
        expect(() => readDesktopWasmManifest(root, { allowMissing: true })).toThrow('Missing verified WASM transfer receipt');
        for (const path of Object.values(rolePaths)) {
            await stage(path, path);
            if (path.startsWith('public/')) {
                await stage(`nuxt-output/${path}`, path.replace('evb-', 'stale-'));
            }
        }
        await stage(
            '.tmp/verified-wasm-transfer.json',
            JSON.stringify({
                schemaVersion: 1,
                files: Object.entries(cohortSha256ByPath).map(([path, sha256]) => ({
                    path,
                    sha256,
                })),
            }),
        );
        expect(readDesktopWasmManifest(root)).toEqual(expectedManifest);
        expect(readDesktopWasmManifest(root, { allowMissing: true })).toEqual(expectedManifest);
        for (const path of Object.values(rolePaths)) {
            await stage(path, path.replace('evb-', 'bad-'));
            expect(() => readDesktopWasmManifest(root, { allowMissing: true })).toThrow(
                `Desktop WASM SHA-256 mismatch at ${path}: expected ${cohortSha256ByPath[path]}, got`,
            );
            await stage(path, path);
        }
    } finally {
        vi.unstubAllEnvs();
        await rm(root, { recursive: true, force: true });
    }
});

it('requires the browser WASM alias map and verifies every desktop-served canonical entry', async () => {
    const root = await mkdtemp(join(tmpdir(), 'desktop-wasm-aliases-'));
    const asarPath = 'app.asar';
    const readerBytes = Buffer.from('reader-wasm');
    const readerSha = createHash('sha256').update(readerBytes).digest('hex');
    const extractFile = vi.fn((_archive: string, name: string) => {
        if (name === win32.normalize('nuxt-output/public/wasm/evb-pdf-reader.wasm')) {
            return readerBytes;
        }
        throw new Error(`Missing ASAR entry ${name}`);
    });
    try {
        expect(() => assertPackagedBrowserWasmAliases(asarPath, root, { extractFile })).toThrow(/ENOENT/u);
        expect(extractFile).not.toHaveBeenCalled();

        const mapFile = join(root, 'app/platform/browser/browserWasmAssets.generated.json');
        await mkdir(dirname(mapFile), { recursive: true });
        await writeFile(
            mapFile,
            JSON.stringify({
                'evb-pdf-reader.wasm': { path: `/wasm/by-content/${'a'.repeat(64)}/evb-pdf-reader.wasm`, sha256: readerSha },
                'evb-engine.wasm': {
                    path: `/wasm/by-content/${'b'.repeat(64)}/evb-engine.wasm`,
                    sha256: 'c'.repeat(64),
                },
            }),
        );
        assertPackagedBrowserWasmAliases(asarPath, root, { extractFile });
        expect(extractFile).toHaveBeenCalledTimes(1);

        await writeFile(
            mapFile,
            JSON.stringify({
                'evb-pdf-reader.wasm': { path: `/wasm/by-content/${'a'.repeat(64)}/evb-pdf-reader.wasm`, sha256: '0'.repeat(64) },
            }),
        );
        expect(() => assertPackagedBrowserWasmAliases(asarPath, root, { extractFile })).toThrow(/Desktop WASM SHA-256 mismatch/u);
    } finally {
        await rm(root, { recursive: true, force: true });
    }
});
