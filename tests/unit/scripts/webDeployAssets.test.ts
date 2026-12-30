import { copyFile, link, mkdir, mkdtemp, readFile, rm, writeFile } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import path from 'node:path';
import { afterAll, beforeAll, describe, expect, it } from 'vitest';
import type { browserWasmPath } from '@app/platform/browser/browserWasmAssets';
import { readStagedBrowserWasmCohorts, stageBrowserWasmCohorts } from '@scripts/stage-browser-wasm.mjs';
import { getPrebuiltWasmPublicPaths, PREBUILT_WASM_FILES } from '@scripts/wasm-artifacts.mjs';
import { assertRouteShellModulePreloads } from '@scripts/lib/routeShellModulePreloads.mjs';

import {
    REQUIRED_WEB_DEPLOY_ASSETS,
    REQUIRED_WEB_OUTPUT_CONTRACTS,
    REQUIRED_WEB_WASM_ASSETS,
    assertInitialRendererDependencyGraph,
    collectWebDeployOutputViolations,
    parseWebDeployAssetOptions,
    validateVercelStaticOutput,
    validateWebDeployAssets,
} from '@scripts/check-web-deploy-assets.mjs';

let wasmFixtureRoot: string;
const wasmMapPath = 'app/platform/browser/browserWasmAssets.generated.json';
const canonicalWasmPaths = new Set([
    ...REQUIRED_WEB_WASM_ASSETS.map(({ relativePath }) => relativePath),
    ...PREBUILT_WASM_FILES.flatMap(getPrebuiltWasmPublicPaths).map((relativePath) => relativePath.replace(/^public\//u, '')),
]);
let wasmFixturePaths = new Set<string>();
let stagedCohortKeyByName = new Map<string, string>();

function stagedCohortKey(name: Parameters<typeof browserWasmPath>[0]) {
    const key = stagedCohortKeyByName.get(name);
    if (!key) {
        throw new Error(`Missing staged cohort key for ${name}`);
    }
    return key;
}

beforeAll(async () => {
    // Keep real WASM bytes once, on the same volume as the disposable projects,
    // and stage cohorts inside the fixture root from the canonical public/wasm/ files.
    wasmFixtureRoot = await mkdtemp(path.join(tmpdir(), 'evb-web-wasm-'));
    for (const relativePath of canonicalWasmPaths) {
        const destination = path.join(wasmFixtureRoot, 'public', relativePath);
        await mkdir(path.dirname(destination), { recursive: true });
        await copyFile(path.join(process.cwd(), 'public', relativePath), destination);
    }
    stageBrowserWasmCohorts(wasmFixtureRoot);
    const cohorts = readStagedBrowserWasmCohorts(wasmFixtureRoot);
    stagedCohortKeyByName = new Map(cohorts.flatMap(({ members }) => members.map(({ name, key }) => [name, key])));
    wasmFixturePaths = new Set([...canonicalWasmPaths, ...stagedCohortKeyByName.values()]);
});

afterAll(async () => {
    await rm(wasmFixtureRoot, {
        force: true,
        recursive: true,
    });
});

async function createTempProject() {
    const tempRoot = await mkdtemp(path.join(tmpdir(), 'evb-web-assets-'));
    const roots = ['public', 'nuxt-output/public', '.vercel/output/static'];
    await mkdir(path.join(tempRoot, path.dirname(wasmMapPath)), { recursive: true });
    await copyFile(path.join(wasmFixtureRoot, wasmMapPath), path.join(tempRoot, wasmMapPath));

    for (const root of roots) {
        await mkdir(path.join(tempRoot, root, 'wasm'), { recursive: true });
    }

    for (const relativePath of wasmFixturePaths) {
        const sourcePath = path.join(wasmFixtureRoot, 'public', relativePath);
        for (const root of roots) {
            // These fixtures only read or unlink WASM files. Separate directory
            // entries preserve deletion checks without rewriting ~40 MiB per case.
            const target = path.join(tempRoot, root, relativePath);
            await mkdir(path.dirname(target), { recursive: true });
            await link(sourcePath, target);
        }
    }

    for (const asset of REQUIRED_WEB_DEPLOY_ASSETS) {
        if (wasmFixturePaths.has(asset.relativePath)) {
            continue;
        }
        for (const root of roots) {
            const assetPath = path.join(tempRoot, root, asset.relativePath);
            await mkdir(path.dirname(assetPath), { recursive: true });
            await writeFile(assetPath, 'required web asset', 'utf8');
        }
    }
    for (const root of roots.slice(1)) {
        for (const relativePath of REQUIRED_WEB_OUTPUT_CONTRACTS) {
            const target = path.join(tempRoot, root, relativePath);
            await mkdir(path.dirname(target), { recursive: true });
            await writeFile(target, '<!doctype html>', 'utf8');
        }
    }

    return tempRoot;
}

describe('web deploy assets check', () => {
    it('rejects shipped PDF.js packages and runtime payloads while allowing non-PDF runtime vendors', async () => {
        const tempRoot = await mkdtemp(path.join(tmpdir(), 'evb-web-output-scan-'));
        try {
            await mkdir(path.join(tempRoot, 'pdf/cmaps'), { recursive: true });
            await mkdir(path.join(tempRoot, 'pdf/wasm'), { recursive: true });
            await mkdir(path.join(tempRoot, 'pdfjs/web'), { recursive: true });
            await mkdir(path.join(tempRoot, 'vendor/pdfjs-dist/package'), { recursive: true });
            await mkdir(path.join(tempRoot, 'vendor/pdfjs-dist-codex-preview/build'), { recursive: true });
            await mkdir(path.join(tempRoot, 'vendor/djvujs'), { recursive: true });
            await writeFile(path.join(tempRoot, 'pdfjs-dist.tgz'), 'archive');
            await writeFile(path.join(tempRoot, 'vendor/pdfjs-dist/package/pdf.mjs'), 'package');
            await writeFile(path.join(tempRoot, 'vendor/pdfjs-dist-codex-preview/build/pdf.mjs'), 'preview package');
            await writeFile(path.join(tempRoot, 'vendor/djvujs/djvu.js'), 'runtime vendor');
            await writeFile(path.join(tempRoot, 'pdf/cmaps/78-H.bcmap'), 'cmap');
            await writeFile(path.join(tempRoot, 'pdf/wasm/openjpeg.wasm'), 'wasm');
            await writeFile(path.join(tempRoot, 'pdf/pdf.worker.min.mjs'), 'worker');
            await writeFile(path.join(tempRoot, 'pdf/pdf.sandbox.mjs'), 'alternate');
            await writeFile(path.join(tempRoot, 'pdf/pdf.d.mts'), 'declaration');
            await writeFile(path.join(tempRoot, 'pdf/pdf.mjs.map'), 'map');
            await writeFile(path.join(tempRoot, 'pdf/pdf_viewer.mjs.map'), 'map');
            await writeFile(path.join(tempRoot, 'pdfjs/web/viewer.mjs'), 'viewer');
            await expect(collectWebDeployOutputViolations(tempRoot)).resolves.toEqual([
                'pdf/cmaps/78-H.bcmap',
                'pdf/pdf.d.mts',
                'pdf/pdf.mjs.map',
                'pdf/pdf.sandbox.mjs',
                'pdf/pdf.worker.min.mjs',
                'pdf/pdf_viewer.mjs.map',
                'pdf/wasm/openjpeg.wasm',
                'pdfjs-dist.tgz',
                'pdfjs/web/viewer.mjs',
                'vendor/pdfjs-dist-codex-preview/build/pdf.mjs',
                'vendor/pdfjs-dist/package/pdf.mjs',
            ]);
        } finally {
            await rm(tempRoot, {
                force: true,
                recursive: true,
            });
        }
    });

    it('validates all staged WASM modules in the flat and versioned web outputs', async () => {
        const flatWasm = [
            'evb-djvu.wasm',
            'evb-engine-threads.wasm',
            'evb-engine.wasm',
            'evb-pdf-reader.wasm',
            'evb-pdf-search.wasm',
            'evb-pdf-tile.wasm',
        ] as const;
        const hostedWasm = [
            'evb-djvu.wasm',
            'evb-engine-threads.wasm',
            'evb-engine.wasm',
            'evb-pdf-search.wasm',
            'evb-pdf-tile.wasm',
        ] as const;
        const flat = flatWasm.map((name) => path.join('wasm', name));
        const cohort = hostedWasm.map(stagedCohortKey).map((key) => path.normalize(key));
        const tempRoot = await createTempProject();
        try {
            const outputRoots = ['nuxt-output/public', '.vercel/output/static'];
            const { outputResults } = await validateWebDeployAssets({ projectRoot: tempRoot, outputRoots });
            expect(outputResults.map(({ root }) => root)).toEqual(outputRoots);
            for (const { root, assets } of outputResults) {
                const paths = assets
                    .filter((asset) => asset.path.endsWith('.wasm'))
                    .map((asset) => path.relative(path.join(tempRoot, root), asset.path));
                const expected = root === 'nuxt-output/public' ? [...flat, ...cohort] : [...cohort];
                expect(paths.sort()).toEqual(expected.sort());
            }
        } finally {
            await rm(tempRoot, { recursive: true, force: true });
        }
    });

    it.each([
        { outputRoot: 'nuxt-output/public', wasmPath: () => 'wasm/evb-pdf-tile.wasm' },
        { outputRoot: '.vercel/output/static', wasmPath: () => stagedCohortKey('evb-pdf-tile.wasm') },
    ])('rejects a missing WASM module or missing notices in $outputRoot', async ({ outputRoot, wasmPath }) => {
        const tempRoot = await createTempProject();
        try {
            const validate = () => validateWebDeployAssets({ projectRoot: tempRoot, outputRoots: [outputRoot] });
            const wasmFile = wasmPath();
            const target = path.join(tempRoot, outputRoot, wasmFile);
            await rm(target);
            await expect(validate()).rejects.toThrow(`Missing web build output ${outputRoot} asset: ${wasmFile}`);
            await link(path.join(wasmFixtureRoot, 'public', wasmFile), target);

            const notices = 'licenses/THIRD-PARTY-NOTICES.txt';
            await rm(path.join(tempRoot, outputRoot, notices));
            await expect(validate()).rejects.toThrow(`Missing web build output ${outputRoot} asset: ${notices}`);
        } finally {
            await rm(tempRoot, { recursive: true, force: true });
        }
    });

    it('rejects a replaced hosted pinned D9 tile engine', async () => {
        const tempRoot = await createTempProject();
        try {
            const tile = path.join(tempRoot, '.vercel/output/static', stagedCohortKey('evb-pdf-tile.wasm'));
            await rm(tile);
            await copyFile(path.join(wasmFixtureRoot, 'public', 'wasm/evb-pdf-reader.wasm'), tile);
            await expect(validateWebDeployAssets({ projectRoot: tempRoot, outputRoots: ['.vercel/output/static'] })).rejects.toThrow(
                /differs from the browser WASM map|does not match its pinned size and SHA-256/u,
            );
        } finally {
            await rm(tempRoot, { recursive: true, force: true });
        }
    });

    it.each([
        { outputRoot: 'nuxt-output/public', relativePath: () => 'wasm/evb-engine.wasm' },
        { outputRoot: '.vercel/output/static', relativePath: () => stagedCohortKey('evb-engine.wasm') },
    ])('refuses a deployed engine whose imports differ from the ABI in $outputRoot', async ({ outputRoot, relativePath }) => {
        const tempRoot = await createTempProject();
        try {
            // A zero-import module, such as evb-pdf-search, lacks the host imports evb-engine binds.
            const engine = path.join(tempRoot, outputRoot, relativePath());
            await rm(engine);
            await copyFile(path.join(wasmFixtureRoot, 'public', 'wasm/evb-pdf-search.wasm'), engine);
            await expect(validateWebDeployAssets({ projectRoot: tempRoot, outputRoots: [outputRoot] })).rejects.toThrow(
                /evb-engine\.wasm: import "evb_host\.evb_host_\w+" kind expected func, got absent/u,
            );
        } finally {
            await rm(tempRoot, {
                force: true,
                recursive: true,
            });
        }
    });

    it('reports each private map, staged source and credential in Vercel output', async () => {
        const tempRoot = await createTempProject();
        try {
            const root = path.join(tempRoot, '.vercel/output/static');
            const map = path.join('_nuxt', 'app.js.map');
            const source = path.join('private-sourcemaps', 'sources', 'app.ts');
            const script = path.join('_nuxt', 'app.js');
            await mkdir(path.join(root, path.dirname(map)), { recursive: true });
            await mkdir(path.join(root, path.dirname(source)), { recursive: true });
            await writeFile(path.join(root, map), '{}');
            await writeFile(path.join(root, source), 'private source');
            await writeFile(path.join(root, script), `const token="sntrys_${'a'.repeat(24)}";`);

            const validation = validateWebDeployAssets({ env: { VERCEL: '1' }, projectRoot: tempRoot });
            await expect(validation).rejects.toThrow(`${map}: forbidden path`);
            await expect(validation).rejects.toThrow(`${source}: forbidden path`);
            await expect(validation).rejects.toThrow(`${script}: remote auth credential`);
        } finally {
            await rm(tempRoot, { recursive: true, force: true });
        }
    });

    it('rejects forbidden dependencies reached through static initial imports', async () => {
        const tempRoot = await createTempProject();
        const outputRoot = path.join(tempRoot, 'nuxt-output/public');
        try {
            await mkdir(path.join(outputRoot, '_nuxt'), { recursive: true });
            await writeFile(path.join(outputRoot, 'index.html'), '<link rel="modulepreload" href="/_nuxt/entry.js">', 'utf8');
            await writeFile(path.join(outputRoot, '_nuxt/entry.js'), 'import "./shared.js"; import("./lazy.js");', 'utf8');
            await writeFile(path.join(outputRoot, '_nuxt/shared.js'), 'export {value} from "./vendor.js";', 'utf8');
            await writeFile(path.join(outputRoot, '_nuxt/vendor.js'), 'export const value = "pdf-lib";', 'utf8');
            await writeFile(path.join(outputRoot, '_nuxt/lazy.js'), 'export const value = "utif";', 'utf8');

            await expect(assertInitialRendererDependencyGraph(outputRoot)).rejects.toThrow(
                'Initial renderer dependency graph contains pdf-lib: /_nuxt/vendor.js',
            );
        } finally {
            await rm(tempRoot, {
                force: true,
                recursive: true,
            });
        }
    });

    it('rejects a route shell that modulepreloads a worker script or exceeds the preload budget', async () => {
        const outputRoot = await mkdtemp(path.join(tmpdir(), 'evb-route-shells-'));
        const shell = (preloads: string[]) =>
            `<script type="module" src="/_nuxt/entry.js"></script>${preloads.map((href) => `<link rel="modulepreload" href="${href}">`).join('')}`;
        try {
            await mkdir(path.join(outputRoot, '_nuxt'), { recursive: true });
            await writeFile(path.join(outputRoot, '_nuxt/entry.js'), 'import "./shared.js";', 'utf8');
            await writeFile(path.join(outputRoot, '_nuxt/shared.js'), 'export const value = 1;', 'utf8');
            await writeFile(
                path.join(outputRoot, '_nuxt/client.js'),
                'export const start = () => new Worker(new URL(new URL(`search.worker-a1.js`, import.meta.url).href, import.meta.url), {type: `module`});',
                'utf8',
            );
            await writeFile(path.join(outputRoot, '_nuxt/search.worker-a1.js'), 'self.onmessage = () => undefined;', 'utf8');

            await writeFile(path.join(outputRoot, 'index.html'), shell(['/_nuxt/entry.js', '/_nuxt/search.worker-a1.js']), 'utf8');
            await expect(assertRouteShellModulePreloads(outputRoot)).rejects.toThrow(
                'index.html modulepreloads worker scripts: /_nuxt/search.worker-a1.js',
            );

            await writeFile(path.join(outputRoot, 'index.html'), shell(['/_nuxt/entry.js', '/_nuxt/shared.js']), 'utf8');
            await expect(assertRouteShellModulePreloads(outputRoot)).resolves.toHaveLength(1);
            await expect(assertRouteShellModulePreloads(outputRoot, 10)).rejects.toThrow(
                'index.html modulepreloads 44 bytes of JS, over the 10 byte budget',
            );
        } finally {
            await rm(outputRoot, {
                force: true,
                recursive: true,
            });
        }
    });

    it('marks desktop-only builds to skip only the Nitro Node server boot probe', () => {
        expect(parseWebDeployAssetOptions([], { EVB_DESKTOP_ONLY_BUILD: '1' })).toEqual({
            desktopOnly: true,
            outputRoots: ['nuxt-output/public'],
            vercelOutput: false,
        });
        expect(parseWebDeployAssetOptions([], {})).toEqual({
            desktopOnly: false,
            outputRoots: ['nuxt-output/public'],
            vercelOutput: false,
        });
        expect(parseWebDeployAssetOptions(['--vercel-output'], { EVB_DESKTOP_ONLY_BUILD: '1' })).toEqual({
            desktopOnly: false,
            outputRoots: ['.vercel/output/static'],
            vercelOutput: true,
        });
    });

    it('enforces static-only Vercel output with no serverless functions or fallback route', async () => {
        const tempRoot = await mkdtemp(path.join(tmpdir(), 'evb-vercel-static-'));
        const outputDir = path.join(tempRoot, '.vercel/output');
        const configPath = path.join(outputDir, 'config.json');
        const validConfig = {
            version: 3,
            routes: [
                {
                    src: '/wasm/by-content/(.*)',
                    headers: {
                        'Content-Security-Policy': "default-src 'self'",
                        'cache-control': 'public, max-age=31536000, immutable',
                    },
                    continue: true,
                },
                { handle: 'filesystem' },
            ],
        };
        try {
            await mkdir(outputDir, { recursive: true });
            await writeFile(configPath, JSON.stringify(validConfig), 'utf8');
            await expect(validateVercelStaticOutput({ projectRoot: tempRoot })).resolves.toBeUndefined();

            await writeFile(
                configPath,
                JSON.stringify({
                    ...validConfig,
                    routes: [...validConfig.routes, { src: '/(.*)', dest: '/__fallback' }],
                }),
                'utf8',
            );
            await expect(validateVercelStaticOutput({ projectRoot: tempRoot })).rejects.toThrow(
                'Vercel static output must not route to a fallback function',
            );

            await writeFile(configPath, JSON.stringify(validConfig), 'utf8');
            await mkdir(path.join(outputDir, 'functions'), { recursive: true });
            await expect(validateVercelStaticOutput({ projectRoot: tempRoot })).rejects.toThrow(
                'Vercel static output must not contain a serverless functions directory',
            );
        } finally {
            await rm(tempRoot, {
                force: true,
                recursive: true,
            });
        }
    });

    it('attributes the linked wasi-libc and musl runtime in third-party notices for evb-engine-threads.wasm', async () => {
        const wasmArtifactsSource = await readFile(path.resolve('scripts/wasm-artifacts.mjs'), 'utf8');
        expect(wasmArtifactsSource).toContain('crt1-reactor.o');
        const desktopNotice = await readFile(path.resolve('resources/third-party-notices/THIRD-PARTY-NOTICES.md'), 'utf8');
        const repoNotice = await readFile(path.resolve('THIRD_PARTY_NOTICES.md'), 'utf8');
        const consolidatedNotice = await readFile(path.resolve('public/licenses/THIRD-PARTY-NOTICES.txt'), 'utf8');
        const wasiLicense = await readFile(path.resolve('resources/third-party-notices/licenses/wasi-libc.txt'), 'utf8');
        const muslLicense = await readFile(path.resolve('resources/third-party-notices/licenses/musl.txt'), 'utf8');

        for (const text of [desktopNotice, repoNotice, consolidatedNotice]) {
            expect(text).toContain('wasi-libc');
            expect(text).toContain('musl');
        }
        expect(wasiLicense).toContain('wasi-libc');
        expect(muslLicense).toContain('Rich Felker');
        expect(consolidatedNotice).toContain('Rich Felker');
        expect(consolidatedNotice).toContain('LICENSE: wasi-libc & musl');
    });

    it('attributes T3 Code across root, desktop, and consolidated third-party notices', async () => {
        const rootNotice = await readFile(path.resolve('NOTICE'), 'utf8');
        const repoNotice = await readFile(path.resolve('THIRD_PARTY_NOTICES.md'), 'utf8');
        const desktopNotice = await readFile(path.resolve('resources/third-party-notices/THIRD-PARTY-NOTICES.md'), 'utf8');
        const consolidatedNotice = await readFile(path.resolve('public/licenses/THIRD-PARTY-NOTICES.txt'), 'utf8');
        const t3License = await readFile(path.resolve('resources/third-party-notices/licenses/T3-Code-MIT.txt'), 'utf8');

        for (const text of [rootNotice, repoNotice, desktopNotice, consolidatedNotice]) {
            expect(text).toContain('pingdotgg/t3code');
            expect(text).toContain('T3 Tools Inc.');
        }
        for (const text of [repoNotice, desktopNotice, consolidatedNotice]) {
            expect(text).toContain('desktop/src/assistant/models.rs');
            expect(text).toContain('t3ModelManifest.json');
        }
        expect(t3License).toContain('Copyright (c) 2026 T3 Tools Inc.');
        expect(consolidatedNotice).toContain('LICENSE: T3 Code');
    });
});
