import { randomUUID } from 'node:crypto';
import { mkdir, readFile, rename, rm, writeFile } from 'node:fs/promises';
import { execFileSync } from 'node:child_process';
import { resolve } from 'node:path';
import esbuild from 'esbuild';
import { fileURLToPath } from 'node:url';
import { electronNodeBundleOptions, workerBundleBuildOptions } from './lib/electron-worker-build.mjs';
import { desktopWasmDefines, readDesktopWasmManifest } from './desktopWasmManifest.mjs';
import { computeNativeBuildIds } from './native-build-id.mjs';
import { readBuildEnvironment, resolveBuildGitSha } from './lib/build-environment.mjs';

const REPO_ROOT = fileURLToPath(new URL('..', import.meta.url));
const rootPackageJson = JSON.parse(await readFile(resolve(REPO_ROOT, 'package.json'), 'utf8'));
const rootAppVersion = typeof rootPackageJson.version === 'string' ? rootPackageJson.version.trim() : '';
if (!rootAppVersion) {
    throw new Error('The root package.json must define the canonical application version.');
}

// Workspace packages can resolve different peer-scoped pnpm copies of valibot
// (e.g. typescript@6 vs typescript@7), causing esbuild to bundle two copies
// into main.js. Pin every valibot import to the single canonical ESM build.
const canonicalValibotEntry = fileURLToPath(import.meta.resolve('valibot'));

const sharedBuildPlugins = [
    {
        name: 'dedupe-valibot',
        setup(build) {
            build.onResolve({ filter: /^valibot$/ }, () => ({ path: canonicalValibotEntry }));
        },
    },
    {
        name: 'inline-root-package-version',
        setup(build) {
            build.onResolve({ filter: /^@root-package$/ }, () => ({
                path: '@root-package',
                namespace: 'evb-root-package-version',
            }));
            build.onLoad({ filter: /.*/, namespace: 'evb-root-package-version' }, () => ({
                contents: 'export default {version: __EVB_APP_VERSION__};\n',
                loader: 'js',
            }));
        },
    },
];

const { WORKER_BUNDLES } = await import(new URL('../packages/electron-worker-bundles/electronWorkerBundles.js', import.meta.url).href);

// Maps are emitted for local debugging or for a release build that uploads
// them to Sentry (scripts/upload-sentry-sourcemaps.mjs deletes them).
const buildEnv = readBuildEnvironment(process.env);
const effectiveAppVersion = buildEnv.EVB_APP_VERSION?.trim() || rootAppVersion;
const emitSourceMaps = buildEnv.EVB_ELECTRON_SOURCEMAP === '1' || Boolean(buildEnv.SENTRY_AUTH_TOKEN);
const buildGitSha = resolveBuildGitSha(buildEnv);
const buildGitShaDefine = {
    __EVB_BUILD_GIT_SHA__: JSON.stringify(buildGitSha),
    'process.env.EVB_BUILD_GIT_SHA': JSON.stringify(buildGitSha ?? ''),
};
const desktopWasmManifest = readDesktopWasmManifest(REPO_ROOT, { allowMissing: true });
const buildMetadataDefine = {
    ...buildGitShaDefine,
    __EVB_APP_VERSION__: JSON.stringify(effectiveAppVersion),
    ...desktopWasmDefines(REPO_ROOT, desktopWasmManifest),
    __EVB_NATIVE_BUILD_IDS__: JSON.stringify(computeNativeBuildIds(REPO_ROOT)),
};
const mainSentryDefine = {
    ...buildMetadataDefine,
    __EVB_SENTRY_DSN__: JSON.stringify(buildEnv.SENTRY_DESKTOP_DSN?.trim() ?? ''),
    __EVB_QUALIFIED_PAGE_OPS_RASTER_SHA256__: JSON.stringify(qualifyStagedPageOpsRaster()),
};

// Packaged Scan Cleanup trusts the default PageOps artifact only when its exact
// bytes passed the raster witnesses here. A bundle-only build without a staged
// artifact ships unqualified and probes the artifact in a worker at runtime.
function qualifyStagedPageOpsRaster() {
    const stagedPath = resolve(REPO_ROOT, 'public', 'wasm', 'evb-pdf-page-ops.wasm');
    const expectedSha256 = desktopWasmManifest['page-ops'];
    if (expectedSha256 === undefined) {
        return null;
    }
    const output = execFileSync(
        process.execPath,
        ['--import', 'tsx', resolve(REPO_ROOT, 'scripts', 'qualifyPdfPageOpsRaster.ts'), stagedPath, expectedSha256],
        {
            cwd: REPO_ROOT,
            encoding: 'utf8',
            stdio: ['ignore', 'pipe', 'inherit'],
        },
    );
    const { sha256 } = JSON.parse(output);
    if (sha256 !== expectedSha256) {
        throw new Error(`PageOps raster qualification printed an invalid digest: ${output.trim()}`);
    }
    return sha256;
}
const initialBundleOptions = {
    sourcemap: emitSourceMaps ? 'external' : false,
    sourcesContent: false,
    legalComments: 'none',
    metafile: true,
    define: buildMetadataDefine,
    plugins: sharedBuildPlugins,
};
const preloadBundleOptions = {
    ...initialBundleOptions,
    sourcemap: false,
};

