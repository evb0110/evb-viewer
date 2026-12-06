import {execFile} from 'node:child_process';
import {createHash} from 'node:crypto';
import {mkdir, mkdtemp, readFile, rm, writeFile} from 'node:fs/promises';
import {createRequire} from 'node:module';
import {tmpdir} from 'node:os';
import path from 'node:path';
import {promisify} from 'node:util';
import {describe, expect, it} from 'vitest';

import {findSourceMapsOutsideBuildAssets, resolveSourcemapTargets} from '@scripts/upload-sentry-sourcemaps.mjs';

const execFileAsync = promisify(execFile);

describe('Sentry source map uploads', () => {
    it.each([
        {env: {}, publicRoot: 'nuxt-output/public'},
        {env: {VERCEL: '1'}, publicRoot: '.vercel/output/static'},
    ])('targets generated Nuxt assets in $publicRoot', ({env, publicRoot}) => {
        expect(resolveSourcemapTargets([], env)).toEqual({
            directories: [path.join(publicRoot, '_nuxt')],
            publicRoots: [publicRoot],
            urlPrefix: '~/_nuxt',
        });
    });

    it('preserves explicit Electron directories and uses the CLI default URL prefix', () => {
        expect(resolveSourcemapTargets(['dist-electron'], {VERCEL: '1'})).toEqual({
            directories: ['dist-electron'],
            publicRoots: [],
            urlPrefix: null,
        });
    });

    it('reports relative paths for source maps outside the Nuxt build assets', async () => {
        const publicRoot = await mkdtemp(path.join(tmpdir(), 'evb-sentry-maps-'));
        try {
            await mkdir(path.join(publicRoot, '_nuxt', 'workers'), {recursive: true});
            await writeFile(path.join(publicRoot, '_nuxt', 'app.js.map'), '{}');
            await writeFile(path.join(publicRoot, '_nuxt', 'workers', 'ocr.js.map'), '{}');
            expect(findSourceMapsOutsideBuildAssets(publicRoot)).toEqual([]);

            await mkdir(path.join(publicRoot, 'wasm'));
            await writeFile(path.join(publicRoot, 'wasm', 'evb-tesseract.mjs.map'), '{}');
            await writeFile(path.join(publicRoot, 'entry.js.map'), '{}');
            expect(findSourceMapsOutsideBuildAssets(publicRoot).sort()).toEqual([
                'entry.js.map',
                path.join('wasm', 'evb-tesseract.mjs.map'),
            ]);
        } finally {
            await rm(publicRoot, {recursive: true, force: true});
        }
    });

    it('injects a Debug ID into the Nuxt bundle and preserves the WASM loader bytes', async () => {
        const projectRoot = await mkdtemp(path.join(tmpdir(), 'evb-sentry-inject-'));
        const publicRoot = path.join(projectRoot, 'nuxt-output', 'public');
        const bundle = path.join(publicRoot, '_nuxt', 'app.js');
        const loader = path.join(publicRoot, 'wasm', 'evb-tesseract.mjs');
        const source = 'export const ready = true;';
        const loaderSource = 'export default async function loadTesseract() {}\n';
        const loaderSha256 = createHash('sha256').update(loaderSource).digest('hex');
        try {
            await mkdir(path.dirname(bundle), {recursive: true});
            await mkdir(path.dirname(loader), {recursive: true});
            await writeFile(bundle, `${source}\n//# sourceMappingURL=app.js.map\n`);
            await writeFile(
                `${bundle}.map`,
                JSON.stringify({version: 3, file: 'app.js', sources: ['app.ts'], sourcesContent: [source], names: [], mappings: 'AAAA'}),
            );
            await writeFile(loader, loaderSource);

            const sentryCli = createRequire(import.meta.url).resolve('@sentry/cli/bin/sentry-cli');
            const {directories} = resolveSourcemapTargets([], {});
            await execFileAsync(process.execPath, [sentryCli, 'sourcemaps', 'inject', ...directories], {cwd: projectRoot});

            expect(await readFile(bundle, 'utf8')).toMatch(/^\/\/# debugId=[\da-f]{8}(?:-[\da-f]{4}){3}-[\da-f]{12}$/mu);
            expect(
                createHash('sha256')
                    .update(await readFile(loader))
                    .digest('hex'),
            ).toBe(loaderSha256);
        } finally {
            await rm(projectRoot, {recursive: true, force: true});
        }
    });
});
