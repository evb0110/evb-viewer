#!/usr/bin/env node

import { existsSync, readdirSync, readFileSync } from 'node:fs';
import path from 'node:path';
import { pathToFileURL } from 'node:url';

const ELECTRON_INDEX_ASAR_ENTRY = 'nuxt-output/public/electron/index.html';

/**
 * Extracts the baked `public.appVersion` from Nuxt's serialized runtimeConfig
 * inside `nuxt-output/public/electron/index.html`.
 * @param {string} html
 * @returns {string | null}
 */
export function extractBakedNuxtAppVersion(html) {
    const match = /\bpublic\s*:\s*\{[^}]*\bappVersion\s*:\s*(?:"([^"]+)"|'([^']+)')/u.exec(html);
    const version = (match?.[1] ?? match?.[2] ?? '').trim();
    return version || null;
}

/**
 * Extracts `CFBundleShortVersionString` from a macOS XML `Info.plist`.
 * @param {string} plistXml
 * @returns {string | null}
 */
export function extractMacInfoPlistVersion(plistXml) {
    const match = /<key>\s*CFBundleShortVersionString\s*<\/key>\s*<string>\s*([^<]+?)\s*<\/string>/u.exec(plistXml);
    const version = match?.[1]?.trim() ?? '';
    return version || null;
}

/**
 * Resolves the sibling `Contents/Info.plist` when `asarPath` lives inside a
 * macOS `.app/Contents/Resources/app.asar` bundle.
 * @param {string} asarPath
 * @returns {string | null}
 */
function inferMacInfoPlistPath(asarPath) {
    const resourcesDir = path.dirname(asarPath);
    const contentsDir = path.dirname(resourcesDir);
    if (path.basename(resourcesDir) !== 'Resources' || path.basename(contentsDir) !== 'Contents') {
        return null;
    }
    const candidate = path.join(contentsDir, 'Info.plist');
    return existsSync(candidate) ? candidate : null;
}

/**
 * Asserts that `app.asar/package.json`, the baked Nuxt renderer config in
 * `app.asar/nuxt-output/public/electron/index.html`, and (on macOS)
 * `Contents/Info.plist` all agree on one application version.
 * @param {{
 *   asarPath: string;
 *   expectedVersion?: string;
 *   asar: Pick<typeof import('@electron/asar'), 'extractFile'>;
 *   infoPlistPath?: string;
 * }} options
 * @returns {{
 *   packageVersion: string;
 *   nuxtAppVersion: string;
 *   infoPlistVersion: string | null;
 * }}
 */
export function assertPackagedVersionConsistency({ asarPath, expectedVersion, asar, infoPlistPath }) {
    const metadata = JSON.parse(asar.extractFile(asarPath, 'package.json').toString('utf8'));
    const packageVersion = typeof metadata?.version === 'string' ? metadata.version.trim() : '';
    if (!packageVersion) {
        throw new Error(`Packaged ${asarPath} package.json does not define a version.`);
    }
    const targetVersion = expectedVersion?.trim() || packageVersion;
    if (packageVersion !== targetVersion) {
        throw new Error(`Packaged app version is ${packageVersion}; expected ${targetVersion}`);
    }

    const electronIndexHtml = asar.extractFile(asarPath, path.normalize(ELECTRON_INDEX_ASAR_ENTRY)).toString('utf8');
    const nuxtAppVersion = extractBakedNuxtAppVersion(electronIndexHtml);
    if (nuxtAppVersion === null) {
        throw new Error(`Could not find baked runtimeConfig.public.appVersion in ${ELECTRON_INDEX_ASAR_ENTRY} inside ${asarPath}.`);
    }
    if (nuxtAppVersion !== targetVersion) {
        throw new Error(
            `Packaged version mismatch: app.asar/package.json is ${packageVersion}, ` +
                `but ${ELECTRON_INDEX_ASAR_ENTRY} was built for ${nuxtAppVersion}. ` +
                `Rebuild with EVB_APP_VERSION=${targetVersion} (or matching package.json version) before packaging.`,
        );
    }

    const resolvedInfoPlistPath = infoPlistPath ?? inferMacInfoPlistPath(asarPath);
    let infoPlistVersion = null;
    if (resolvedInfoPlistPath) {
        if (!existsSync(resolvedInfoPlistPath)) {
            throw new Error(`Expected macOS Info.plist at ${resolvedInfoPlistPath}`);
        }
        infoPlistVersion = extractMacInfoPlistVersion(readFileSync(resolvedInfoPlistPath, 'utf8'));
        if (infoPlistVersion === null) {
            throw new Error(`Could not find CFBundleShortVersionString in ${resolvedInfoPlistPath}`);
        }
        if (infoPlistVersion !== targetVersion) {
            throw new Error(
                `Packaged macOS Info.plist CFBundleShortVersionString is ${infoPlistVersion}; expected ${targetVersion} (${resolvedInfoPlistPath}).`,
            );
        }
    }

    return {
        packageVersion,
        nuxtAppVersion,
        infoPlistVersion,
    };
}

/** @param {string} releaseDir @returns {string[]} */
function findAppAsarArchives(releaseDir) {
    /** @type {string[]} */
    const archives = [];
    /** @param {string} directory */
    function visit(directory) {
        for (const entry of readdirSync(directory, { withFileTypes: true })) {
            const file = path.join(directory, entry.name);
            if (entry.isDirectory()) {
                visit(file);
            } else if (entry.isFile() && entry.name === 'app.asar') {
                archives.push(file);
            }
        }
    }
    visit(releaseDir);
    return archives;
}

if (process.argv[1] && import.meta.url === pathToFileURL(process.argv[1]).href) {
    const releaseDir = path.resolve(process.argv[2] ?? 'release');
    const expectedVersion = process.argv[3];
    if (!expectedVersion) {
        throw new Error('Usage: assert-packaged-version.mjs <release-dir> <version>');
    }
    const archives = findAppAsarArchives(releaseDir);
    const archive = archives[0];
    if (archives.length !== 1 || archive === undefined) {
        throw new Error(`Expected one packaged app.asar, found ${archives.length}`);
    }
    const asar = await import('@electron/asar');
    const verified = assertPackagedVersionConsistency({
        asarPath: archive,
        expectedVersion,
        asar,
    });
    const plistNote = verified.infoPlistVersion ? `, Info.plist=${verified.infoPlistVersion}` : '';
    process.stdout.write(
        `Packaged version verified: app.asar=${verified.packageVersion}, renderer=${verified.nuxtAppVersion}${plistNote}.\n`,
    );
}
