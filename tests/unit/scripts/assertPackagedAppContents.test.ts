import { spawnSync } from 'node:child_process';
import { mkdir, mkdtemp, rm, writeFile } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join, resolve } from 'node:path';
import { pathToFileURL } from 'node:url';

import { describe, expect, it } from 'vitest';

interface IAssertPackagedAppContentsModule {
    EXPECTED_UNPACKED_DIST_ELECTRON: string[];
    FORBIDDEN_EXACT_ENTRIES: string[];
    REQUIRED_ASAR_ENTRIES: string[];
    REQUIRED_ASAR_PREFIXES: string[];
    collectEntryViolations: (entries: string[]) => string[];
    collectUnpackedViolations: (asarPath: string) => string[];
    normalizeAsarEntries: (entries: string[]) => string[];
}

interface IBuildArtifactHygieneModule {
    collectPublicArtifactContentViolations: (content: string | Buffer, options: { target: string }) => string[];
}

interface IWasmArtifactsModule {
    DESKTOP_VIEWER_WASM: string[];
    REQUIRED_WEB_WASM_ASSETS: Array<{ relativePath: string }>;
}

async function loadPackagedContentsModule(): Promise<IAssertPackagedAppContentsModule> {
    return import(pathToFileURL(resolve(process.cwd(), 'scripts/release/assert-packaged-app-contents.mjs')).href);
}

async function loadBuildArtifactHygieneModule(): Promise<IBuildArtifactHygieneModule> {
    return import(pathToFileURL(resolve(process.cwd(), 'scripts/check-build-artifacts-hygiene.mjs')).href);
}

async function loadWasmArtifactsModule(): Promise<IWasmArtifactsModule> {
    return import(pathToFileURL(resolve(process.cwd(), 'scripts/wasm-artifacts.mjs')).href);
}

