import { readdir, readFile, stat } from 'node:fs/promises';
import path from 'node:path';

// Route shells a viewer build can emit. Each boots the same client entry.
const ROUTE_SHELLS = ['index.html', 'electron/index.html', 'about/index.html', 'privacy/index.html'];
// The bundler keeps `new Worker(new URL('./x.worker.ts', import.meta.url))` as
// a URL literal naming the emitted worker script.
const WORKER_SCRIPT_REFERENCE = /new\s+(?:Shared)?Worker\(\s*new\s+URL\(\s*(?:new\s+URL\(\s*)?([`'"])([^`'"]+?\.m?js)\1/gu;
// Main-thread JS one route shell may modulepreload before any document opens:
// about 2.81 MB at the time it was set, so a wide barrel or worker returning
// to the start graph fails the build.
export const ROUTE_SHELL_MODULE_PRELOAD_BUDGET_BYTES = 3_000_000;

/** @param {string} tag @param {string} name */
function readHtmlAttribute(tag, name) {
    const match = new RegExp(`\\b${name}\\s*=\\s*(["'])(.*?)\\1`, 'iu').exec(tag);
    return match?.[2] ?? null;
}

/** @param {string} html */
export function collectModulePreloadPaths(html) {
    /** @type {string[]} */
    const paths = [];
    for (const match of html.matchAll(/<link\b[^>]*>/giu)) {
        const tag = match[0];
        const rel = readHtmlAttribute(tag, 'rel');
        const href = readHtmlAttribute(tag, 'href');
        if (rel?.split(/\s+/u).includes('modulepreload') && href) {
            paths.push(href);
        }
    }
    return paths;
}

/** @param {string} specifier @param {string} [importerPath] */
export function resolveLocalAssetPath(specifier, importerPath = '/') {
    if (!specifier.startsWith('/') && !specifier.startsWith('./') && !specifier.startsWith('../')) {
        return null;
    }

    const baseUrl = new URL(importerPath, 'https://evb.local');
    const resolvedUrl = new URL(specifier, baseUrl);
    return resolvedUrl.origin === baseUrl.origin ? decodeURIComponent(resolvedUrl.pathname) : null;
}

/** @param {string} rootPath @param {Iterable<string>} assetDirectories */
async function collectWorkerScripts(rootPath, assetDirectories) {
    /** @type {Set<string>} */
    const workers = new Set();
    for (const directory of assetDirectories) {
        for (const name of (await readdir(path.join(rootPath, directory.slice(1)))).filter((entry) => /\.m?js$/u.test(entry))) {
            const importer = path.posix.join(directory, name);
            const source = await readFile(path.join(rootPath, importer.slice(1)), 'utf8');
            for (const [, , specifier = ''] of source.matchAll(WORKER_SCRIPT_REFERENCE)) {
                const workerPath = resolveLocalAssetPath(/^(?:\/|\.\.?\/)/u.test(specifier) ? specifier : `./${specifier}`, importer);
                if (workerPath) {
                    workers.add(workerPath);
                }
            }
        }
    }
    return workers;
}

/**
 * A document modulepreload never fills a worker's module map, so a preloaded
 * worker script is downloaded and parsed for nothing. Also caps the JS each
 * route shell preloads.
 * @param {string} rootPath
 * @param {number} [budgetBytes]
 */
export async function assertRouteShellModulePreloads(rootPath, budgetBytes = ROUTE_SHELL_MODULE_PRELOAD_BUDGET_BYTES) {
    /** @type {{relativePath: string, preloads: string[]}[]} */
    const shells = [];
    for (const relativePath of ROUTE_SHELLS) {
        let html;
        try {
            html = await readFile(path.join(rootPath, relativePath), 'utf8');
        } catch (error) {
            if (error && typeof error === 'object' && 'code' in error && error.code === 'ENOENT') {
                continue;
            }
            throw error;
        }
        const preloads = collectModulePreloadPaths(html).flatMap((href) => {
            const assetPath = resolveLocalAssetPath(href);
            return assetPath !== null && /\.m?js$/u.test(assetPath) ? [assetPath] : [];
        });
        shells.push({ relativePath, preloads });
    }
    const preloaded = shells.flatMap(({ preloads }) => preloads);
    if (preloaded.length === 0) {
        return shells;
    }
    const workers = await collectWorkerScripts(rootPath, new Set(preloaded.map((assetPath) => path.posix.dirname(assetPath))));
    if (workers.size === 0) {
        throw new Error('Found no worker script references beside the preloaded modules; update WORKER_SCRIPT_REFERENCE');
    }
    for (const { relativePath, preloads } of shells) {
        const preloadedWorkers = preloads.filter((assetPath) => workers.has(assetPath));
        if (preloadedWorkers.length > 0) {
            throw new Error(`${relativePath} modulepreloads worker scripts: ${preloadedWorkers.join(', ')}`);
        }
        let bytes = 0;
        for (const assetPath of preloads) {
            bytes += (await stat(path.join(rootPath, assetPath.slice(1)))).size;
        }
        if (bytes > budgetBytes) {
            throw new Error(`${relativePath} modulepreloads ${String(bytes)} bytes of JS, over the ${String(budgetBytes)} byte budget`);
        }
    }
    return shells;
}