if (process.platform === 'darwin') {
    execFileSync('bash', ['scripts/build-macos-pdf-print-dialog.sh'], { stdio: 'inherit' });
}

const stagingDir = `dist-electron.${process.pid}.${randomUUID()}.staging`;
const previousDir = `dist-electron.${process.pid}.${randomUUID()}.previous`;

/**
 * Rewrites esbuild metafile output keys and internal import paths from the
 * temporary staging directory back to `dist-electron/` so downstream bundle
 * integrity checks observe identical metadata to an in-place build.
 */
function rewriteStagingMetafile(metafile) {
    const stagingPrefix = `${stagingDir}/`;
    const normalizePath = (value) => {
        const posix = value.replaceAll('\\', '/');
        return posix.startsWith(stagingPrefix) ? `dist-electron/${posix.slice(stagingPrefix.length)}` : value;
    };
    const rewrittenOutputs = {};
    for (const [outputPath, output] of Object.entries(metafile.outputs ?? {})) {
        rewrittenOutputs[normalizePath(outputPath)] = {
            ...output,
            imports: (output.imports ?? []).map((entry) => ({
                ...entry,
                path: entry.external ? entry.path : normalizePath(entry.path),
            })),
        };
    }
    return {
        ...metafile,
        outputs: rewrittenOutputs,
    };
}

const builds = [
    {
        entryPoints: { main: 'electron/main.ts' },
        format: 'esm',
        splitting: true,
        outdir: stagingDir,
        entryNames: '[name]',
        chunkNames: 'main-chunk-[name]-[hash]',
        metafileOutput: `${stagingDir}/main.meta.json`,
        external: ['electron'],
        // esbuild's ESM output shims dynamic CJS require() with a throwing
        // helper unless a real require exists in scope; Electron main runs in
        // Node, so createRequire restores builtin requires for CJS deps.
        banner: {
            js: `import { createRequire as __evbCreateRequire } from 'node:module';
const require = __evbCreateRequire(import.meta.url);`,
        },
        ...initialBundleOptions,
        define: mainSentryDefine,
    },
    {
        entryPoints: ['electron/preload.ts'],
        format: 'cjs',
        outfile: `${stagingDir}/preload.cjs`,
        metafileOutput: `${stagingDir}/preload.meta.json`,
        external: ['electron'],
        ...preloadBundleOptions,
    },
    ...WORKER_BUNDLES.map((bundle) => ({
        ...workerBundleBuildOptions(bundle, stagingDir),
        external: ['electron'],
        ...initialBundleOptions,
        ...(bundle.id === 'pdf-search' ? { metafileOutput: `${stagingDir}/pdf-search-worker.meta.json` } : {}),
    })),
];

const pdfRasterOutDir = `${stagingDir}/pdf-raster`;
const pdfRasterBrowserPlugins = [
    {
        name: 'pdf-raster-narrow-browser-api-barrel',
        setup(build) {
            build.onResolve({ filter: /^@app\/platform\/browser-api\/public$/ }, () => ({
                path: 'raster-api',
                namespace: 'raster-api',
            }));
            build.onLoad({ filter: /.*/, namespace: 'raster-api' }, () => ({
                resolveDir: resolve(REPO_ROOT, 'app/platform/browser-api'),
                contents:
                    "export {createBrowserPdfBoxRaster, streamBrowserPdfRasterTiles} from './browserPdfRaster';" +
                    "export {openRangePdfDocument} from './openRangePdfDocument';",
            }));
        },
    },
    ...sharedBuildPlugins,
];

const ephemeralSessionEntryPlugins = [
    {
        name: 'ephemeral-entry-project-root',
        setup(build) {
            build.onResolve({ filter: /^@scripts\/electron-run\/projectRoot$|[/\\]projectRoot(?:\.ts)?$/ }, () => ({
                path: '@scripts/electron-run/projectRoot',
                namespace: 'evb-ephemeral-project-root',
            }));
            build.onLoad({ filter: /.*/, namespace: 'evb-ephemeral-project-root' }, () => ({
                contents: [
                    "import {join} from 'node:path';",
                    "import {fileURLToPath} from 'node:url';",
                    "export const projectRoot = join(fileURLToPath(new URL('.', import.meta.url)), '..');",
                    '',
                ].join('\n'),
                loader: 'js',
            }));
        },
    },
];