describe('assert-packaged-app-contents', () => {
    it('scans desktop main and chunk bundle contents using Windows ASAR names', async () => {
        const root = await mkdtemp(join(tmpdir(), 'evb-packaged-windows-lookup-'));
        const asarPath = join(root, 'app.asar');
        const bundleName = 'dist-electron\\main.js';
        const content = [
            ['dist-electron\\main-chunk-startup-1234.js', 'export const ok = true;'],
            [bundleName, `const token = "sntrys_${'a'.repeat(24)}";`],
        ];
        const script = resolve('scripts/release/assert-packaged-app-contents.mjs');
        const scriptUrl = pathToFileURL(script).href;
        try {
            await writeFile(asarPath, '');
            const asarFixture = `
                const content = new Map(${JSON.stringify(content)});
                export const listPackage = () => [...content.keys()];
                export function extractFile(_archive, name) {
                    if (!content.has(name)) throw new Error('No Windows ASAR entry named ' + name);
                    return Buffer.from(content.get(name));
                }
            `;
            const modules = {
                '@electron/asar': asarFixture,
                'node:path': "import path from 'node:path'; export default {...path, normalize: path.win32.normalize};",
                '../desktopWasmManifest.mjs':
                    'export function assertPackagedBrowserWasmAliases() {} export function assertPackagedDesktopWasm() {} export function readDesktopWasmManifest() {}',
            };
            const preload = `
                import {registerHooks} from 'node:module';
                const modules = ${JSON.stringify(modules)};
                registerHooks({resolve(specifier, context, next) {
                    if (context.parentURL === ${JSON.stringify(scriptUrl)} && Object.hasOwn(modules, specifier)) {
                        return {url: 'data:text/javascript,' + encodeURIComponent(modules[specifier]), shortCircuit: true};
                    }
                    return next(specifier, context);
                }});
            `;
            const result = spawnSync(process.execPath, ['--import', `data:text/javascript,${encodeURIComponent(preload)}`, script, root], {
                cwd: root,
                encoding: 'utf8',
            });

            expect(result.status, result.stderr).toBe(1);
            expect(result.stderr).toContain('forbidden ASAR content in /dist-electron/main.js: remote auth credential');
        } finally {
            await rm(root, { recursive: true, force: true });
        }
    });

    it('requires only the 4 desktop viewer WASM files and dist-electron/package.json in app.asar.unpacked', async () => {
        const { EXPECTED_UNPACKED_DIST_ELECTRON, collectUnpackedViolations } = await loadPackagedContentsModule();
        const { DESKTOP_VIEWER_WASM, REQUIRED_WEB_WASM_ASSETS } = await loadWasmArtifactsModule();
        expect(REQUIRED_WEB_WASM_ASSETS.map((asset) => asset.relativePath).sort()).toEqual([
            'wasm/evb-djvu.wasm',
            'wasm/evb-engine-threads.wasm',
            'wasm/evb-engine.wasm',
            'wasm/evb-pdf-reader.wasm',
            'wasm/evb-pdf-search.wasm',
            'wasm/evb-pdf-tile.wasm',
        ]);
        expect(DESKTOP_VIEWER_WASM).toEqual(['evb-pdf-reader.wasm', 'evb-pdf-tile.wasm', 'evb-pdf-search.wasm', 'evb-djvu.wasm']);

        const root = await mkdtemp(join(tmpdir(), 'evb-packaged-unpacked-'));
        const asarPath = join(root, 'app.asar');
        const unpackedDistElectron = join(`${asarPath}.unpacked`, 'dist-electron');
        const unpackedWasmDir = join(`${asarPath}.unpacked`, 'nuxt-output', 'public', 'wasm');
        try {
            await mkdir(unpackedDistElectron, { recursive: true });
            await mkdir(unpackedWasmDir, { recursive: true });
            await Promise.all(
                EXPECTED_UNPACKED_DIST_ELECTRON.map((file) =>
                    writeFile(join(unpackedDistElectron, file), file === 'package.json' ? '{"type":"module"}' : ''),
                ),
            );
            await Promise.all(DESKTOP_VIEWER_WASM.map((file) => writeFile(join(unpackedWasmDir, file), '')));

            expect(collectUnpackedViolations(asarPath)).toEqual([]);

            await rm(join(unpackedWasmDir, 'evb-pdf-search.wasm'));
            expect(collectUnpackedViolations(asarPath)).toEqual(['missing unpacked file: nuxt-output/public/wasm/evb-pdf-search.wasm']);

            await writeFile(join(unpackedWasmDir, 'evb-pdf-search.wasm'), '');
            await writeFile(join(unpackedWasmDir, 'evb-qpdf.wasm'), '');
            await writeFile(join(unpackedWasmDir, 'evb-engine.wasm'), '');
            expect(collectUnpackedViolations(asarPath)).toEqual([
                'unexpected unpacked file: nuxt-output/public/wasm/evb-engine.wasm',
                'unexpected unpacked file: nuxt-output/public/wasm/evb-qpdf.wasm',
            ]);

            await rm(join(unpackedWasmDir, 'evb-qpdf.wasm'));
            await rm(join(unpackedWasmDir, 'evb-engine.wasm'));
            await writeFile(join(unpackedDistElectron, 'pdf-search-worker.js'), '');
            expect(collectUnpackedViolations(asarPath)).toEqual(['unexpected unpacked file: dist-electron/pdf-search-worker.js']);

            await rm(join(unpackedDistElectron, 'pdf-search-worker.js'));
            await mkdir(join(`${asarPath}.unpacked`, 'resources', 'wasm'), { recursive: true });
            expect(collectUnpackedViolations(asarPath)).toEqual(['forbidden unpacked directory: resources/wasm']);
        } finally {
            await rm(root, {
                force: true,
                recursive: true,
            });
        }
    });

    it('requires desktop viewer WASM and notices while rejecting retired worker bundles, pdf-raster, and obsolete C/WASM engines', async () => {
        const { collectEntryViolations, REQUIRED_ASAR_ENTRIES } = await loadPackagedContentsModule();
        const validEntries = [...REQUIRED_ASAR_ENTRIES, '/dist-electron/main-chunk-startup-abc123.js'];
        expect(collectEntryViolations(validEntries)).toEqual([]);

        const notices = '/nuxt-output/public/licenses/THIRD-PARTY-NOTICES.txt';
        expect(collectEntryViolations(validEntries.filter((entry) => entry !== notices))).toContain('missing required entry: ' + notices);

        for (const name of ['entry.js', 'rangePdf.worker.js', 'sink.worker.js', 'index.html', 'preload.cjs']) {
            const target = '/dist-electron/pdf-raster/' + name;
            expect(collectEntryViolations([...validEntries, target])).toContain('forbidden entry present: ' + target);
        }

        for (const workerBundle of [
            '/dist-electron/desktop-engine-host.js',
            '/dist-electron/pdf-search-worker.js',
            '/dist-electron/scan-cleanup-engine-worker.js',
            '/dist-electron/ocr-engine-worker.js',
            '/dist-electron/djvu-engine-worker.js',
        ]) {
            expect(collectEntryViolations([...validEntries, workerBundle])).toContain('unexpected dist-electron entry: ' + workerBundle);
        }

        for (const retiredWasm of [
            '/nuxt-output/public/wasm/evb-qpdf.wasm',
            '/nuxt-output/public/wasm/evb-qpdf.mjs',
            '/nuxt-output/public/wasm/evb-tesseract.wasm',
            '/nuxt-output/public/wasm/evb-tesseract.mjs',
            '/nuxt-output/public/wasm/evb-tesseract-threads.wasm',
            '/nuxt-output/public/wasm/evb-tesseract-5.5.3-r5.wasm',
            '/nuxt-output/public/wasm/evb-djvulibre.wasm',
            '/nuxt-output/public/wasm/evb-djvulibre.mjs',
            '/nuxt-output/public/wasm/evb-scan-cleanup.wasm',
            '/nuxt-output/public/wasm/evb-scan-cleanup-threads.wasm',
            '/nuxt-output/public/wasm/evb-pdf-page-ops.wasm',
            '/nuxt-output/public/wasm/evb-pdf-image-combine-host.wasm',
            '/nuxt-output/public/wasm/evb-raster-io.wasm',
            '/nuxt-output/public/wasm/evb-engine.wasm',
            '/nuxt-output/public/wasm/evb-engine-threads.wasm',
            '/resources/wasm/evb-pdf-image-combine-host.wasm',
        ]) {
            expect(collectEntryViolations([...validEntries, retiredWasm])).toContain('forbidden entry present: ' + retiredWasm);
        }

        for (const file of [
            'pdf/assets.json',
            'pdf/snapshot/pdf.worker.min.mjs',
            'pdf/standard_fonts/FoxitSans.pfb',
            'pdfjs/images/toolbar.svg',
        ]) {
            const target = '/nuxt-output/public/' + file;
            expect(collectEntryViolations([...validEntries, target])).toContain('forbidden entry present: ' + target);
        }
        expect(collectEntryViolations(['/dist-electron/pdf.worker.mjs'])).toContain(
            'complete or alternate PDF.js package content should not ship: /dist-electron/pdf.worker.mjs',
        );
    });

    it('rejects duplicate browser wasm/by-content entries and orphaned _nuxt WASM or test harness entries from desktop app.asar', async () => {
        const { collectEntryViolations } = await loadPackagedContentsModule();

        expect(
            collectEntryViolations([
                `/nuxt-output/public/wasm/by-content/${'a'.repeat(64)}/evb-pdf-reader.wasm`,
                '/dist-electron/ephemeral-session-entry.mjs',
                '/nuxt-output/public/_nuxt/evb-pdf-tile.C_3PdrSw.wasm',
                '/nuxt-output/public/_nuxt/evb-pdf-reader.yAcvFO3J.wasm',
            ]),
        ).toEqual(
            expect.arrayContaining([
                `forbidden entry present: /nuxt-output/public/wasm/by-content/${'a'.repeat(64)}/evb-pdf-reader.wasm`,
                'forbidden entry present: /dist-electron/ephemeral-session-entry.mjs',
                'forbidden entry present: /nuxt-output/public/_nuxt/evb-pdf-tile.C_3PdrSw.wasm',
                'forbidden entry present: /nuxt-output/public/_nuxt/evb-pdf-reader.yAcvFO3J.wasm',
            ]),
        );
    });

    it('rejects source maps and bundle metafiles', async () => {
        const { collectEntryViolations } = await loadPackagedContentsModule();

        expect(collectEntryViolations(['/dist-electron/main.js.map', '/dist-electron/preload.meta.json'])).toEqual(
            expect.arrayContaining([
                'source map should not ship: /dist-electron/main.js.map',
                'bundle metafile should not ship: /dist-electron/preload.meta.json',
            ]),
        );
    });

    it('rejects staged private source directories by bounded path matching', async () => {
        const { collectEntryViolations } = await loadPackagedContentsModule();

        expect(
            collectEntryViolations([
                '/dist-electron/private-sourcemaps/release/sources/main.ts',
                '/nuxt-output/public/.tmp/sentry-sources/app.ts',
            ]),
        ).toEqual(
            expect.arrayContaining([
                'private staging path should not ship: /dist-electron/private-sourcemaps/release/sources/main.ts',
                'private staging path should not ship: /nuxt-output/public/.tmp/sentry-sources/app.ts',
            ]),
        );
    });

    it('rejects tokens without returning their values', async () => {
        const { collectPublicArtifactContentViolations } = await loadBuildArtifactHygieneModule();
        const token = `sntrys_${'a'.repeat(24)}`;
        const violations = collectPublicArtifactContentViolations(`const token=${token};`, { target: 'desktop' });

        expect(violations).toContain('remote auth credential');
        expect(JSON.stringify(violations)).not.toContain(token);
    });

    it('rejects every Sentry DSN from the desktop renderer', async () => {
        const { collectPublicArtifactContentViolations } = await loadBuildArtifactHygieneModule();

        expect(
            collectPublicArtifactContentViolations('fetch("https://browserkey@o123.ingest.us.sentry.io/456")', {
                target: 'desktop-renderer',
            }),
        ).toContain('web Sentry ingest endpoint in desktop renderer');
        expect(collectPublicArtifactContentViolations('export const clean = true;', { target: 'desktop-renderer' })).toEqual([]);
    });
});
