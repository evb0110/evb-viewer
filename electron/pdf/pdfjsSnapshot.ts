import {existsSync, readFileSync} from 'node:fs';
import {dirname, join, sep} from 'node:path';
import {fileURLToPath} from 'node:url';

// Worker-safe: no Electron imports. The main-process owner in pdfjsAssets.ts
// chooses the `pdf/` directory; Node workers receive the resolved asset root.

export const PDFJS_SNAPSHOT_ID_PATTERN = /^[a-f0-9]{64}$/u;

/** Entries every active PDF.js snapshot carries, in dev checkouts and in app.asar. */
export const PDFJS_SNAPSHOT_REQUIRED_ENTRIES = ['standard_fonts', 'cmaps', 'wasm', 'iccs', 'pdf.worker.min.mjs', '.pdfjs-version'] as const;

export interface IPdfjsSnapshot {
    /** The `pdf/` directory that holds `assets.json`. */
    readonly baseDir: string;
    /** `<baseDir>/<snapshotId>`: the directory PDF.js reads fonts, CMaps, Wasm and ICC profiles from. */
    readonly assetRoot: string;
    /** Active 64-hex snapshot digest named by `assets.json[0]`. */
    readonly snapshotId: string;
    /** pdfjs-dist version stamped into the active snapshot. */
    readonly version: string;
}

/**
 * Reads and validates the active PDF.js snapshot in one `pdf/` directory.
 * Packaged apps ship only `assets.json` and its first-named snapshot, so the
 * snapshot is the only layout: a missing or malformed manifest, or a snapshot
 * without its runtime assets, throws instead of falling back to another path.
 */
export function readPdfjsSnapshot(baseDir: string): IPdfjsSnapshot {
    const manifestPath = join(baseDir, 'assets.json');
    let manifest: unknown;
    try {
        manifest = JSON.parse(readFileSync(manifestPath, 'utf8'));
    } catch (error) {
        throw new Error(`PDF.js snapshot manifest is unreadable: ${manifestPath}`, {cause: error});
    }
    const snapshotId = Array.isArray(manifest) ? (manifest as unknown[])[0] : undefined;
    if (typeof snapshotId !== 'string' || !PDFJS_SNAPSHOT_ID_PATTERN.test(snapshotId)) {
        throw new Error(`PDF.js snapshot manifest names no active snapshot: ${manifestPath}`);
    }
    const assetRoot = join(baseDir, snapshotId);
    const missing = PDFJS_SNAPSHOT_REQUIRED_ENTRIES.filter((entry) => !existsSync(join(assetRoot, entry)));
    if (missing.length > 0) {
        throw new Error(`Active PDF.js snapshot ${assetRoot} is missing: ${missing.join(', ')}`);
    }
    const version = readFileSync(join(assetRoot, '.pdfjs-version'), 'utf8').trim();
    if (version.length === 0) {
        throw new Error(`Active PDF.js snapshot ${assetRoot} has an empty .pdfjs-version`);
    }
    return Object.freeze({
        baseDir,
        assetRoot,
        snapshotId,
        version,
    });
}

/**
 * The asset directories PDF.js in Node reads from `assetRoot`. PDF.js calls
 * fs.readFile(`${directory}${name}`), and fs does not open a `file://` string,
 * so each value is a filesystem path with the trailing '/' PDF.js requires
 * (Windows fs accepts it too).
 */
export function resolvePdfjsNodeAssetUrls(assetRoot: string) {
    const directory = (name: string) => {
        const assetDir = join(assetRoot, name);
        if (!existsSync(assetDir)) {
            throw new Error(`PDF.js asset directory is missing: ${assetDir}`);
        }
        return assetDir.endsWith(sep) ? `${assetDir.slice(0, -1)}/` : `${assetDir}/`;
    };
    return {
        standardFontDataUrl: directory('standard_fonts'),
        cMapUrl: directory('cmaps'),
        wasmUrl: directory('wasm'),
        iccUrl: directory('iccs'),
    };
}

let checkoutAssetRoot: string | null = null;

/**
 * Test-only default for direct source imports (Vitest, E2E fixture helpers):
 * this checkout's active snapshot, located from this source file. Desktop code
 * passes the root `getBundledPdfjsSnapshot` resolved, and bundled workers get
 * it in `workerData`, so a packaged app never reaches this path.
 */
export function readCheckoutPdfjsAssetRoot() {
    checkoutAssetRoot ??= readPdfjsSnapshot(join(dirname(fileURLToPath(import.meta.url)), '..', '..', 'public', 'pdf')).assetRoot;
    return checkoutAssetRoot;
}
