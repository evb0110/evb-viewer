import { spawnSync } from 'node:child_process';
import { createHash } from 'node:crypto';
import { cpSync, existsSync, lstatSync, readdirSync, readFileSync, readlinkSync, rmSync } from 'node:fs';
import path from 'node:path';
import { assertRouteShellModulePreloads } from './routeShellModulePreloads.mjs';
import { BROWSER_WASM_CONTENT_DIRECTORY } from '../stage-browser-wasm.mjs';
import { REQUIRED_WEB_WASM_ASSETS } from '../wasm-artifacts.mjs';
import { assertWasmBinaryAbi } from './wasm-binary-abi.mjs';

const projectRoot = path.resolve(import.meta.dirname, '../..');

// Output of the workspace build that client shells do not serve: other
// routes' shells, crawler files, and images only search results show.
const EXCLUDED_WORKSPACE_ENTRIES = new Set([
    '200.html',
    '404.html',
    'about',
    'electron',
    'favicon-dev-16x16.png',
    'favicon-dev-32x32.png',
    'favicon-dev.ico',
    'favicon-dev.svg',
    'evb-viewer-og.png',
    'evb-viewer-preview-cropped.png',
    'evb-viewer-seo.png',
    'pdf',
    'pdfjs',
    'privacy',
    'robots.txt',
    'sitemap.xml',
    'workspace',
]);

/** @param {string} command @param {string[]} args @param {{cwd?: string, env?: NodeJS.ProcessEnv}} [options] */
export function run(command, args, { cwd = projectRoot, env = process.env } = {}) {
    const result = spawnSync(command, args, {
        cwd,
        env,
        stdio: 'inherit',
    });
    if (result.error) {
        const code = 'code' in result.error ? String(result.error.code) : '';
        const detail = code === 'ENOENT' ? ': it is not installed' : code ? ` (${code})` : '';
        throw new Error(`${command} could not run${detail}`, { cause: result.error });
    }
    if (result.status !== 0) {
        throw new Error(`${path.basename(command)} ${args.join(' ')} exited with ${String(result.status)}`);
    }
}

/** @param {'chrome-extension' | 'android'} target @param {string} appVersion @param {boolean} consumeTransfer */
export async function buildWorkspace(target, appVersion, consumeTransfer) {
    const cacheRoot = path.join(projectRoot, '.devkit/cache', target);
    const nuxtOutputRoot = path.join(cacheRoot, 'nuxt-output');
    const nuxtPublicRoot = path.join(nuxtOutputRoot, 'public');
    run(process.execPath, ['scripts/ensure-wasm-artifacts.mjs'], {
        env: consumeTransfer ? { ...process.env, EVB_CONSUME_WASM_TRANSFER: '1' } : process.env,
    });
    run(process.execPath, ['--import', 'tsx', 'scripts/generateBuildArtifacts.ts']);
    try {
        run(process.execPath, [path.join(projectRoot, 'node_modules/nuxt/bin/nuxt.mjs'), 'generate'], {
            env: {
                ...process.env,
                EVB_APP_VERSION: appVersion,
                EVB_BROWSER_EXTENSION_BUILD: target === 'chrome-extension' ? '1' : '0',
                EVB_ANDROID_BUILD: target === 'android' ? '1' : '0',
                // Nitro applies NUXT_PUBLIC_* again while prerendering index.html,
                // after nuxt.config.ts has disabled the hosted site's analytics.
                NUXT_PUBLIC_ANALYTICS_ENABLED: 'false',
                NUXT_PUBLIC_ANALYTICS_ENDPOINT: '',
                NUXT_PUBLIC_ANALYTICS_WEBSITE_ID: '',
                EVB_NUXT_BUILD_DIR: path.join(cacheRoot, 'nuxt-build'),
                EVB_NUXT_OUTPUT_DIR: nuxtOutputRoot,
                EVB_NUXT_VITE_CACHE_DIR: path.join(cacheRoot, 'vite'),
            },
        });
    } finally {
        // `nuxi generate` links dist/ to the static output it wrote.
        const distLink = path.join(projectRoot, 'dist');
        if (
            existsSync(distLink) &&
            lstatSync(distLink).isSymbolicLink() &&
            path.resolve(projectRoot, readlinkSync(distLink)) === nuxtPublicRoot
        ) {
            rmSync(distLink);
        }
    }
    await assertRouteShellModulePreloads(nuxtPublicRoot);
    return nuxtPublicRoot;
}

