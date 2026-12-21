import { copyFile, link, mkdir, mkdtemp, readFile, rm, writeFile } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import path, { resolve } from 'node:path';
import { pathToFileURL } from 'node:url';
import { afterAll, beforeAll, describe, expect, it } from 'vitest';
import type { browserWasmPath } from '@app/platform/browser/browserWasmAssets';
import { readStagedBrowserWasmCohorts, stageBrowserWasmCohorts } from '@scripts/stage-browser-wasm.mjs';
import { getPrebuiltWasmPublicPaths, PREBUILT_WASM_FILES } from '@scripts/wasm-artifacts.mjs';
import { assertRouteShellModulePreloads } from '@scripts/lib/routeShellModulePreloads.mjs';

interface IWebDeployAssetsModule {
    REQUIRED_WEB_DEPLOY_ASSETS: Array<{ relativePath: string }>;
    REQUIRED_WEB_OUTPUT_CONTRACTS: string[];
    REQUIRED_WEB_WASM_ASSETS: Array<{ relativePath: string }>;
    getExpectedWebDeployOutputRoots: (env?: NodeJS.ProcessEnv) => string[];
    getNodeServerBootTiming: (platform?: NodeJS.Platform) => {
        healthDeadlineMs: number;
        listeningDeadlineMs: number;
        shutdownTimeoutMs: number;
    };
    parseWebDeployAssetOptions: (
        rawArgs?: string[],
        env?: NodeJS.ProcessEnv,
    ) => {
        desktopOnly: boolean;
        outputRoots: string[];
        vercelOutput: boolean;
    };
    assertInitialRendererDependencyGraph: (rootPath: string) => Promise<{
        modulePreloads: string[];
        staticAssets: string[];
    }>;
    collectWebDeployOutputViolations: (rootPath: string) => Promise<string[]>;
    validateWebDeployAssets: (options?: {
        env?: NodeJS.ProcessEnv;
        outputRoots?: string[];
        projectRoot?: string;
        sourceRoot?: string;
    }) => Promise<unknown>;
    validateVercelStaticOutput: (options?: { projectRoot?: string }) => Promise<void>;
    validateNodeServerBoot: (options?: { port?: number; projectRoot?: string }) => Promise<void>;
}

