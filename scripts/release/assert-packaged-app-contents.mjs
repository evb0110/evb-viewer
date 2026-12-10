#!/usr/bin/env node

import {readdirSync, readFileSync, statSync} from 'node:fs';
import path from 'node:path';
import {pathToFileURL} from 'node:url';
import {
    collectPublicArtifactContentViolations,
    isForbiddenPublicArtifactPath,
    shouldScanPublicArtifactContent,
} from '../check-build-artifacts-hygiene.mjs';
import {assertPackagedBrowserWasmAliases, assertPackagedDesktopWasm, readDesktopWasmManifest} from '../desktopWasmManifest.mjs';
import {activePdfjsManifest, isExcludedDesktopPdfjsSnapshotEntry, readActivePdfjsSnapshot} from '../package-pdfjs.cjs';
import {WASM_ARTIFACTS} from '../wasm-artifacts.mjs';

/** @typedef {{fileName: string}} IWorkerBundle */

const {WORKER_BUNDLES} = /** @type {{WORKER_BUNDLES: IWorkerBundle[]}} */ (
    await import(new URL('../../packages/electron-worker-bundles/electronWorkerBundles.js', import.meta.url).href)
);

const RELEASE_DIR = path.resolve(process.cwd(), process.argv[2] ?? 'release');

// Both single-threaded and threaded scan-cleanup WASM modules ship on desktop
// (Node worker threads use SharedArrayBuffer without cross-origin isolation).
/** @type {readonly string[]} */
const WEB_ONLY_WASM_ENTRIES = [];

export const REQUIRED_ASAR_ENTRIES = [
    '/package.json',
    '/dist-electron/main.js',
    '/dist-electron/preload.cjs',
    '/dist-electron/package.json',
    ...WORKER_BUNDLES.map((bundle) => `/dist-electron/${bundle.fileName}`),
    '/nuxt-output/public/electron/index.html',
    '/nuxt-output/public/_nuxt',
    ...WASM_ARTIFACTS.map((artifact) =>
        artifact.desktopRelativePath
            ? `/${artifact.desktopRelativePath}`
            : `/nuxt-output/public/${artifact.publicRelativePath.replace('public/', '')}`,
    ).filter((entry) => !WEB_ONLY_WASM_ENTRIES.includes(entry)),
    // Desktop OCR, DjVu, and qpdf run the same WASM engines as the browser, in worker threads.
    '/nuxt-output/public/wasm/evb-tesseract.mjs',
    '/nuxt-output/public/wasm/evb-tesseract.wasm',
    '/nuxt-output/public/wasm/evb-djvulibre.mjs',
    '/nuxt-output/public/wasm/evb-djvulibre.wasm',
    '/nuxt-output/public/wasm/evb-qpdf.mjs',
    '/nuxt-output/public/wasm/evb-qpdf.wasm',
];

export const REQUIRED_ASAR_PREFIXES = ['/dist-electron/main-chunk-'];

export const FORBIDDEN_EXACT_ENTRIES = [
    '/nuxt-output/public/evb-viewer-seo.png',
    '/nuxt-output/public/evb-viewer-preview-cropped.png',
    '/nuxt-output/public/evb-viewer-og.png',
    '/nuxt-output/public/robots.txt',
    '/nuxt-output/public/sitemap.xml',
    '/nuxt-output/public/wasm/evb-pdf-image-combine-host.wasm',
    ...WEB_ONLY_WASM_ENTRIES,
];

export const FORBIDDEN_PREFIXES = [
    '/node_modules',
    '/vendor',
    '/poppler',
    '/resources/poppler',
    '/scan-cleanup',
    '/resources/scan-cleanup',
    '/nuxt-output/public/wasm/by-content',
];

export const EXPECTED_UNPACKED_DIST_ELECTRON = [...WORKER_BUNDLES.map((bundle) => bundle.fileName), 'package.json'].sort();

