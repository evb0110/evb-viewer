import { createHash } from 'node:crypto';
import { copyFile, mkdir, mkdtemp, readdir, readFile, rm, writeFile } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import path, { resolve } from 'node:path';
import { pathToFileURL } from 'node:url';
import { afterEach, describe, expect, it } from 'vitest';

interface IBuildBrowserExtensionModule {
    assertNoUsageAnalyticsArtifacts: (root: string) => void;
    assertPackagedWasmAbi: (root: string, members: ReadonlyArray<{ key: string; sourcePath: string; sha256: string }>) => void;
    copyWorkspaceOutput: (sourceRoot: string, targetRoot: string, wasmKeys?: ReadonlySet<string>) => void;
}

const { assertNoUsageAnalyticsArtifacts, assertPackagedWasmAbi, copyWorkspaceOutput } = (await import(
    pathToFileURL(resolve(process.cwd(), 'scripts/lib/clientShellBundle.mjs')).href
)) as IBuildBrowserExtensionModule;
const { assertStoreReadableScripts }: { assertStoreReadableScripts: (root: string) => void } = await import(
    pathToFileURL(resolve(process.cwd(), 'scripts/build-browser-extension.mjs')).href
);

const currentId = 'a'.repeat(64);
const retainedId = 'b'.repeat(64);
const temporaryRoots: string[] = [];

async function createTemporaryRoot() {
    const root = await mkdtemp(path.join(tmpdir(), 'evb-browser-extension-'));
    temporaryRoots.push(root);
    return root;
}

async function writeTree(root: string, files: Record<string, string>) {
    for (const [file, contents] of Object.entries(files)) {
        await mkdir(path.dirname(path.join(root, file)), { recursive: true });
        await writeFile(path.join(root, file), contents);
    }
}

afterEach(async () => {
    await Promise.all(temporaryRoots.splice(0).map((root) => rm(root, { recursive: true, force: true })));
});