let swappedPrevious = false;
try {
    await mkdir(pdfRasterOutDir, { recursive: true });

    await Promise.all([
        ...builds.map(async ({ metafileOutput, ...build }) => {
            const result = await esbuild.build({
                ...electronNodeBundleOptions,
                ...build,
            });
            if (metafileOutput && result.metafile) {
                await writeFile(metafileOutput, `${JSON.stringify(rewriteStagingMetafile(result.metafile))}\n`);
            }
        }),
        // Pin dist-electron/*.js to ESM semantics regardless of loader heuristics.
        // worker_threads resolves module type from the nearest package.json; the
        // asar-unpacked copy of this directory has no other package.json above it.
        writeFile(`${stagingDir}/package.json`, `${JSON.stringify({ type: 'module' }, null, 4)}\n`),
        esbuild.build({
            entryPoints: ['scripts/electron-run/ephemeralSessionEntry.ts'],
            bundle: true,
            packages: 'external',
            platform: 'node',
            format: 'esm',
            target: 'node22',
            outfile: `${stagingDir}/ephemeral-session-entry.mjs`,
            tsconfig: 'tsconfig.base.json',
            legalComments: 'none',
            plugins: ephemeralSessionEntryPlugins,
        }),
        esbuild.build({
            entryPoints: {
                entry: 'app/platform/pdf-raster/entry.ts',
                'rangePdf.worker': 'app/platform/browser-api/rangePdf.worker.ts',
            },
            bundle: true,
            minify: true,
            keepNames: true,
            platform: 'browser',
            format: 'esm',
            target: 'es2022',
            outdir: pdfRasterOutDir,
            tsconfig: 'tsconfig.base.json',
            legalComments: 'none',
            define: {
                'import.meta.server': 'false',
                'import.meta.client': 'true',
            },
            plugins: pdfRasterBrowserPlugins,
        }),
        esbuild.build({
            entryPoints: ['app/platform/pdf-raster/sink.worker.ts'],
            bundle: true,
            minify: true,
            keepNames: true,
            platform: 'browser',
            format: 'esm',
            target: 'es2022',
            outfile: `${pdfRasterOutDir}/sink.worker.js`,
            tsconfig: 'tsconfig.base.json',
            legalComments: 'none',
            plugins: sharedBuildPlugins,
        }),
        writeFile(
            `${pdfRasterOutDir}/index.html`,
            [
                '<!doctype html>',
                '<html lang="en">',
                '<head>',
                '<meta charset="utf-8">',
                '<title>EVB PDF Raster Host</title>',
                '</head>',
                '<body>',
                '<script type="module" src="/entry.js"></script>',
                '</body>',
                '</html>',
                '',
            ].join('\n'),
        ),
        writeFile(
            `${pdfRasterOutDir}/preload.cjs`,
            [
                "'use strict';",
                "const {ipcRenderer} = require('electron');",
                "const PORT_CHANNEL = 'evb-pdf-raster:port';",
                "const READY_TYPE = 'evb-pdf-raster:ready';",
                'let pageReady = false;',
                'let delivered = false;',
                'let pending = null;',
                'function deliver(payload, ports) {',
                '    if (delivered || !ports || ports.length !== 1) return;',
                '    delivered = true;',
                '    window.postMessage(payload, window.location.origin, ports);',
                '}',
                "window.addEventListener('message', (event) => {",
                '    if (event.source !== window || event.origin !== window.location.origin) return;',
                '    if (event.data && event.data.type === READY_TYPE) {',
                '        pageReady = true;',
                '        if (pending) {',
                '            const next = pending;',
                '            pending = null;',
                '            deliver(next.payload, next.ports);',
                '        }',
                '    }',
                '});',
                'ipcRenderer.on(PORT_CHANNEL, (event, payload) => {',
                '    if (delivered || !event.ports || event.ports.length !== 1) return;',
                '    if (pageReady) {',
                '        deliver(payload, event.ports);',
                '    } else {',
                '        pending = {payload, ports: event.ports};',
                '    }',
                '});',
                '',
            ].join('\n'),
        ),
    ]);

    try {
        await rename('dist-electron', previousDir);
        swappedPrevious = true;
    } catch (error) {
        if (error?.code !== 'ENOENT') {
            throw error;
        }
    }
    try {
        await rename(stagingDir, 'dist-electron');
    } catch (error) {
        if (swappedPrevious) {
            await rename(previousDir, 'dist-electron').catch(() => undefined);
            swappedPrevious = false;
        }
        throw error;
    }
} finally {
    await Promise.all([
        rm(stagingDir, { recursive: true, force: true }),
        swappedPrevious ? rm(previousDir, { recursive: true, force: true }) : Promise.resolve(),
    ]);
}
