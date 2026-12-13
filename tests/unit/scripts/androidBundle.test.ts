import { execFileSync } from 'node:child_process';
import { copyFile, mkdir, mkdtemp, rm, writeFile } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import path from 'node:path';
import { pathToFileURL } from 'node:url';
import { expect, it } from 'vitest';
import assets from '@app/platform/browser/browserWasmAssets.generated.json';

const { assertAndroidBundle }: { assertAndroidBundle: (root: string) => string[] } = await import(
    pathToFileURL(path.resolve('scripts/android/assertAndroidBundle.mjs')).href
);

it('requires the exact browser cohorts in the staged directory and ZIP, including threaded cleanup', async () => {
    const root = await mkdtemp(path.join(tmpdir(), 'evb-android-bundle-'));
    const staged = path.join(root, 'assets/public');
    const archive = path.join(root, 'payload.zip');
    try {
        await mkdir(path.join(staged, 'licenses'), { recursive: true });
        await writeFile(path.join(staged, 'index.html'), '<!doctype html>');
        await copyFile('public/licenses/THIRD-PARTY-NOTICES.txt', path.join(staged, 'licenses/THIRD-PARTY-NOTICES.txt'));
        for (const { path: assetPath } of Object.values(assets)) {
            const destination = path.join(staged, assetPath);
            await mkdir(path.dirname(destination), { recursive: true });
            await copyFile(path.join('public', assetPath), destination);
        }
        const threaded = assets['evb-scan-cleanup-threads.wasm'].path.slice(1);
        expect(assertAndroidBundle(staged)).toContain(threaded);
        execFileSync('zip', ['-q0r', archive, 'assets'], { cwd: root });
        expect(assertAndroidBundle(archive)).toContain(threaded);

        const duplicate = 'assets/public/wasm/evb-scan-cleanup-threads.wasm';
        await copyFile(path.join(staged, threaded), path.join(root, duplicate));
        execFileSync('zip', ['-q0', archive, duplicate], { cwd: root });
        expect(() => assertAndroidBundle(archive)).toThrow('Unexpected or duplicate Android WASM file');
        await rm(path.join(root, duplicate));
        await rm(path.join(staged, threaded));
        expect(() => assertAndroidBundle(staged)).toThrow('Missing Android WASM files');
        await writeFile(path.join(staged, threaded), 'invalid WASM');
        expect(() => assertAndroidBundle(staged)).toThrow(threaded);
        const glue = assets['evb-qpdf.mjs'].path;
        await copyFile(path.join('public', threaded), path.join(staged, threaded));
        await writeFile(path.join(staged, glue), 'altered');
        expect(() => assertAndroidBundle(staged)).toThrow('differs from the browser WASM map');
    } finally {
        await rm(root, { recursive: true, force: true });
    }
});
