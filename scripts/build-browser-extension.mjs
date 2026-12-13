#!/usr/bin/env node
// Builds the Chrome extension into dist-chrome-extension/: the browser
// workspace as a client-only page (nuxt.config.ts, EVB_BROWSER_EXTENSION_BUILD),
// the extension's service worker and open page (packages/chrome-extension),
// its manifest and locale strings, and a zip of the whole for the store.
//
//   node scripts/build-browser-extension.mjs [--skip-app-build]
//
// --skip-app-build repackages the last workspace build, for extension-only edits.

import { spawnSync } from 'node:child_process';
import { createHash } from 'node:crypto';
import {
    cpSync,
    existsSync,
    lstatSync,
    mkdirSync,
    readdirSync,
    readFileSync,
    readlinkSync,
    rmSync,
    statSync,
    writeFileSync,
} from 'node:fs';
import path from 'node:path';
import { pathToFileURL } from 'node:url';
import esbuild from 'esbuild';
import { promoteCiBrowserWasm } from './promote-ci-browser-wasm.mjs';
import { assertBrowserWasmMap, BROWSER_WASM_CONTENT_DIRECTORY } from './stage-browser-wasm.mjs';
import { assertTransferredWasmOutput } from './wasm-transfer.mjs';
import { describeReleaseVersion } from './lib/release-version.mjs';
import { assertWasmBinaryAbi } from './lib/wasm-binary-abi.mjs';
import { REQUIRED_WEB_WASM_ASSETS } from './wasm-artifacts.mjs';

const projectRoot = path.resolve(import.meta.dirname, '..');
const extensionSourceRoot = path.join(projectRoot, 'packages/chrome-extension');
const cacheRoot = path.join(projectRoot, '.devkit/cache/chrome-extension');
const nuxtOutputRoot = path.join(cacheRoot, 'nuxt-output');
const nuxtPublicRoot = path.join(nuxtOutputRoot, 'public');
const outputRoot = path.join(projectRoot, 'dist-chrome-extension');
const unpackedRoot = path.join(outputRoot, 'unpacked');

