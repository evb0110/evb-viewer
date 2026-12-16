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

async function loadPackagedContentsModule(): Promise<IAssertPackagedAppContentsModule> {
    return import(pathToFileURL(resolve(process.cwd(), 'scripts/release/assert-packaged-app-contents.mjs')).href);
}

async function loadBuildArtifactHygieneModule(): Promise<IBuildArtifactHygieneModule> {
    return import(pathToFileURL(resolve(process.cwd(), 'scripts/check-build-artifacts-hygiene.mjs')).href);
}

describe('assert-packaged-app-contents', () => {
    it('scans the range worker and bundle contents using Windows ASAR names', async () => {
        const root = await mkdtemp(join(tmpdir(), 'evb-packaged-windows-lookup-'));
        const asarPath = join(root, 'app.asar');
        const bundleName = 'dist-electron\\main.js';
        const content = [
            ['dist-electron\\pdf-raster\\rangePdf.worker.js', 'export const worker = true;'],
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

    it('reports missing unpacked evb-qpdf.mjs under app.asar.unpacked/nuxt-output/public/wasm', async () => {
        const { EXPECTED_UNPACKED_DIST_ELECTRON, collectUnpackedViolations } = await loadPackagedContentsModule();
        const root = await mkdtemp(join(tmpdir(), 'evb-packaged-qpdf-unpacked-'));
        const asarPath = join(root, 'app.asar');
        const unpackedDistElectron = join(`${asarPath}.unpacked`, 'dist-electron');
        const unpackedWasmDir = join(`${asarPath}.unpacked`, 'nuxt-output', 'public', 'wasm');
        const unpackedDesktopWasmDir = join(`${asarPath}.unpacked`, 'resources', 'wasm');
        try {
            await mkdir(unpackedDistElectron, { recursive: true });
            await mkdir(unpackedWasmDir, { recursive: true });
            await mkdir(unpackedDesktopWasmDir, { recursive: true });
            await Promise.all(
                EXPECTED_UNPACKED_DIST_ELECTRON.map((file) =>
                    writeFile(join(unpackedDistElectron, file), file === 'package.json' ? '{"type":"module"}' : ''),
                ),
            );
            await writeFile(join(unpackedDesktopWasmDir, 'evb-pdf-image-combine-host.wasm'), '');
            await writeFile(join(unpackedWasmDir, 'evb-pdf-search.wasm'), '');
            await writeFile(join(unpackedWasmDir, 'evb-pdf-page-ops.wasm'), '');
            await writeFile(join(unpackedWasmDir, 'evb-pdf-tile.wasm'), '');
            await writeFile(join(unpackedWasmDir, 'evb-qpdf.wasm'), '');
            await writeFile(join(unpackedWasmDir, 'evb-tesseract.mjs'), '');
            await writeFile(join(unpackedWasmDir, 'evb-tesseract.wasm'), '');
            await writeFile(join(unpackedWasmDir, 'evb-tesseract-threads.mjs'), '');
            await writeFile(join(unpackedWasmDir, 'evb-tesseract-threads.wasm'), '');
            await writeFile(join(unpackedWasmDir, 'evb-scan-cleanup.wasm'), '');
            await writeFile(join(unpackedWasmDir, 'evb-scan-cleanup-threads.wasm'), '');
            await writeFile(join(unpackedWasmDir, 'evb-raster-io.wasm'), '');

            expect(collectUnpackedViolations(asarPath)).toEqual(['missing unpacked file: nuxt-output/public/wasm/evb-qpdf.mjs']);

            await writeFile(join(unpackedWasmDir, 'evb-qpdf.mjs'), '');
            await rm(join(unpackedWasmDir, 'evb-pdf-search.wasm'));

            expect(collectUnpackedViolations(asarPath)).toEqual(['missing unpacked file: nuxt-output/public/wasm/evb-pdf-search.wasm']);

            await writeFile(join(unpackedWasmDir, 'evb-pdf-search.wasm'), '');
            await rm(join(unpackedWasmDir, 'evb-scan-cleanup-threads.wasm'));

            expect(collectUnpackedViolations(asarPath)).toEqual([
                'missing unpacked file: nuxt-output/public/wasm/evb-scan-cleanup-threads.wasm',
            ]);

            await writeFile(join(unpackedWasmDir, 'evb-scan-cleanup-threads.wasm'), '');
            await rm(join(unpackedDesktopWasmDir, 'evb-pdf-image-combine-host.wasm'));

            expect(collectUnpackedViolations(asarPath)).toEqual(['missing unpacked file: resources/wasm/evb-pdf-image-combine-host.wasm']);
        } finally {
            await rm(root, {
                force: true,
                recursive: true,
            });
        }
    });

    it('requires both Rust raster workers and rejects legacy worker and asset snapshots', async () => {
        const { collectEntryViolations, REQUIRED_ASAR_ENTRIES } = await loadPackagedContentsModule();
        const notices = '/nuxt-output/public/licenses/THIRD-PARTY-NOTICES.txt';
        expect(collectEntryViolations(REQUIRED_ASAR_ENTRIES.filter((entry) => entry !== notices))).toContain(
            'missing required entry: ' + notices,
        );
        for (const name of ['entry.js', 'rangePdf.worker.js', 'sink.worker.js', 'index.html', 'preload.cjs']) {
            const target = '/dist-electron/pdf-raster/' + name;
            expect(collectEntryViolations(REQUIRED_ASAR_ENTRIES.filter((entry) => entry !== target))).toContain(
                'missing required entry: ' + target,
            );
        }
        for (const file of [
            'pdf/assets.json',
            'pdf/snapshot/pdf.worker.min.mjs',
            'pdf/standard_fonts/FoxitSans.pfb',
            'pdfjs/images/toolbar.svg',
        ]) {
            const target = '/nuxt-output/public/' + file;
            expect(collectEntryViolations([...REQUIRED_ASAR_ENTRIES, target])).toContain('forbidden entry present: ' + target);
        }
        expect(collectEntryViolations(['/dist-electron/pdf.worker.mjs'])).toContain(
            'complete or alternate PDF.js package content should not ship: /dist-electron/pdf.worker.mjs',
        );
    });

    it('rejects duplicate browser wasm/by-content entries and orphaned _nuxt WASM or test harness entries from desktop app.asar', async () => {
        const { collectEntryViolations } = await loadPackagedContentsModule();

        expect(
            collectEntryViolations([
                `/nuxt-output/public/wasm/by-content/${'a'.repeat(64)}/evb-qpdf.wasm`,
                '/dist-electron/ephemeral-session-entry.mjs',
                '/nuxt-output/public/_nuxt/evb-pdf-tile.C_3PdrSw.wasm',
                '/nuxt-output/public/_nuxt/evb-pdf-reader.yAcvFO3J.wasm',
            ]),
        ).toEqual(
            expect.arrayContaining([
                `forbidden entry present: /nuxt-output/public/wasm/by-content/${'a'.repeat(64)}/evb-qpdf.wasm`,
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