const {
    REQUIRED_WEB_DEPLOY_ASSETS,
    REQUIRED_WEB_OUTPUT_CONTRACTS,
    REQUIRED_WEB_WASM_ASSETS,
    assertInitialRendererDependencyGraph,
    collectWebDeployOutputViolations,
    parseWebDeployAssetOptions,
    validateVercelStaticOutput,
    validateWebDeployAssets,
} = (await import(pathToFileURL(resolve(process.cwd(), 'scripts/check-web-deploy-assets.mjs')).href)) as IWebDeployAssetsModule;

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

    it('passes without PDF.js assets and enforces all six Rust WASM assets across desktop and hosted outputs', async () => {
        expect(REQUIRED_WEB_WASM_ASSETS.map(({ relativePath }) => relativePath).sort()).toEqual([
            'wasm/evb-djvu.wasm',
            'wasm/evb-engine-threads.wasm',
            'wasm/evb-engine.wasm',
            'wasm/evb-pdf-reader.wasm',
            'wasm/evb-pdf-search.wasm',
            'wasm/evb-pdf-tile.wasm',
        ]);
        const tempRoot = await createTempProject();
        try {
            await expect(
                validateWebDeployAssets({ projectRoot: tempRoot, outputRoots: ['nuxt-output/public', '.vercel/output/static'] }),
            ).resolves.toBeDefined();

            for (const [outputRoot, relativePath] of [
                ['nuxt-output/public', 'wasm/evb-pdf-tile.wasm'],
                ['.vercel/output/static', stagedCohortKey('evb-pdf-tile.wasm')],
                ['nuxt-output/public', 'wasm/evb-pdf-reader.wasm'],
                ['.vercel/output/static', stagedCohortKey('evb-pdf-reader.wasm')],
                ['nuxt-output/public', 'wasm/evb-engine.wasm'],
                ['.vercel/output/static', stagedCohortKey('evb-engine.wasm')],
            ] as const) {
                const target = path.join(tempRoot, outputRoot, relativePath);
                await rm(target);
                await expect(validateWebDeployAssets({ projectRoot: tempRoot, outputRoots: [outputRoot] })).rejects.toThrow(
                    `Missing web build output ${outputRoot} asset: ${relativePath}`,
                );
                await copyFile(path.join(wasmFixtureRoot, 'public', relativePath), target);
            }
            const notices = 'licenses/THIRD-PARTY-NOTICES.txt';
            for (const outputRoot of ['nuxt-output/public', '.vercel/output/static']) {
                await rm(path.join(tempRoot, outputRoot, notices));
                await expect(validateWebDeployAssets({ projectRoot: tempRoot, outputRoots: [outputRoot] })).rejects.toThrow(
                    `Missing web build output ${outputRoot} asset: ${notices}`,
                );
            }
        } finally {
            await rm(tempRoot, { recursive: true, force: true });
        }
    });

    it('rejects a replaced hosted pinned D9 reader', async () => {
        const tempRoot = await createTempProject();
        try {
            const reader = path.join(tempRoot, '.vercel/output/static', stagedCohortKey('evb-pdf-reader.wasm'));
            await rm(reader);
            await copyFile(path.join(wasmFixtureRoot, 'public', 'wasm/evb-pdf-tile.wasm'), reader);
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

    it('rejects private maps and staged sources in Vercel output', async () => {
        const tempRoot = await createTempProject();
        try {
            await mkdir(path.join(tempRoot, '.vercel/output/static/_nuxt'), { recursive: true });
            await writeFile(path.join(tempRoot, '.vercel/output/static/_nuxt/app.js.map'), '{}', 'utf8');
            await mkdir(path.join(tempRoot, '.vercel/output/static/private-sourcemaps/sources'), { recursive: true });
            await writeFile(path.join(tempRoot, '.vercel/output/static/private-sourcemaps/sources/app.ts'), 'private source', 'utf8');

            await expect(
                validateWebDeployAssets({
                    env: { VERCEL: '1' },
                    projectRoot: tempRoot,
                }),
            ).rejects.toThrow('contains forbidden public artifacts');
        } finally {
            await rm(tempRoot, {
                force: true,
                recursive: true,
            });
        }
    });

    it('rejects auth tokens from Vercel static output', async () => {
        const tempRoot = await createTempProject();
        try {
            await mkdir(path.join(tempRoot, '.vercel/output/static/_nuxt'), { recursive: true });
            await writeFile(path.join(tempRoot, '.vercel/output/static/_nuxt/app.js'), `const token="sntrys_${'a'.repeat(24)}";`, 'utf8');

            await expect(
                validateWebDeployAssets({
                    env: { VERCEL: '1' },
                    projectRoot: tempRoot,
                }),
            ).rejects.toThrow('contains forbidden public artifacts');
        } finally {
            await rm(tempRoot, {
                force: true,
                recursive: true,
            });
        }
    });

    it('rejects forbidden dependencies reached through static initial imports', async () => {
        const tempRoot = await createTempProject();
        const outputRoot = path.join(tempRoot, 'nuxt-output/public');
        try {
            await mkdir(path.join(outputRoot, '_nuxt'), { recursive: true });
            await writeFile(path.join(outputRoot, 'electron/index.html'), '<link rel="modulepreload" href="/_nuxt/entry.js">', 'utf8');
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
            await mkdir(path.join(outputRoot, 'electron'), { recursive: true });
            await writeFile(path.join(outputRoot, '_nuxt/entry.js'), 'import "./shared.js";', 'utf8');
            await writeFile(path.join(outputRoot, '_nuxt/shared.js'), 'export const value = 1;', 'utf8');
            await writeFile(
                path.join(outputRoot, '_nuxt/client.js'),
                'export const start = () => new Worker(new URL(new URL(`search.worker-a1.js`, import.meta.url).href, import.meta.url), {type: `module`});',
                'utf8',
            );
            await writeFile(path.join(outputRoot, '_nuxt/search.worker-a1.js'), 'self.onmessage = () => undefined;', 'utf8');

            await writeFile(path.join(outputRoot, 'index.html'), shell(['/_nuxt/entry.js', '/_nuxt/shared.js']), 'utf8');
            await writeFile(path.join(outputRoot, 'electron/index.html'), shell(['/_nuxt/entry.js', '/_nuxt/search.worker-a1.js']), 'utf8');
            await expect(assertRouteShellModulePreloads(outputRoot)).rejects.toThrow(
                'electron/index.html modulepreloads worker scripts: /_nuxt/search.worker-a1.js',
            );

            await writeFile(path.join(outputRoot, 'electron/index.html'), shell(['/_nuxt/entry.js', '/_nuxt/shared.js']), 'utf8');
            await expect(assertRouteShellModulePreloads(outputRoot)).resolves.toHaveLength(2);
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
