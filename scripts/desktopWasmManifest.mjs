import { createHash } from 'node:crypto';
import { readFileSync } from 'node:fs';
import { join, normalize } from 'node:path';
import { readWasmStageRecords } from '../packages/node-runtime/wasmStageRecords.mjs';
import { PREBUILT_WASM_FILES, WASM_ARTIFACTS } from './wasm-artifacts.mjs';

/** @type {Record<import('../packages/node-runtime/verifiedWasmLoader.ts').TDesktopWasmRole, [string, string?]>} */
const ROLES = {
    'page-ops': ['public/wasm/evb-pdf-page-ops.wasm', 'pdf-page-ops'],
    'pdf-tile': ['public/wasm/evb-pdf-tile.wasm', 'pdf-tile'],
    qpdf: ['public/wasm/evb-qpdf.wasm'],
    search: ['public/wasm/evb-pdf-search.wasm', 'pdf-search'],
    djvu: ['public/wasm/evb-djvulibre.wasm'],
    ocr: ['public/wasm/evb-tesseract.wasm'],
    'scan-cleanup': ['public/wasm/evb-scan-cleanup.wasm', 'scan-cleanup'],
    'scan-cleanup-threads': ['public/wasm/evb-scan-cleanup-threads.wasm', 'scan-cleanup-threads'],
    'pdf-image-combine-host': ['resources/wasm/evb-pdf-image-combine-host.wasm', 'pdf-image-combine-host'],
};

/** @param {Buffer} bytes @param {string} expected @param {string} path */
function assertDigest(bytes, expected, path) {
    const actual = createHash('sha256').update(bytes).digest('hex');
    if (actual !== expected) {
        throw new Error(`Desktop WASM SHA-256 mismatch at ${path}: expected ${expected}, got ${actual}`);
    }
}

/** @param {string} root @param {string} path @param {boolean} allowMissing */
function readStage(root, path, allowMissing) {
    try {
        return readFileSync(join(root, path));
    } catch (error) {
        if (allowMissing && /** @type {NodeJS.ErrnoException} */ (error)?.code === 'ENOENT') {
            return undefined;
        }
        throw error;
    }
}

/** @param {string} path */
const packagedPath = (path) => (path.startsWith('public/') ? `nuxt-output/${path}` : path);

/** @param {string} root @returns {Record<string, string | undefined>} */
export function readDesktopWasmPins(root) {
    // The transfer verifier writes this receipt only after checking the attestation and all members.
    const receipt = readStage(root, '.tmp/verified-wasm-transfer.json', true);
    /** @type {Map<string, string> | undefined} */
    let cohort;
    if (receipt !== undefined) {
        const { schemaVersion, files } = JSON.parse(receipt.toString('utf8'));
        if (schemaVersion !== 1 || !Array.isArray(files)) {
            throw new Error('Invalid verified WASM transfer receipt');
        }
        cohort = new Map(files.map(({ path, sha256 }) => [path, sha256]));
    }
    if (process.env.EVB_CONSUME_WASM_TRANSFER === '1' && cohort === undefined) {
        throw new Error('Missing verified WASM transfer receipt');
    }
    const records = cohort === undefined ? readWasmStageRecords(root) : undefined;
    return Object.fromEntries(
        Object.entries(ROLES).map(([role, [path, id]]) => {
            const artifact = WASM_ARTIFACTS.find((row) => row.id === id);
            if (cohort !== undefined) {
                // The transfer restores the Desktop host Combine stage from its attested public alias.
                const alias = artifact?.desktopRelativePath === path ? artifact.publicRelativePath : path;
                return [role, cohort.get(path) ?? cohort.get(alias)];
            }
            return [
                role,
                artifact ? records?.[artifact.id]?.sha256 : PREBUILT_WASM_FILES.find((row) => row.publicRelativePath === path)?.sha256,
            ];
        }),
    );
}

/**
 * The isolated raster session serves only the two immutable URLs embedded
 * in its worker. Keep Electron and the standalone raster harnesses in sync.
 * @param {string} root
 * @param {Record<string, string | undefined>} [pins]
 */
