import { execFileSync } from 'node:child_process';
import { copyFile, mkdir, mkdtemp, readFile, rm, writeFile } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import path from 'node:path';
import { pathToFileURL } from 'node:url';
import { expect, it } from 'vitest';
import assets from '@app/platform/browser/browserWasmAssets.generated.json';

const { assertAndroidBundle }: { assertAndroidBundle: (root: string) => string[] } = await import(
    pathToFileURL(path.resolve('scripts/android/assertAndroidBundle.mjs')).href
);

it('requires the exact four-asset Android browser cohorts in the staged directory and ZIP, omitting the unreachable threaded engine', async () => {
    const root = await mkdtemp(path.join(tmpdir(), 'evb-android-bundle-'));
    const staged = path.join(root, 'assets/public');
    const archive = path.join(root, 'payload.zip');
    try {
        await mkdir(path.join(staged, 'licenses'), { recursive: true });
        await writeFile(path.join(staged, 'index.html'), '<!doctype html>');
        await copyFile('public/licenses/THIRD-PARTY-NOTICES.txt', path.join(staged, 'licenses/THIRD-PARTY-NOTICES.txt'));
        const expectedAssets = [
            assets['evb-djvu.wasm'].path.slice(1),
            assets['evb-engine.wasm'].path.slice(1),
            assets['evb-pdf-search.wasm'].path.slice(1),
            assets['evb-pdf-tile.wasm'].path.slice(1),
        ];
        for (const assetPath of expectedAssets) {
            const destination = path.join(staged, assetPath);
            await mkdir(path.dirname(destination), { recursive: true });
            await copyFile(path.join('public', assetPath), destination);
        }
        const serial = assets['evb-engine.wasm'].path.slice(1);
        const threaded = assets['evb-engine-threads.wasm'].path.slice(1);
        const stagedFiles = assertAndroidBundle(staged);
        for (const expectedAsset of expectedAssets) {
            expect(stagedFiles).toContain(expectedAsset);
        }
        expect(stagedFiles).not.toContain(threaded);
        execFileSync('zip', ['-q0r', archive, 'assets'], { cwd: root });
        const archivedFiles = assertAndroidBundle(archive);
        for (const expectedAsset of expectedAssets) {
            expect(archivedFiles).toContain(expectedAsset);
        }
        expect(archivedFiles).not.toContain(threaded);

        // Including the unreachable threaded engine must be rejected.
        const stagedThreaded = path.join(staged, threaded);
        await mkdir(path.dirname(stagedThreaded), { recursive: true });
        await copyFile(path.join('public', threaded), stagedThreaded);
        expect(() => assertAndroidBundle(staged)).toThrow('Unexpected or duplicate Android WASM file');
        await rm(stagedThreaded);

        const duplicate = 'assets/public/wasm/evb-engine.wasm';
        await copyFile(path.join(staged, serial), path.join(root, duplicate));
        execFileSync('zip', ['-q0', archive, duplicate], { cwd: root });
        expect(() => assertAndroidBundle(archive)).toThrow('Unexpected or duplicate Android WASM file');
        await rm(path.join(root, duplicate));

        // Orphaned WASM binaries emitted outside wasm/ (e.g. Vite assets/) must also be rejected.
        const strayAsset = path.join(staged, 'assets/evb-pdf-tile.DWx4C9J9.wasm');
        await mkdir(path.dirname(strayAsset), { recursive: true });
        await copyFile(path.join(staged, serial), strayAsset);
        expect(() => assertAndroidBundle(staged)).toThrow('Unexpected or duplicate Android WASM file');
        await rm(strayAsset);
        await rm(path.join(staged, serial));
        expect(() => assertAndroidBundle(staged)).toThrow('Missing Android WASM files');
        await writeFile(path.join(staged, serial), 'invalid WASM');
        expect(() => assertAndroidBundle(staged)).toThrow(serial);
        // Append a valid custom section so the binary still passes ABI checks while failing the map SHA-256 check.
        const search = assets['evb-pdf-search.wasm'].path;
        await copyFile(path.join('public', serial), path.join(staged, serial));
        const originalSearch = await readFile(path.join(staged, search));
        await writeFile(path.join(staged, search), Buffer.concat([originalSearch, Buffer.from([0, 1, 0])]));
        expect(() => assertAndroidBundle(staged)).toThrow('differs from the browser WASM map');
    } finally {
        await rm(root, { recursive: true, force: true });
    }
});
