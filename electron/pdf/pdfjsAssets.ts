import {existsSync, readFileSync} from 'node:fs';
import {join} from 'node:path';

export const PDFJS_SNAPSHOT_ID_PATTERN = /^[a-f0-9]{64}$/u;

export interface IResolvedPdfjsSnapshot {
    /** Directory containing `assets.json` (or the flat PDF.js root when no manifest exists). */
    readonly baseDir: string;
    /** Active 64-hex snapshot directory under `baseDir`, or `baseDir` itself in flat layouts. */
    readonly assetRoot: string;
    /** Active 64-hex snapshot digest from `assets.json[0]`, or `null` when unavailable. */
    readonly snapshotId: string | null;
}

/**
 * Reads the active PDF.js snapshot digest (`assets.json[0]`) from `pdfDir`.
 * Returns `null` when the manifest is missing, malformed, or names no valid digest.
 */
export function readActivePdfjsSnapshotId(pdfDir: string): string | null {
    const manifestPath = join(pdfDir, 'assets.json');
    if (!existsSync(manifestPath)) {
        return null;
    }
    try {
        const manifest = JSON.parse(readFileSync(manifestPath, 'utf8')) as unknown;
        const ids = typeof manifest === 'string' ? [manifest] : Array.isArray(manifest) ? manifest : [];
        const firstId = ids[0];
        return typeof firstId === 'string' && PDFJS_SNAPSHOT_ID_PATTERN.test(firstId) ? firstId : null;
    } catch {
        return null;
    }
}

/**
 * Resolves the active PDF.js asset root inside one `pdf/` base directory.
 * Packaged apps ship only `assets.json` and `<snapshotId>/*` under
 * `app.asar/nuxt-output/public/pdf`, while dev checkouts also keep flat copies.
 * Prefer the active snapshot directory whenever present so dev and packaged
 * builds exercise the same layout, falling back to `pdfDir` for flat fixtures.
 */
export function resolvePdfjsSnapshotInDir(pdfDir: string): IResolvedPdfjsSnapshot {
    const snapshotId = readActivePdfjsSnapshotId(pdfDir);
    if (snapshotId !== null) {
        const snapshotDir = join(pdfDir, snapshotId);
        if (existsSync(snapshotDir)) {
            return {
                baseDir: pdfDir,
                assetRoot: snapshotDir,
                snapshotId,
            };
        }
    }
    return {
        baseDir: pdfDir,
        assetRoot: pdfDir,
        snapshotId,
    };
}

/**
 * Resolves one file inside the selected PDF.js asset root.
 */
export function resolvePdfjsSnapshotFile(snapshot: IResolvedPdfjsSnapshot, relativePath: string): string | null {
    const filePath = join(snapshot.assetRoot, relativePath);
    return existsSync(filePath) ? filePath : null;
}

export function getDefaultPdfjsBaseDirCandidates(options?: {resourcesPath?: unknown; cwd?: string}): string[] {
    const candidates: string[] = [];
    const resourcesPath =
        options && 'resourcesPath' in options
            ? options.resourcesPath
            : (process as NodeJS.Process & {resourcesPath?: unknown}).resourcesPath;
    if (typeof resourcesPath === 'string' && resourcesPath.length > 0) {
        candidates.push(
            join(resourcesPath, 'app.asar', 'nuxt-output', 'public', 'pdf'),
            join(resourcesPath, 'app', 'nuxt-output', 'public', 'pdf'),
        );
    }
    const cwd = options?.cwd ?? process.cwd();
    candidates.push(join(cwd, 'nuxt-output', 'public', 'pdf'), join(cwd, 'public', 'pdf'));
    return candidates;
}

/**
 * Finds the first candidate `pdf/` directory whose active snapshot (or flat
 * root fallback) contains `standard_fonts`.
 */
export function findPdfjsAssetRoot(candidates: readonly string[] = getDefaultPdfjsBaseDirCandidates()): string | null {
    for (const candidate of candidates) {
        const snapshot = resolvePdfjsSnapshotInDir(candidate);
        if (existsSync(join(snapshot.assetRoot, 'standard_fonts'))) {
            return snapshot.assetRoot;
        }
    }
    return null;
}