export function desktopWasmDefines(root, pins = readDesktopWasmPins(root)) {
    const assets = JSON.parse(readFileSync(join(root, 'app/platform/browser/browserWasmAssets.generated.json'), 'utf8'));
    return {
        __EVB_DESKTOP_WASM_SHA256__: JSON.stringify(pins),
        __EVB_RASTER_WASM_PATHS__: JSON.stringify({
            pageOps: assets['evb-pdf-page-ops.wasm'].path,
            tile: assets['evb-pdf-tile.wasm'].path,
        }),
    };
}

/** @param {string} root @param {{allowMissing?: boolean}} [options] */
export function readDesktopWasmManifest(root, { allowMissing = false } = {}) {
    const pins = readDesktopWasmPins(root);
    /** @type {Record<string, string>} */
    const manifest = {};
    for (const [role, [path]] of Object.entries(ROLES)) {
        const expected = pins[role];
        const staged = readStage(root, path, allowMissing);
        const copyPath = packagedPath(path);
        const packaged = copyPath === path ? undefined : readStage(root, copyPath, true);
        if (staged === undefined && packaged === undefined) {
            continue;
        }
        if (typeof expected !== 'string' || !/^[0-9a-f]{64}$/u.test(expected)) {
            throw new Error(`Missing or invalid trusted Desktop WASM SHA-256 for ${role} (${path})`);
        }
        if (staged !== undefined) {
            assertDigest(staged, expected, path);
        }
        if (packaged !== undefined) {
            assertDigest(packaged, expected, copyPath);
        }
        if (staged !== undefined) {
            manifest[role] = expected;
        }
    }
    return manifest;
}

/** @param {string} asarPath @param {Record<string, string | undefined>} manifest @param {typeof import('@electron/asar')} asar */
export function assertPackagedDesktopWasm(asarPath, manifest, { extractFile, statFile }) {
    for (const [role, [path]] of Object.entries(ROLES)) {
        const expected = manifest[role];
        if (expected === undefined) {
            throw new Error(`Missing packaged Desktop WASM role: ${role}`);
        }
        // @electron/asar splits lookup names on the platform separator, so Windows needs backslashes.
        const entry = normalize(packagedPath(path));
        const stat = statFile(asarPath, entry);
        const unpacked = 'unpacked' in stat && stat.unpacked === true;
        if (!unpacked) {
            throw new Error(`Invalid packaged location for Desktop WASM role ${role}: ${entry}`);
        }
        assertDigest(extractFile(asarPath, entry), expected, `${asarPath}/${entry}`);
    }
}

const DESKTOP_EXCLUDED_PUBLIC_WASM_NAMES = new Set(['evb-pdf-image-combine-host.wasm']);

/**
 * Verifies every desktop-served entry in app/platform/browser/browserWasmAssets.generated.json
 * resolves to a packaged canonical file under nuxt-output/public/wasm/ with matching SHA-256,
 * guaranteeing electron/protocol.ts's /wasm/by-content/<cohort>/<name> alias stays lossless.
 * @param {string} asarPath
 * @param {string} projectRoot
 * @param {Pick<typeof import('@electron/asar'), 'extractFile'>} asar
 */
export function assertPackagedBrowserWasmAliases(asarPath, projectRoot, { extractFile }) {
    /** @type {Record<string, {path: string, sha256: string}>} */
    const map = JSON.parse(readFileSync(join(projectRoot, 'app/platform/browser/browserWasmAssets.generated.json'), 'utf8'));
    for (const [name, meta] of Object.entries(map)) {
        if (DESKTOP_EXCLUDED_PUBLIC_WASM_NAMES.has(name)) {
            continue;
        }
        const entry = normalize(`nuxt-output/public/wasm/${name}`);
        let bytes;
        try {
            bytes = extractFile(asarPath, entry);
        } catch (error) {
            throw new Error(`Missing canonical packaged WASM for by-content alias (${meta.path}): ${entry}`, { cause: error });
        }
        assertDigest(bytes, meta.sha256, `${asarPath}/${entry}`);
    }
}