// Output of the workspace build that the extension does not serve: other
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
/** @type {Record<string, string>} */
const CHROME_LOCALE_BY_APP_LOCALE = {
    de: 'de',
    en: 'en',
    es: 'es',
    fr: 'fr',
    it: 'it',
    nl: 'nl',
    pt: 'pt_PT',
    'pt-BR': 'pt_BR',
    ru: 'ru',
};
// core-js's IE8 Object.create polyfill builds a hidden iframe or ActiveX
// document from "<script>" and "javascript:" strings. Chrome Web Store review
// reports that as obfuscated code, so no packaged script may carry it.
const STORE_UNREADABLE_SCRIPT_MARKERS = ['NullProtoObjectViaIFrame', 'NullProtoObjectViaActiveX', 'ActiveXObject', 'IE_PROTO'];
const MAX_DESCRIPTION_LENGTH = 132;
const INLINE_SCRIPT_PATTERN = /<script\b([^>]*)>([\s\S]*?)<\/script>/giu;
const NON_EXECUTABLE_SCRIPT_TYPE = /\btype\s*=\s*["']?application\/(?:ld\+)?json\b/iu;

/** @param {string} command @param {string[]} args @param {{cwd?: string, env?: NodeJS.ProcessEnv}} [options] */
function run(command, args, { cwd = projectRoot, env = process.env } = {}) {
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

/** @param {string} appVersion @param {boolean} consumeTransfer */
function buildWorkspace(appVersion, consumeTransfer) {
    run(process.execPath, ['scripts/ensure-wasm-artifacts.mjs'], {
        env: consumeTransfer ? { ...process.env, EVB_CONSUME_WASM_TRANSFER: '1' } : process.env,
    });
    run(process.execPath, ['--import', 'tsx', 'scripts/generateBuildArtifacts.ts']);
    try {
        run(process.execPath, [path.join(projectRoot, 'node_modules/nuxt/bin/nuxt.mjs'), 'generate'], {
            env: {
                ...process.env,
                EVB_APP_VERSION: appVersion,
                EVB_BROWSER_EXTENSION_BUILD: '1',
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
}

/** @param {string} name */
function isPackagedName(name) {
    return !name.startsWith('.');
}

/**
 * Copies the workspace build into the extension, keeping only the current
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
 */
export function assertPackagedWasmAbi(root, members) {
    const abiBySourcePath = new Map(REQUIRED_WEB_WASM_ASSETS.map(({ relativePath, abi }) => [`public/${relativePath}`, abi]));
    for (const { key, sourcePath, sha256 } of members) {
        const label = `Chrome extension asset ${key}`;
        let bytes;
        try {
            bytes = readFileSync(path.join(root, key));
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

/**
 * Fails the build when a packaged script carries code the store rejects.
 * @param {string} root
 */
export function assertStoreReadableScripts(root) {
    const failures = [];
    for (const entry of readdirSync(root, { recursive: true, withFileTypes: true })) {
        if (!entry.isFile() || !/\.m?js$/u.test(entry.name)) {
            continue;
        }
        const file = path.join(entry.parentPath, entry.name);
        const source = readFileSync(file, 'utf8');
        const markers = STORE_UNREADABLE_SCRIPT_MARKERS.filter((marker) => source.includes(marker));
        if (markers.length > 0) {
            failures.push(`${path.relative(root, file).split(path.sep).join('/')} (${markers.join(', ')})`);
        }
    }
    if (failures.length > 0) {
        throw new Error(`Chrome Web Store review rejects core-js's IE iframe and ActiveX polyfill, found in: ${failures.join('; ')}`);
    }
}

const EXTENSION_FORBIDDEN_ANALYTICS_MARKERS = ['stats.evb-viewer.com', 'api/send'];

/**
 * Fails the build when the Chrome extension bundle carries any usage analytics endpoint or sender marker.
 * @param {string} root
 */
export function assertNoUsageAnalyticsArtifacts(root) {
    const failures = [];
    for (const entry of readdirSync(root, { recursive: true, withFileTypes: true })) {
        if (!entry.isFile() || !/\.(?:m?js|html|json)$/u.test(entry.name)) {
            continue;
        }
        const file = path.join(entry.parentPath, entry.name);
        const source = readFileSync(file, 'utf8');
        const markers = EXTENSION_FORBIDDEN_ANALYTICS_MARKERS.filter((marker) => source.includes(marker));
        if (markers.length > 0) {
            failures.push(`${path.relative(root, file).split(path.sep).join('/')} (${markers.join(', ')})`);
        }
    }
    if (failures.length > 0) {
        throw new Error(`Chrome extension build must not contain usage analytics artifacts, found in: ${failures.join('; ')}`);
    }
}

/**
 * An extension page runs only its own script files, so each inline script becomes one.
 * @param {string} htmlPath
 */
function externalizeInlineScripts(htmlPath) {
    const html = readFileSync(htmlPath, 'utf8');
    const rewritten = html.replace(
        INLINE_SCRIPT_PATTERN,
        (/** @type {string} */ tag, /** @type {string} */ attributes, /** @type {string} */ source) => {
            if (/\bsrc\s*=/iu.test(attributes) || NON_EXECUTABLE_SCRIPT_TYPE.test(attributes)) {
                return tag;
            }
            if (/\btype\s*=\s*["']?importmap\b/iu.test(attributes)) {
                throw new Error(`${path.relative(unpackedRoot, htmlPath)} has an inline import map, which an extension page cannot run`);
            }
            const fileName = `inline-${createHash('sha256').update(source).digest('hex').slice(0, 16)}.js`;
            writeFileSync(path.join(unpackedRoot, 'assets', fileName), source);
            return `<script${attributes} src="/assets/${fileName}"></script>`;
        },
    );
    writeFileSync(htmlPath, rewritten);
}

/** @typedef {{extensionName: string, extensionDescription: string, openViewer: string}} IExtensionLocaleStrings */

/** @returns {Promise<Record<string, IExtensionLocaleStrings>>} */
async function readLocaleStrings() {
    const { tsImport } = await import('tsx/esm/api');
    /** @type {{LOCALE_DEFINITIONS: ReadonlyArray<{code: string, file: string}>}} */
    const { LOCALE_DEFINITIONS } = await tsImport('../packages/i18n-core/localeDefinitions.ts', import.meta.url);
    /** @type {Record<string, IExtensionLocaleStrings>} */
    const locales = {};
    for (const { code, file } of LOCALE_DEFINITIONS) {
        const chromeLocale = CHROME_LOCALE_BY_APP_LOCALE[code];
        if (!chromeLocale) {
            throw new Error(`No Chrome locale for the app locale ${code}`);
        }
        /** @type {{default: {app: {title: unknown}, browserExtension: {description: unknown, openViewer: unknown}}}} */
        const { default: messages } = await tsImport(`../packages/i18n-app/messages/${file}`, import.meta.url);
        const strings = {
            extensionName: messages.app.title,
            extensionDescription: messages.browserExtension.description,
            openViewer: messages.browserExtension.openViewer,
        };
        for (const [key, value] of Object.entries(strings)) {
            if (typeof value !== 'string' || !value) {
                throw new Error(`The ${code} messages have no ${key} for the extension`);
            }
        }
        const checked = /** @type {IExtensionLocaleStrings} */ (strings);
        if (checked.extensionDescription.length > MAX_DESCRIPTION_LENGTH) {
            throw new Error(`The ${code} extension description is longer than Chrome's ${String(MAX_DESCRIPTION_LENGTH)} characters`);
        }
        locales[chromeLocale] = checked;
    }
    return locales;
}

/**
 * Names the build. EVB_APP_VERSION, when set, names it as given. Otherwise the
 * newest release tag does (scripts/lib/release-version.mjs), with the commits
 * past it as Chrome's fourth number: package.json holds a version only in
 * release builds, and the store accepts only an upload numbered above the last.
 * @returns {{appVersion: string, chromeVersion: string}}
 */
function resolveExtensionVersion() {
    const envVersion = process.env.EVB_APP_VERSION?.trim().replace(/^v/u, '');
    if (!envVersion) {
        const { version, commitsSinceTag, commit } = describeReleaseVersion(projectRoot);
        return commitsSinceTag === 0
            ? { appVersion: version, chromeVersion: version }
            : { appVersion: `${version}+${commit}`, chromeVersion: `${version}.${commitsSinceTag}` };
    }
    // Chrome takes up to four dot-separated integers; a prerelease tag goes in version_name.
    const release = /^(\d+)\.(\d+)\.(\d+)(?:\.(\d+))?(?:$|[-+])/u.exec(envVersion);
    const parts = release?.slice(1).filter((part) => part !== undefined);
    if (!parts) {
        throw new Error(`EVB_APP_VERSION ${envVersion} cannot be a Chrome extension version`);
    }
    return { appVersion: envVersion, chromeVersion: parts.join('.') };
}

/** @param {{appVersion: string, chromeVersion: string}} version */
function createManifest({ appVersion, chromeVersion }) {
    if (chromeVersion.split('.').some((part) => (part.length > 1 && part.startsWith('0')) || Number(part) > 65_535)) {
        throw new Error(`${chromeVersion} cannot be a Chrome extension version`);
    }
    const manifest = JSON.parse(readFileSync(path.join(extensionSourceRoot, 'manifest.json'), 'utf8'));
    manifest.version = chromeVersion;
    if (chromeVersion !== appVersion) {
        manifest.version_name = appVersion;
    }
    return manifest;
}

async function bundleExtensionScripts() {
    await esbuild.build({
        absWorkingDir: projectRoot,
        bundle: true,
        entryPoints: {
            open: path.join(extensionSourceRoot, 'src/openPage.ts'),
            'service-worker': path.join(extensionSourceRoot, 'src/serviceWorker.ts'),
        },
        format: 'esm',
        legalComments: 'none',
        logLevel: 'warning',
        minify: true,
        outdir: unpackedRoot,
        target: 'chrome128',
        tsconfig: path.join(extensionSourceRoot, 'tsconfig.json'),
    });
}

/**
 * Chrome refuses an extension whose root holds a name starting with "_" other than _locales.
 * @param {string} root
 */
function assertLoadableNames(root) {
    const reserved = readdirSync(root).filter((name) => name.startsWith('_') && name !== '_locales');
    if (reserved.length > 0) {
        throw new Error(`Chrome reserves root names that start with "_": ${reserved.join(', ')}`);
    }
}

/** @param {string} root */
function directorySize(root) {
    return readdirSync(root, { recursive: true })
        .map((entry) => path.join(root, String(entry)))
        .filter((entry) => statSync(entry).isFile())
        .reduce((total, entry) => total + statSync(entry).size, 0);
}

async function main() {
    const version = resolveExtensionVersion();
    const consumeTransfer = !process.argv.includes('--local-wasm');
    if (consumeTransfer) {
        if (spawnSync('git', ['status', '--porcelain'], { cwd: projectRoot, encoding: 'utf8' }).stdout?.trim()) {
            throw new Error('Store extension builds require a clean checkout. Use --local-wasm for development.');
        }
        await promoteCiBrowserWasm(projectRoot, projectRoot);
    }
    if (!process.argv.includes('--skip-app-build')) {
        buildWorkspace(version.appVersion, consumeTransfer);
    }
    if (!existsSync(path.join(nuxtPublicRoot, 'index.html'))) {
        throw new Error(`No workspace build at ${path.relative(projectRoot, nuxtPublicRoot)}; run without --skip-app-build`);
    }

    if (consumeTransfer) {
        assertTransferredWasmOutput(projectRoot, nuxtPublicRoot);
    }
    rmSync(outputRoot, {
        force: true,
        recursive: true,
    });
    mkdirSync(unpackedRoot, { recursive: true });
    const wasmMembers = assertBrowserWasmMap(projectRoot)
        .filter(({ mv3 }) => mv3)
        .flatMap(({ members }) => members);
    copyWorkspaceOutput(nuxtPublicRoot, unpackedRoot, new Set(wasmMembers.map(({ key }) => key)));
    externalizeInlineScripts(path.join(unpackedRoot, 'index.html'));

    cpSync(path.join(extensionSourceRoot, 'static'), unpackedRoot, { recursive: true });
    cpSync(path.join(extensionSourceRoot, 'icons'), path.join(unpackedRoot, 'icons'), { recursive: true });
    await bundleExtensionScripts();
    for (const [locale, strings] of Object.entries(await readLocaleStrings())) {
        const localeRoot = path.join(unpackedRoot, '_locales', locale);
        mkdirSync(localeRoot, { recursive: true });
        writeFileSync(
            path.join(localeRoot, 'messages.json'),
            `${JSON.stringify(Object.fromEntries(Object.entries(strings).map(([key, message]) => [key, { message }])), null, 4)}\n`,
        );
    }
    const manifest = createManifest(version);
    writeFileSync(path.join(unpackedRoot, 'manifest.json'), `${JSON.stringify(manifest, null, 4)}\n`);
    if (!existsSync(path.join(unpackedRoot, 'licenses/THIRD-PARTY-NOTICES.txt'))) {
        throw new Error('Missing third-party notices in the extension build');
    }
    assertLoadableNames(unpackedRoot);
    assertStoreReadableScripts(unpackedRoot);
    assertNoUsageAnalyticsArtifacts(unpackedRoot);
    assertPackagedWasmAbi(unpackedRoot, wasmMembers);

    const zipPath = path.join(outputRoot, `evb-viewer-chrome-${manifest.version_name ?? manifest.version}.zip`);
    run('zip', ['-q', '-r', '-X', zipPath, '.'], { cwd: unpackedRoot });
    console.log(
        `Chrome extension ${manifest.version}: ${path.relative(projectRoot, unpackedRoot)} (${(directorySize(unpackedRoot) / 1_048_576).toFixed(1)} MiB), ${path.relative(projectRoot, zipPath)} (${(statSync(zipPath).size / 1_048_576).toFixed(1)} MiB)`,
    );
}

if (process.argv[1] && pathToFileURL(path.resolve(process.argv[1])).href === import.meta.url) {
    await main();
}
