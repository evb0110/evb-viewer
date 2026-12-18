import { execFileSync } from 'node:child_process';
import { randomUUID } from 'node:crypto';
import { mkdir, readFile, rename, rm, writeFile } from 'node:fs/promises';
import { resolve } from 'node:path';
import esbuild from 'esbuild';
import { fileURLToPath } from 'node:url';
import { electronNodeBundleOptions } from './lib/electron-worker-build.mjs';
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
const buildMetadataDefine = {
    ...buildGitShaDefine,
    __EVB_APP_VERSION__: JSON.stringify(effectiveAppVersion),
    __EVB_NATIVE_BUILD_IDS__: JSON.stringify(computeNativeBuildIds(REPO_ROOT)),
};
const mainSentryDefine = {
    ...buildMetadataDefine,
    __EVB_SENTRY_DSN__: JSON.stringify(buildEnv.SENTRY_DESKTOP_DSN?.trim() ?? ''),
};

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
    await mkdir(stagingDir, { recursive: true });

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
