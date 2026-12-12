// Adds Sentry Debug IDs to the built bundles, uploads their source maps, and
// deletes the maps so no release artifact or deployment serves them.
// sentry-cli reads SENTRY_AUTH_TOKEN, SENTRY_ORG and SENTRY_PROJECT from the
// environment.
// Usage:
//   node scripts/upload-sentry-sourcemaps.mjs [--inject-only|--upload-only] [--stage-dir <dir>] [--url-prefix <prefix>] [<dir>...]
// Explicit directories must hold only generated bundles (dist-electron).
// Without directories it handles the renderer output of the Nuxt build that just
// ran (`pnpm run build`, before pruning), and does nothing without a token.
// Setting EVB_SENTRY_SOURCEMAPS_STAGE_DIR during an implicit renderer run injects
// Debug IDs and moves the renderer maps + bundles into the staging directory so
// `prune-build-artifacts.mjs` and `check-web-deploy-assets.mjs` see no stray maps
// while the network upload can run after packing/uploading the shared build.

import { spawnSync } from 'node:child_process';
import { copyFileSync, linkSync, mkdirSync, readdirSync, rmSync } from 'node:fs';
import { createRequire } from 'node:module';
import { dirname, isAbsolute, join, relative, resolve, sep } from 'node:path';
import { pathToFileURL } from 'node:url';
import { getExpectedWebDeployOutputRoots, isVercelBuildOutputEnv } from './check-web-deploy-assets.mjs';

// Nuxt emits every client bundle, Vite workers included, into its build assets
// directory. The rest of a public root is copied from public/ and includes
// pinned WASM assets whose bytes are verified, so sentry-cli must never
// rewrite them.
export const NUXT_BUILD_ASSETS_DIRECTORY = '_nuxt';

/**
 * Parses CLI options for Sentry sourcemap injection and upload.
 *
 * @param {string[]} rawArgs
 * @param {NodeJS.ProcessEnv} [env]
 * @returns {{
 *   directories: string[],
 *   mode: 'both' | 'inject-only' | 'upload-only',
 *   stageDir: string | null,
 *   urlPrefixOverride: string | null,
 * }}
 */
export function parseSourcemapCliOptions(rawArgs, env = process.env) {
    let injectOnly = false;
    let uploadOnly = false;
    /** @type {string | null} */
    let stageDir = null;
    /** @type {string | null} */
    let urlPrefixOverride = null;
    /** @type {string[]} */
    const directories = [];

    for (let index = 0; index < rawArgs.length; index += 1) {
        const arg = rawArgs[index];
        if (arg === undefined) {
            continue;
        }
        if (arg === '--inject-only') {
            injectOnly = true;
            continue;
        }
        if (arg === '--upload-only') {
            uploadOnly = true;
            continue;
        }
        if (arg === '--stage-dir') {
            const value = rawArgs[index + 1]?.trim();
            if (!value || value.startsWith('-')) {
                throw new Error('Option --stage-dir requires a directory path.');
            }
            stageDir = value;
            index += 1;
            continue;
        }
        if (arg.startsWith('--stage-dir=')) {
            const value = arg.slice('--stage-dir='.length).trim();
            if (!value) {
                throw new Error('Option --stage-dir requires a directory path.');
            }
            stageDir = value;
            continue;
        }
        if (arg === '--url-prefix') {
            const value = rawArgs[index + 1]?.trim();
            if (!value || value.startsWith('-')) {
                throw new Error('Option --url-prefix requires a URL prefix.');
            }
            urlPrefixOverride = value;
            index += 1;
            continue;
        }
        if (arg.startsWith('--url-prefix=')) {
            const value = arg.slice('--url-prefix='.length).trim();
            if (!value) {
                throw new Error('Option --url-prefix requires a URL prefix.');
            }
            urlPrefixOverride = value;
            continue;
        }
        if (arg.startsWith('-')) {
            throw new Error(`Unsupported option: ${arg}`);
        }
        directories.push(arg);
    }

    if (injectOnly && uploadOnly) {
        throw new Error('Cannot combine --inject-only and --upload-only.');
    }

    if (!injectOnly && !uploadOnly && directories.length === 0 && env.EVB_SENTRY_SOURCEMAPS_STAGE_DIR?.trim()) {
        injectOnly = true;
        stageDir ??= env.EVB_SENTRY_SOURCEMAPS_STAGE_DIR.trim();
    }

    if (uploadOnly && stageDir !== null) {
        throw new Error('Cannot combine --upload-only and --stage-dir.');
    }

    return {
        directories,
        mode: injectOnly ? 'inject-only' : uploadOnly ? 'upload-only' : 'both',
        stageDir,
        urlPrefixOverride,
    };
}

/**
 * Directories to inject and upload: the explicit ones as given, otherwise the
 * build assets directory of each expected Nuxt public root.
 */
export function resolveSourcemapTargets(directories, env = process.env) {
    if (directories.length > 0) {
        return { directories, publicRoots: [], urlPrefix: null };
    }
    const publicRoots = getExpectedWebDeployOutputRoots(env);
    return {
        directories: publicRoots.map((root) => join(root, NUXT_BUILD_ASSETS_DIRECTORY)),
        publicRoots,
        // Keep uploaded paths as served (~/_nuxt/<chunk>.js).
        urlPrefix: `~/${NUXT_BUILD_ASSETS_DIRECTORY}`,
    };
}

function listSourceMaps(directory) {
    return readdirSync(directory, { recursive: true, encoding: 'utf8' }).filter((entry) => entry.endsWith('.map'));
}

