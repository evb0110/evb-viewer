import {createHash} from 'node:crypto';
import {mkdir, mkdtemp, rm, writeFile} from 'node:fs/promises';
import {tmpdir} from 'node:os';
import {dirname, join} from 'node:path';
import {expect, it, vi} from 'vitest';
import {readDesktopWasmManifest} from '../../../scripts/desktopWasmManifest.mjs';

const rolePaths = {
    'page-ops': 'public/wasm/evb-pdf-page-ops.wasm',
    qpdf: 'public/wasm/evb-qpdf.wasm',
    search: 'public/wasm/evb-pdf-search.wasm',
    djvu: 'public/wasm/evb-djvulibre.wasm',
    ocr: 'public/wasm/evb-tesseract.wasm',
    'scan-cleanup': 'public/wasm/evb-scan-cleanup.wasm',
    'scan-cleanup-threads': 'public/wasm/evb-scan-cleanup-threads.wasm',
    'pdf-image-combine-host': 'resources/wasm/evb-pdf-image-combine-host.wasm',
};

it('looks up all eight roles by exact staged path and validates each copy', async () => {
    const root = await mkdtemp(join(tmpdir(), 'desktop-wasm-manifest-'));
    const stage = async (path: string, content: string) => {
        const filePath = join(root, path);
        await mkdir(dirname(filePath), {recursive: true});
        await writeFile(filePath, content);
    };
    const cohortSha256ByPath = Object.fromEntries(
        Object.values(rolePaths).map((path) => [path, createHash('sha256').update(path).digest('hex')]),
    );
    try {
        vi.stubEnv('EVB_CONSUME_WASM_TRANSFER', undefined);
        expect(readDesktopWasmManifest(root, {allowMissing: true})).toEqual({});
        expect(() => readDesktopWasmManifest(root)).toThrow(/ENOENT/u);
        vi.stubEnv('EVB_CONSUME_WASM_TRANSFER', '1');
        expect(() => readDesktopWasmManifest(root, {allowMissing: true})).toThrow('Missing verified WASM transfer receipt');
        for (const path of Object.values(rolePaths)) {
            await stage(path, path);
            if (path.startsWith('public/')) {
                await stage(`nuxt-output/${path}`, path);
            }
        }
        await stage(
            '.tmp/verified-wasm-transfer.json',
            JSON.stringify({
                schemaVersion: 1,
                files: Object.entries(cohortSha256ByPath).map(([path, sha256]) => ({
                    path: path === rolePaths['pdf-image-combine-host'] ? 'public/wasm/evb-pdf-image-combine-host.wasm' : path,
                    sha256,
                })),
            }),
        );
        expect(readDesktopWasmManifest(root)).toEqual(
            Object.fromEntries(Object.entries(rolePaths).map(([role, path]) => [role, cohortSha256ByPath[path]])),
        );
        for (const path of Object.values(rolePaths)) {
            const packaged = path.startsWith('public/') ? `nuxt-output/${path}` : path;
            await stage(packaged, path.replace('evb-', 'bad-'));
            expect(() => readDesktopWasmManifest(root, {allowMissing: true})).toThrow(
                `Desktop WASM SHA-256 mismatch at ${packaged}: expected ${cohortSha256ByPath[path]}, got`,
            );
            await stage(packaged, path);
        }
    } finally {
        vi.unstubAllEnvs();
        await rm(root, {recursive: true, force: true});
    }
});
