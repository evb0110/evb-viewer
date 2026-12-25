import { randomUUID } from 'node:crypto';
import { mkdirSync, readdirSync, readFileSync, renameSync, rmSync, statSync, utimesSync, writeFileSync } from 'node:fs';
import { homedir } from 'node:os';
import path from 'node:path';

const PROJECT_ROOT_PLACEHOLDER = '<evb-project-root>';

/** Exit code of a `--restore-only` run that only lacked cached artifacts, so callers can tell a miss from a failure. */
export const ARTIFACT_CACHE_MISS_EXIT_CODE = 3;

export class ArtifactCacheMissError extends Error {}

/** @param {unknown} error */
export function getArtifactCliExitCode(error) {
    return error instanceof ArtifactCacheMissError ? ARTIFACT_CACHE_MISS_EXIT_CODE : 1;
}

/**
 * Resolves the user-level cross-worktree artifact cache root on local hosts.
 * Disabled automatically under CI, Vitest (unless explicitly pointed at a
 * test directory), or when `EVB_LOCAL_ARTIFACT_CACHE=0`.
 * @param {NodeJS.ProcessEnv} [env]
 * @returns {string | null}
 */
export function resolveLocalArtifactCacheDir(env = process.env) {
    if (env.EVB_LOCAL_ARTIFACT_CACHE === '0') {
        return null;
    }
    const explicitDir = env.EVB_LOCAL_ARTIFACT_CACHE_DIR?.trim();
    if (explicitDir) {
        return path.resolve(explicitDir);
    }
    if (env.CI || env.VITEST) {
        return null;
    }
    return path.join(homedir(), '.cache', 'evb-viewer');
}

/**
 * Replaces the checkout root in strings, arrays, and plain objects so cache
 * keys match across sibling git worktrees on the same host.
 * @template T
 * @param {T} value
 * @param {string} projectRoot
 * @returns {T}
 */
export function normalizeProjectRootForCache(value, projectRoot) {
    const resolvedRoot = path.resolve(projectRoot);
    const posixRoot = resolvedRoot.split(path.sep).join('/');

    /** @param {unknown} entry @returns {unknown} */
    const visit = (entry) => {
        if (typeof entry === 'string') {
            let normalized = entry.replaceAll(resolvedRoot, PROJECT_ROOT_PLACEHOLDER);
            if (posixRoot !== resolvedRoot) {
                normalized = normalized.replaceAll(posixRoot, PROJECT_ROOT_PLACEHOLDER);
            }
            return normalized;
        }
        if (Array.isArray(entry)) {
            return entry.map((item) => visit(item));
        }
        if (entry && typeof entry === 'object') {
            return Object.fromEntries(Object.entries(entry).map(([key, item]) => [key, visit(item)]));
        }
        return entry;
    };

    return /** @type {T} */ (visit(value));
}

/**
 * Produces a worktree-depth-independent label for a fingerprinted input file.
 * Files inside `projectRoot` use their repo-relative path; external host files
 * (such as `~/.cargo/config.toml`) use their resolved absolute path.
 * @param {string} projectRoot
 * @param {string} filePath
 * @returns {string}
 */
export function normalizeCacheInputLabel(projectRoot, filePath) {
    const resolvedRoot = path.resolve(projectRoot);
    const resolvedFile = path.resolve(filePath);
    const relative = path.relative(resolvedRoot, resolvedFile);
    if (relative && !relative.startsWith('..') && !path.isAbsolute(relative)) {
        return relative.split(path.sep).join('/');
    }
    return resolvedFile.split(path.sep).join('/');
}

/**
 * Fail-open read from the local artifact cache.
 * @param {string} targetPath
 * @returns {Buffer | null}
 */
export function readLocalCacheFile(targetPath) {
    try {
        return readFileSync(targetPath);
    } catch {
        return null;
    }
}

/**
 * Updates a cache file's access and modification timestamps so frequently
 * restored entries stay fresh under `pruneLocalCacheDirectory`. Fail-open.
 * @param {string} targetPath
 */
export function touchLocalCacheFile(targetPath) {
    const now = new Date();
    try {
        utimesSync(targetPath, now, now);
    } catch {
        // Ignore missing or read-only cache entries.
    }
}

/**
 * Atomically writes a cache entry so concurrent worktrees never observe
 * truncated bytes. Fail-open: filesystem errors return `false` instead of
 * failing the build.
 * @param {string} targetPath
 * @param {Uint8Array | string} content
 * @returns {boolean}
 */
export function writeLocalCacheFileAtomic(targetPath, content) {
    const tempPath = `${targetPath}.${process.pid}.${randomUUID()}.tmp`;
    try {
        mkdirSync(path.dirname(targetPath), { recursive: true });
        writeFileSync(tempPath, content);
        renameSync(tempPath, targetPath);
        return true;
    } catch {
        rmSync(tempPath, { force: true });
        return false;
    }
}

/**
 * Retains only the newest `keepCount` cached files matching `suffix` in a
 * single artifact cache directory, pruning older entries and any companion
 * metadata files. Fail-open on concurrent deletions.
 * @param {string} dirPath
 * @param {{keepCount?: number, relatedExtensions?: string[], suffix?: string}} [options]
 */
export function pruneLocalCacheDirectory(dirPath, { keepCount = 3, relatedExtensions = [], suffix = '' } = {}) {
    try {
        const entries = readdirSync(dirPath, { withFileTypes: true })
            .filter((entry) => entry.isFile() && !entry.name.endsWith('.tmp') && entry.name.endsWith(suffix))
            .map((entry) => {
                const fullPath = path.join(dirPath, entry.name);
                try {
                    return {
                        fullPath,
                        mtimeMs: statSync(fullPath).mtimeMs,
                        name: entry.name,
                    };
                } catch {
                    return null;
                }
            })
            .filter((entry) => entry !== null)
            .sort((left, right) => right.mtimeMs - left.mtimeMs);

        for (const stale of entries.slice(Math.max(0, keepCount))) {
            rmSync(stale.fullPath, { force: true });
            const stem = suffix ? stale.name.slice(0, -suffix.length) : stale.name;
            for (const ext of relatedExtensions) {
                rmSync(path.join(dirPath, `${stem}${ext}`), { force: true });
            }
        }
    } catch {
        // Ignore missing directory or concurrent pruning by another worktree.
    }
}