function listFilesRecursive(directory) {
    return readdirSync(directory, { recursive: true, withFileTypes: true })
        .filter((entry) => entry.isFile())
        .map((entry) => relative(directory, join(entry.parentPath, entry.name)));
}

function linkOrCopyFile(sourcePath, destinationPath) {
    mkdirSync(dirname(destinationPath), { recursive: true });
    try {
        linkSync(sourcePath, destinationPath);
    } catch {
        copyFileSync(sourcePath, destinationPath);
    }
}

/**
 * Stages injected bundles and their source maps into `stageDir` for a deferred
 * `--upload-only` run, then deletes the `.map` files from the source directory
 * so build hygiene checks see no stray source maps in public output.
 *
 * @param {string[]} directories
 * @param {string} stageDir
 */
export function stageSourceMapsForDeferredUpload(directories, stageDir) {
    if (directories.length !== 1) {
        throw new Error(`Staging deferred source maps requires exactly one source directory (received ${directories.length}).`);
    }
    const sourceDirectory = directories[0];
    if (!sourceDirectory) {
        throw new Error('Staging deferred source maps requires a source directory.');
    }
    const resolvedSource = resolve(sourceDirectory);
    const resolvedStage = resolve(stageDir);
    const relativeToStage = relative(resolvedStage, resolvedSource);
    const relativeToSource = relative(resolvedSource, resolvedStage);
    if (
        resolvedStage === resolvedSource ||
        (relativeToStage !== '' && !relativeToStage.startsWith('..') && !isAbsolute(relativeToStage)) ||
        (relativeToSource !== '' && !relativeToSource.startsWith('..') && !isAbsolute(relativeToSource))
    ) {
        throw new Error(`Refusing to stage deferred source maps into overlapping path "${stageDir}" (source "${sourceDirectory}").`);
    }
    rmSync(stageDir, { recursive: true, force: true });
    mkdirSync(stageDir, { recursive: true });
    const mapEntries = [];
    for (const relativeEntry of listFilesRecursive(sourceDirectory)) {
        const sourcePath = join(sourceDirectory, relativeEntry);
        if (relativeEntry.endsWith('.map')) {
            const destinationPath = join(stageDir, relativeEntry);
            mkdirSync(dirname(destinationPath), { recursive: true });
            copyFileSync(sourcePath, destinationPath);
            mapEntries.push(sourcePath);
        } else if (/\.(?:c?js|mjs)$/u.test(relativeEntry)) {
            linkOrCopyFile(sourcePath, join(stageDir, relativeEntry));
        }
    }
    for (const mapPath of mapEntries) {
        rmSync(mapPath, { force: true });
    }
}

/**
 * Source maps in a Nuxt public root outside its build assets directory. Their
 * bundles would get no Debug ID and their maps no upload.
 */
export function findSourceMapsOutsideBuildAssets(publicRoot) {
    return listSourceMaps(publicRoot).filter((entry) => !entry.startsWith(`${NUXT_BUILD_ASSETS_DIRECTORY}${sep}`));
}

function main(args) {
    const options = parseSourcemapCliOptions(args);
    if (options.directories.length === 0 && !process.env.SENTRY_AUTH_TOKEN) {
        // A hosted build that reports to Sentry must carry Debug IDs, or its
        // stacks can never be symbolicated.
        if (isVercelBuildOutputEnv() && process.env.SENTRY_BROWSER_DSN?.trim()) {
            console.error(
                'Refusing a hosted build with SENTRY_BROWSER_DSN but no SENTRY_AUTH_TOKEN: its stacks could not be symbolicated.',
            );
            return 1;
        }
        return 0;
    }
    const { directories, publicRoots, urlPrefix: resolvedUrlPrefix } = resolveSourcemapTargets(options.directories);
    const urlPrefix = options.urlPrefixOverride ?? resolvedUrlPrefix;
    for (const publicRoot of publicRoots) {
        const strayMaps = findSourceMapsOutsideBuildAssets(publicRoot);
        if (strayMaps.length > 0) {
            console.error(
                `Refusing source maps outside ${NUXT_BUILD_ASSETS_DIRECTORY}/ in ${publicRoot}; their bundles would not be symbolicated:\n` +
                    strayMaps.map((entry) => `  ${entry}`).join('\n'),
            );
            return 1;
        }
    }

    const sentryCli = createRequire(import.meta.url).resolve('@sentry/cli/bin/sentry-cli');
    const commands = [];
    if (options.mode === 'both' || options.mode === 'inject-only') {
        commands.push(['inject', ...directories]);
    }
    if (options.mode === 'both' || options.mode === 'upload-only') {
        commands.push(['upload', ...(urlPrefix ? ['--url-prefix', urlPrefix] : []), ...directories]);
    }
    for (const command of commands) {
        const result = spawnSync(process.execPath, [sentryCli, 'sourcemaps', ...command], { stdio: 'inherit' });
        if (result.status !== 0) {
            return result.status ?? 1;
        }
    }
    if (options.mode === 'inject-only' && options.stageDir) {
        stageSourceMapsForDeferredUpload(directories, options.stageDir);
    }
    if (options.mode === 'both' || options.mode === 'upload-only') {
        for (const directory of directories) {
            for (const entry of listSourceMaps(directory)) {
                rmSync(join(directory, entry));
            }
        }
    }
    return 0;
}

if (process.argv[1] && import.meta.url === pathToFileURL(process.argv[1]).href) {
    process.exitCode = main(process.argv.slice(2));
}