// Orphaned hashed assets emitted into `assets/` by Vite from dead default URL
// getters inside `evb-pdf-rs`; runtime always loads verified binaries from `/wasm/`.
const EXCLUDED_WORKSPACE_ASSET_PATTERNS = [/^assets\/evb-pdf-(?:reader|tile)\.[^.]+\.wasm$/u, /^assets\/rangeWorker\.[^.]+\.js$/u];

/** @param {string} name */
function isPackagedName(name) {
    return !name.startsWith('.');
}

/**
 * Copies the workspace build into a client shell, keeping only the current
 * browser WASM cohort and excluding web-only routes and legacy PDF.js trees.
 * @param {string} sourceRoot
 * @param {string} targetRoot
 * @param {ReadonlySet<string>} [wasmKeys]
 */
export function copyWorkspaceOutput(sourceRoot, targetRoot, wasmKeys = new Set()) {
    cpSync(sourceRoot, targetRoot, {
        recursive: true,
        filter: (source) => {
            const relative = path.relative(sourceRoot, source).split(path.sep).join('/');
            return (
                relative === '' ||
                (isPackagedName(path.basename(source)) &&
                    !EXCLUDED_WORKSPACE_ENTRIES.has(relative) &&
                    !EXCLUDED_WORKSPACE_ASSET_PATTERNS.some((pattern) => pattern.test(relative)) &&
                    !relative.startsWith('pdf/') &&
                    !relative.startsWith('pdfjs/') &&
                    (!relative.startsWith('wasm/') ||
                        relative === BROWSER_WASM_CONTENT_DIRECTORY ||
                        wasmKeys.has(relative) ||
                        (relative.startsWith(`${BROWSER_WASM_CONTENT_DIRECTORY}/`) &&
                            [...wasmKeys].some((key) => key.startsWith(`${relative}/`)))))
            );
        },
    });
}

/**
 * @param {string} root
 * @param {ReadonlyArray<{key: string, sourcePath: string, sha256: string}>} members
 * @param {string} [shell]
 * @param {(file: string) => Buffer<ArrayBuffer>} [readAsset]
 */
export function assertPackagedWasmAbi(root, members, shell = 'Chrome extension', readAsset = readFileSync) {
    const abiBySourcePath = new Map(REQUIRED_WEB_WASM_ASSETS.map(({ relativePath, abi }) => [`public/${relativePath}`, abi]));
    for (const { key, sourcePath, sha256 } of members) {
        const label = `${shell} asset ${key}`;
        let bytes;
        try {
            bytes = readAsset(path.join(root, key));
        } catch (error) {
            throw new Error(`${label}: expected a readable file, got ${error instanceof Error ? error.message : String(error)}`, {
                cause: error,
            });
        }
        const abi = abiBySourcePath.get(sourcePath);
        if (abi) {
            assertWasmBinaryAbi(bytes, abi, label);
        }
        if (createHash('sha256').update(bytes).digest('hex') !== sha256) {
            throw new Error(`${label} differs from the browser WASM map`);
        }
    }
}

const FORBIDDEN_ANALYTICS_MARKERS = ['stats.evb-viewer.com', 'api/send'];

/**
 * Fails the build when a client shell bundle carries any usage analytics endpoint or sender marker.
 * @param {string} root
 * @param {string} [shell]
 */
export function assertNoUsageAnalyticsArtifacts(root, shell = 'Chrome extension') {
    const failures = [];
    for (const entry of readdirSync(root, { recursive: true, withFileTypes: true })) {
        if (!entry.isFile() || !/\.(?:m?js|html|json)$/u.test(entry.name)) {
            continue;
        }
        const file = path.join(entry.parentPath, entry.name);
        const source = readFileSync(file, 'utf8');
        const markers = FORBIDDEN_ANALYTICS_MARKERS.filter((marker) => source.includes(marker));
        if (markers.length > 0) {
            failures.push(`${path.relative(root, file).split(path.sep).join('/')} (${markers.join(', ')})`);
        }
    }
    if (failures.length > 0) {
        throw new Error(`${shell} build must not contain usage analytics artifacts, found in: ${failures.join('; ')}`);
    }
}