/** @param {string} rootDir */
function findAsarArchives(rootDir) {
    const archives = [];
    const stack = [rootDir];

    while (stack.length > 0) {
        const current = stack.pop();
        if (current === undefined) {
            continue;
        }
        let entries;
        try {
            entries = readdirSync(current, {withFileTypes: true});
        } catch {
            continue;
        }

        for (const entry of entries) {
            const entryPath = path.join(current, entry.name);
            if (entry.isDirectory() && entry.name !== 'app.asar.unpacked') {
                stack.push(entryPath);
                continue;
            }
            if (entry.isFile() && entry.name === 'app.asar') {
                archives.push(entryPath);
            }
        }
    }

    return archives;
}

/** @param {string} entry */
export function normalizeAsarEntry(entry) {
    const normalizedEntry = entry.replaceAll('\\', '/');
    return normalizedEntry.startsWith('/') ? normalizedEntry : `/${normalizedEntry}`;
}

// Entries are compared in their normalized `/a/b` form, but @electron/asar splits
// lookup names on the platform separator, so Windows needs backslashes.
/** @param {string} entry */
function toAsarLookupName(entry) {
    return path.normalize(entry.slice(1));
}

/** @param {string[]} entries */
export function normalizeAsarEntries(entries) {
    return [...new Set(entries.map(normalizeAsarEntry))];
}

/** @param {string[]} entries */
export function collectEntryViolations(entries) {
    const problems = [];
    const entrySet = new Set(entries);

    for (const required of REQUIRED_ASAR_ENTRIES) {
        if (!entrySet.has(required)) {
            problems.push(`missing required entry: ${required}`);
        }
    }
    for (const requiredPrefix of REQUIRED_ASAR_PREFIXES) {
        if (!entries.some((entry) => entry.startsWith(requiredPrefix))) {
            problems.push(`missing required entry prefix: ${requiredPrefix}`);
        }
    }

    for (const entry of entries) {
        if (FORBIDDEN_EXACT_ENTRIES.includes(entry) || /^\/nuxt-output\/public\/wasm\/evb-tesseract-.*\.(?:mjs|wasm)$/u.test(entry)) {
            problems.push(`forbidden entry present: ${entry}`);
            continue;
        }
        if (FORBIDDEN_PREFIXES.some((prefix) => entry === prefix || entry.startsWith(`${prefix}/`))) {
            problems.push(`forbidden entry present: ${entry}`);
            continue;
        }
        if (entry.endsWith('.map')) {
            problems.push(`source map should not ship: ${entry}`);
            continue;
        }
        if (entry.endsWith('.d.ts') || entry.endsWith('.d.mts')) {
            problems.push(`PDF.js declaration should not ship: ${entry}`);
            continue;
        }
        if (isForbiddenPublicArtifactPath(entry.slice(1))) {
            problems.push(`private staging path should not ship: ${entry}`);
            continue;
        }
        if (entry.endsWith('.meta.json')) {
            problems.push(`bundle metafile should not ship: ${entry}`);
            continue;
        }
        if (entry.endsWith('.tgz') || entry.endsWith('.tar.gz')) {
            problems.push(`archive should not ship: ${entry}`);
            continue;
        }
        if (
            /\/(?:pdfjs-dist|pdfjs-dist-codex-preview)(?:\/|$)/u.test(entry) ||
            /(?:^|\/)(?:pdf\.sandbox|pdf\.min)\.mjs$/u.test(entry) ||
            /(?:^|\/)(?:pdf_viewer|pdf\.worker)\.mjs\.map$/u.test(entry) ||
            /(?:^|\/)image_decoders\//u.test(entry)
        ) {
            problems.push(`complete or alternate PDF.js package content should not ship: ${entry}`);
            continue;
        }
        if (
            entry.endsWith('.d.ts') ||
            /\/pdfjs-dist[^/]*\.(?:md|map)$/u.test(entry) ||
            /(?:^|\/)(?:patches?|[^/]+\.(?:patch|orig|rej|bak))(?:\/|$)/u.test(entry)
        ) {
            problems.push(`PDF.js development artifact should not ship: ${entry}`);
            continue;
        }
        if (path.posix.basename(entry).startsWith('favicon-dev')) {
            problems.push(`dev favicon should not ship: ${entry}`);
        }
    }

    return problems;
}

