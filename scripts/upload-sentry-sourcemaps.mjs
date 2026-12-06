// Adds Sentry Debug IDs to the built bundles, uploads their source maps, and
// deletes the maps so no release artifact or deployment serves them.
// sentry-cli reads SENTRY_AUTH_TOKEN, SENTRY_ORG and SENTRY_PROJECT from the
// environment. Usage: node scripts/upload-sentry-sourcemaps.mjs [<dir>...]
// Explicit directories must hold only generated bundles (dist-electron).
// Without directories it handles the renderer output of the Nuxt build that just
// ran (`pnpm run build`, before pruning), and does nothing without a token.

import {spawnSync} from 'node:child_process';
import {readdirSync, rmSync} from 'node:fs';
import {createRequire} from 'node:module';
import {join, sep} from 'node:path';
import {pathToFileURL} from 'node:url';
import {getExpectedWebDeployOutputRoots, isVercelBuildOutputEnv} from './check-web-deploy-assets.mjs';

// Nuxt emits every client bundle, Vite workers included, into its build assets
// directory. The rest of a public root is copied from public/: pinned WASM
// loaders and PDF.js files whose bytes are verified, so sentry-cli must never
// rewrite them.
export const NUXT_BUILD_ASSETS_DIRECTORY = '_nuxt';

/**
 * Directories to inject and upload: the explicit ones as given, otherwise the
 * build assets directory of each expected Nuxt public root.
 */
export function resolveSourcemapTargets(directories, env = process.env) {
    if (directories.length > 0) {
        return {directories, publicRoots: [], urlPrefix: null};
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
    return readdirSync(directory, {recursive: true, encoding: 'utf8'}).filter((entry) => entry.endsWith('.map'));
}

/**
 * Source maps in a Nuxt public root outside its build assets directory. Their
 * bundles would get no Debug ID and their maps no upload.
 */
export function findSourceMapsOutsideBuildAssets(publicRoot) {
    return listSourceMaps(publicRoot).filter((entry) => !entry.startsWith(`${NUXT_BUILD_ASSETS_DIRECTORY}${sep}`));
}

function main(args) {
    if (args.length === 0 && !process.env.SENTRY_AUTH_TOKEN) {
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
    const {directories, publicRoots, urlPrefix} = resolveSourcemapTargets(args);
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
    const commands = [
        ['inject', ...directories],
        ['upload', ...(urlPrefix ? ['--url-prefix', urlPrefix] : []), ...directories],
    ];
    for (const command of commands) {
        const result = spawnSync(process.execPath, [sentryCli, 'sourcemaps', ...command], {stdio: 'inherit'});
        if (result.status !== 0) {
            return result.status ?? 1;
        }
    }
    for (const directory of directories) {
        for (const entry of listSourceMaps(directory)) {
            rmSync(join(directory, entry));
        }
    }
    return 0;
}

if (process.argv[1] && import.meta.url === pathToFileURL(process.argv[1]).href) {
    process.exitCode = main(process.argv.slice(2));
}
