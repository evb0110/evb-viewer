import {mkdir, mkdtemp, rm, writeFile} from 'node:fs/promises';
import {tmpdir} from 'node:os';
import {join, resolve} from 'node:path';
import {pathToFileURL} from 'node:url';

import {describe, expect, it} from 'vitest';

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
    collectPublicArtifactContentViolations: (content: string | Buffer, options: {target: string}) => string[];
}

async function loadPackagedContentsModule(): Promise<IAssertPackagedAppContentsModule> {
    return import(pathToFileURL(resolve(process.cwd(), 'scripts/release/assert-packaged-app-contents.mjs')).href);
}

async function loadBuildArtifactHygieneModule(): Promise<IBuildArtifactHygieneModule> {
    return import(pathToFileURL(resolve(process.cwd(), 'scripts/check-build-artifacts-hygiene.mjs')).href);
}

describe('assert-packaged-app-contents', () => {
    it('reports missing unpacked evb-qpdf.mjs under app.asar.unpacked/nuxt-output/public/wasm', async () => {
        const {EXPECTED_UNPACKED_DIST_ELECTRON, collectUnpackedViolations} = await loadPackagedContentsModule();
        const root = await mkdtemp(join(tmpdir(), 'evb-packaged-qpdf-unpacked-'));
        const asarPath = join(root, 'app.asar');
        const unpackedDistElectron = join(`${asarPath}.unpacked`, 'dist-electron');
        const unpackedWasmDir = join(`${asarPath}.unpacked`, 'nuxt-output', 'public', 'wasm');
        const unpackedDesktopWasmDir = join(`${asarPath}.unpacked`, 'resources', 'wasm');
        try {
            await mkdir(unpackedDistElectron, {recursive: true});
            await mkdir(unpackedWasmDir, {recursive: true});
            await mkdir(unpackedDesktopWasmDir, {recursive: true});
            await Promise.all(
                EXPECTED_UNPACKED_DIST_ELECTRON.map((file) =>
                    writeFile(join(unpackedDistElectron, file), file === 'package.json' ? '{"type":"module"}' : ''),
                ),
            );
            await writeFile(join(unpackedDesktopWasmDir, 'evb-pdf-image-combine-host.wasm'), '');
            await writeFile(join(unpackedWasmDir, 'evb-pdf-page-ops.wasm'), '');
            await writeFile(join(unpackedWasmDir, 'evb-qpdf.wasm'), '');
            await writeFile(join(unpackedWasmDir, 'evb-tesseract.mjs'), '');
            await writeFile(join(unpackedWasmDir, 'evb-tesseract.wasm'), '');
            await writeFile(join(unpackedWasmDir, 'evb-scan-cleanup.wasm'), '');
            await writeFile(join(unpackedWasmDir, 'evb-scan-cleanup-threads.wasm'), '');

            expect(collectUnpackedViolations(asarPath)).toEqual(['missing unpacked file: nuxt-output/public/wasm/evb-qpdf.mjs']);

            await writeFile(join(unpackedWasmDir, 'evb-qpdf.mjs'), '');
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

    it('rejects source maps and bundle metafiles', async () => {
        const {collectEntryViolations} = await loadPackagedContentsModule();

        expect(collectEntryViolations(['/dist-electron/main.js.map', '/dist-electron/preload.meta.json'])).toEqual(
            expect.arrayContaining([
                'source map should not ship: /dist-electron/main.js.map',
                'bundle metafile should not ship: /dist-electron/preload.meta.json',
            ]),
        );
    });

    it('rejects staged private source directories by bounded path matching', async () => {
        const {collectEntryViolations} = await loadPackagedContentsModule();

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
        const {collectPublicArtifactContentViolations} = await loadBuildArtifactHygieneModule();
        const token = `sntrys_${'a'.repeat(24)}`;
        const violations = collectPublicArtifactContentViolations(`const token=${token};`, {target: 'desktop'});

        expect(violations).toContain('remote auth credential');
        expect(JSON.stringify(violations)).not.toContain(token);
    });

    it('rejects every Sentry DSN from the desktop renderer', async () => {
        const {collectPublicArtifactContentViolations} = await loadBuildArtifactHygieneModule();

        expect(
            collectPublicArtifactContentViolations('fetch("https://browserkey@o123.ingest.us.sentry.io/456")', {
                target: 'desktop-renderer',
            }),
        ).toContain('web Sentry ingest endpoint in desktop renderer');
        expect(collectPublicArtifactContentViolations('export const clean = true;', {target: 'desktop-renderer'})).toEqual([]);
    });
});