/** @param {string} asarPath */
export function collectUnpackedViolations(asarPath) {
    const unpackedDistElectron = path.join(`${asarPath}.unpacked`, 'dist-electron');
    let actual;
    try {
        actual = readdirSync(unpackedDistElectron).sort();
    } catch {
        return [`missing unpacked directory: ${unpackedDistElectron}`];
    }

    const problems = [];
    const expectedSet = new Set(EXPECTED_UNPACKED_DIST_ELECTRON);
    const actualSet = new Set(actual);

    for (const expected of EXPECTED_UNPACKED_DIST_ELECTRON) {
        if (!actualSet.has(expected)) {
            problems.push(`missing unpacked file: dist-electron/${expected}`);
        }
    }
    for (const present of actual) {
        if (!expectedSet.has(present)) {
            problems.push(`unexpected unpacked file: dist-electron/${present}`);
        }
        if (shouldScanPublicArtifactContent(present)) {
            const filePath = path.join(unpackedDistElectron, present);
            try {
                const content = readFileSync(filePath);
                for (const problem of collectPublicArtifactContentViolations(content, {target: 'desktop'})) {
                    problems.push(`forbidden unpacked content in dist-electron/${present}: ${problem}`);
                }
            } catch {
                // Missing expected files have their own stable error above.
            }
        }
    }

    const unpackedPackageJsonPath = path.join(unpackedDistElectron, 'package.json');
    try {
        const parsed = JSON.parse(readFileSync(unpackedPackageJsonPath, 'utf8'));
        if (parsed.type !== 'module') {
            problems.push('unpacked dist-electron/package.json must declare "type": "module"');
        }
    } catch {
        // Missing file already reported above.
    }

    const unpackedWasmDir = path.join(`${asarPath}.unpacked`, 'nuxt-output', 'public', 'wasm');
    for (const wasmFile of [
        'evb-tesseract.mjs',
        'evb-tesseract.wasm',
        'evb-pdf-search.wasm',
        'evb-pdf-page-ops.wasm',
        'evb-qpdf.mjs',
        'evb-qpdf.wasm',
        'evb-scan-cleanup.wasm',
        'evb-scan-cleanup-threads.wasm',
    ]) {
        const wasmPath = path.join(unpackedWasmDir, wasmFile);
        try {
            if (!statSync(wasmPath).isFile()) {
                problems.push(`missing unpacked file: nuxt-output/public/wasm/${wasmFile}`);
            }
        } catch {
            problems.push(`missing unpacked file: nuxt-output/public/wasm/${wasmFile}`);
        }
    }
    const unpackedDesktopHostWasmPath = path.join(`${asarPath}.unpacked`, 'resources', 'wasm', 'evb-pdf-image-combine-host.wasm');
    try {
        if (!statSync(unpackedDesktopHostWasmPath).isFile()) {
            problems.push('missing unpacked file: resources/wasm/evb-pdf-image-combine-host.wasm');
        }
    } catch {
        problems.push('missing unpacked file: resources/wasm/evb-pdf-image-combine-host.wasm');
    }

    return problems;
}

const PACKAGED_PDFJS_ROOT = '/nuxt-output/public/pdf';
// The runtime entries the main-process PDF.js owner validates before any Node
// consumer reads them (PDFJS_SNAPSHOT_REQUIRED_ENTRIES in electron/pdf/pdfjsSnapshot.ts).
export const REQUIRED_PDFJS_SNAPSHOT_ENTRIES = ['standard_fonts', 'cmaps', 'wasm', 'iccs', 'pdf.worker.min.mjs', '.pdfjs-version'];

/**
 * Checks that app.asar carries every file of the active PDF.js snapshot,
 * dotfiles such as `.pdfjs-version` included, and nothing else under `pdf/`
 * besides `assets.json`.
 * @param {string[]} entries normalized `/a/b` ASAR entries
 * @param {string} activePdf active snapshot digest
 * @param {string[]} snapshotFiles snapshot-relative paths from the source tree, in platform form
 * @returns {string[]}
 */