describe('build-browser-extension', () => {
    it('packages only the current browser WASM cohort and omits legacy PDF.js assets', async () => {
        const sourceRoot = await createTemporaryRoot();
        const targetRoot = path.join(await createTemporaryRoot(), 'unpacked');
        const currentEngineKey = `wasm/by-content/${currentId}/evb-engine.wasm`;
        const currentTileKey = `wasm/by-content/${currentId}/evb-pdf-tile.wasm`;
        const currentReaderKey = `wasm/by-content/${currentId}/evb-pdf-reader.wasm`;
        const retainedKey = `wasm/by-content/${retainedId}/evb-engine.wasm`;
        await writeTree(sourceRoot, {
            [currentEngineKey]: 'current engine',
            [currentTileKey]: 'current pdf tile',
            [currentReaderKey]: 'current pdf reader',
            [retainedKey]: 'older engine',
            'wasm/evb-engine.wasm': 'canonical engine',
            'assets/app.js': 'export const ok = true;',
            'assets/evb-pdf-tile.DWx4C9J9.wasm': 'orphan tile wasm',
            'assets/evb-pdf-reader.OxiokHmf.wasm': 'orphan reader wasm',
            'assets/rangeWorker.4TgPGxBF.js': 'orphan range worker',
            'index.html': '<!doctype html>',
            'robots.txt': 'excluded',
            'licenses/THIRD-PARTY-NOTICES.txt': 'PDFium and Adobe notices',
            'pdf/assets.json': `${JSON.stringify([currentId, retainedId])}\n`,
            'pdf/pdf.worker.min.mjs': 'export const root = true;',
            'pdf/wasm/openjpeg.wasm': 'WASM',
            [`pdf/${currentId}/wasm/openjpeg.wasm`]: 'WASM',
            [`pdf/${retainedId}/wasm/openjpeg.wasm`]: 'WASM',
            'pdfjs/web/viewer.mjs': 'export const viewer = true;',
        });

        copyWorkspaceOutput(sourceRoot, targetRoot, new Set([currentEngineKey, currentTileKey, currentReaderKey]));
        expect(await readdir(path.join(targetRoot, 'wasm'))).toEqual(['by-content']);
        expect(await readdir(path.join(targetRoot, 'wasm/by-content'))).toEqual([currentId]);
        expect((await readdir(path.join(targetRoot, 'wasm/by-content', currentId))).sort()).toEqual([
            'evb-engine.wasm',
            'evb-pdf-reader.wasm',
            'evb-pdf-tile.wasm',
        ]);
        expect(await readFile(path.join(targetRoot, currentTileKey), 'utf8')).toBe('current pdf tile');
        expect(await readFile(path.join(targetRoot, currentReaderKey), 'utf8')).toBe('current pdf reader');

        expect(await readFile(path.join(targetRoot, 'licenses/THIRD-PARTY-NOTICES.txt'), 'utf8')).toBe('PDFium and Adobe notices');
        expect(await readdir(path.join(targetRoot, 'assets'))).toEqual(['app.js']);
        const packagedRootEntries = await readdir(targetRoot);
        expect(packagedRootEntries).not.toContain('pdf');
        expect(packagedRootEntries).not.toContain('pdfjs');
        expect(packagedRootEntries).not.toContain('robots.txt');
    });

    it('accepts valid staged Rust PDF WASM and rejects missing, digest-mismatched, or ABI-incompatible binaries', async () => {
        const root = await createTemporaryRoot();
        for (const [name, expectedAbiError] of [
            ['evb-pdf-tile.wasm', 'export "memory" kind expected memory, got absent'],
            ['evb-pdf-reader.wasm', 'import "evb_host.evb_host_source_read" kind expected func, got absent'],
        ] as const) {
            const sourcePath = `public/wasm/${name}`;
            const bytes = await readFile(path.resolve(process.cwd(), sourcePath));
            const sha256 = createHash('sha256').update(bytes).digest('hex');
            const relativePath = `wasm/by-content/${currentId}/${name}`;

            expect(() => assertPackagedWasmAbi(root, [{ key: relativePath, sourcePath, sha256 }])).toThrow(
                `Chrome extension asset ${relativePath}: expected a readable file`,
            );

            await mkdir(path.dirname(path.join(root, relativePath)), { recursive: true });
            await copyFile(path.resolve(process.cwd(), sourcePath), path.join(root, relativePath));
            expect(() => assertPackagedWasmAbi(root, [{ key: relativePath, sourcePath, sha256 }])).not.toThrow();
            expect(() => assertPackagedWasmAbi(root, [{ key: relativePath, sourcePath, sha256: '0'.repeat(64) }])).toThrow(
                `Chrome extension asset ${relativePath} differs from the browser WASM map`,
            );

            // Valid empty WASM module, such as one copied from a stale workspace build.
            await writeFile(path.join(root, relativePath), Uint8Array.of(0, 0x61, 0x73, 0x6d, 1, 0, 0, 0));
            expect(() => assertPackagedWasmAbi(root, [{ key: relativePath, sourcePath, sha256 }])).toThrow(
                `Chrome extension asset ${relativePath}: ${expectedAbiError}`,
            );
        }
    });

    it('rejects packaged scripts that carry the core-js IE iframe polyfill', async () => {
        const root = await createTemporaryRoot();
        await writeTree(root, {
            'assets/app.js': 'export const readable = Object.create(null);',
            'assets/rangePdf.worker.mjs': 'self.onmessage = () => {};',
            'notes.txt': 'ActiveXObject in a non-script file is not executed',
        });
        expect(() => assertStoreReadableScripts(root)).not.toThrow();

        await writeTree(root, {
            'assets/vendor.js': 'const host = "https://stats.evb-viewer.com/api/send";',
        });
        expect(() => assertNoUsageAnalyticsArtifacts(root)).toThrow('Chrome extension build must not contain usage analytics artifacts');

        await rm(path.join(root, 'assets/vendor.js'));
        expect(() => assertNoUsageAnalyticsArtifacts(root)).not.toThrow();

        await writeTree(root, {
            'assets/vendor-legacy.js': 'var IE_PROTO = sharedKey("IE_PROTO"); var doc = new ActiveXObject("htmlfile");',
        });
        expect(() => assertStoreReadableScripts(root)).toThrow('assets/vendor-legacy.js (ActiveXObject, IE_PROTO)');
    });
});