export function collectPdfjsSnapshotEntryViolations(entries, activePdf, snapshotFiles) {
    const problems = [];
    const entrySet = new Set(entries);
    const manifestEntry = `${PACKAGED_PDFJS_ROOT}/assets.json`;
    const snapshotEntry = `${PACKAGED_PDFJS_ROOT}/${activePdf}`;
    const requiredRelatives = new Set([
        ...REQUIRED_PDFJS_SNAPSHOT_ENTRIES,
        ...snapshotFiles.map((file) => file.split(path.sep).join('/')).filter((relative) => !isExcludedDesktopPdfjsSnapshotEntry(relative)),
    ]);
    for (const relative of requiredRelatives) {
        const required = `${snapshotEntry}/${relative}`;
        if (!entrySet.has(required)) {
            problems.push(`Missing active PDF.js entry: ${required}`);
        }
    }
    for (const entry of entries) {
        if (entry.startsWith(`${snapshotEntry}/`) && isExcludedDesktopPdfjsSnapshotEntry(entry.slice(`${snapshotEntry}/`.length))) {
            problems.push(`Excluded desktop PDF.js entry should not ship: ${entry}`);
            continue;
        }
        if (
            entry.startsWith(`${PACKAGED_PDFJS_ROOT}/`) &&
            entry !== manifestEntry &&
            entry !== snapshotEntry &&
            !entry.startsWith(`${snapshotEntry}/`)
        ) {
            problems.push(`Redundant PDF.js entry: ${entry}`);
        }
    }
    return problems;
}

/** @returns {Promise<void>} */
export async function main() {
    const asar = await import('@electron/asar');

    statSync(RELEASE_DIR);
    const archives = findAsarArchives(RELEASE_DIR);
    if (archives.length === 0) {
        throw new Error(`No app.asar found under ${RELEASE_DIR}`);
    }

    const failures = [];
    const wasmManifest = readDesktopWasmManifest(process.cwd());
    const publicRoot = path.join(process.cwd(), 'public');
    const activePdf = readActivePdfjsSnapshot(publicRoot);
    const manifestEntry = `${PACKAGED_PDFJS_ROOT}/assets.json`;
    const snapshotFiles = readdirSync(path.join(publicRoot, 'pdf', activePdf), {recursive: true, encoding: 'utf8'});
    for (const asarPath of archives) {
        assertPackagedDesktopWasm(asarPath, wasmManifest, asar);
        assertPackagedBrowserWasmAliases(asarPath, process.cwd(), asar);
        const entries = normalizeAsarEntries(asar.listPackage(asarPath, {isPack: false}));
        const contentProblems = [];
        for (const entry of entries) {
            if (!shouldScanPublicArtifactContent(entry)) {
                continue;
            }
            let content;
            try {
                content = asar.extractFile(asarPath, toAsarLookupName(entry));
            } catch {
                continue;
            }
            const target = entry.startsWith('/nuxt-output/public/') ? 'desktop-renderer' : 'desktop';
            for (const problem of collectPublicArtifactContentViolations(content, {target})) {
                contentProblems.push(`forbidden ASAR content in ${entry}: ${problem}`);
            }
        }
        const problems = [...collectEntryViolations(entries), ...collectUnpackedViolations(asarPath), ...contentProblems];
        const entrySet = new Set(entries);
        if (
            !entrySet.has(manifestEntry) ||
            asar.extractFile(asarPath, toAsarLookupName(manifestEntry)).toString('utf8') !== activePdfjsManifest(activePdf)
        ) {
            problems.push('Packaged PDF.js manifest must name only the active snapshot');
        }
        problems.push(...collectPdfjsSnapshotEntryViolations(entries, activePdf, snapshotFiles));
        if (problems.length > 0) {
            failures.push({
                asarPath,
                problems,
            });
        } else {
            process.stdout.write(`Packaged app contents OK: ${asarPath} (${entries.length} entries)\n`);
        }
    }

    if (failures.length > 0) {
        for (const failure of failures) {
            process.stderr.write(`Packaged app contents check failed: ${failure.asarPath}\n`);
            for (const problem of failure.problems.slice(0, 50)) {
                process.stderr.write(`  - ${problem}\n`);
            }
            if (failure.problems.length > 50) {
                process.stderr.write(`  ... and ${failure.problems.length - 50} more\n`);
            }
        }
        process.exit(1);
    }
}

if (process.argv[1] && import.meta.url === pathToFileURL(process.argv[1]).href) {
    await main();
}
