import { createHash, randomUUID } from 'node:crypto';
import { chmodSync, mkdirSync, readdirSync, readFileSync, renameSync, rmSync, statSync, utimesSync, writeFileSync } from 'node:fs';
import { chmod, mkdir, rename, rm, writeFile } from 'node:fs/promises';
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
 * @param {Uint8Array | string} bytes
 * @returns {string}
 */
export function sha256Hex(bytes) {
    return createHash('sha256').update(bytes).digest('hex');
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
 * Atomically writes a file by writing to a unique sibling temp file, applying
 * optional permissions before rename, and cleaning up on failure.
 * @param {string} targetPath
 * @param {Uint8Array | string} content
 * @param {{mode?: number}} [options]
 */
export function writeFileAtomicSync(targetPath, content, { mode } = {}) {
    mkdirSync(path.dirname(targetPath), { recursive: true });
    const tempPath = `${targetPath}.${process.pid}.${randomUUID()}.tmp`;
    try {
        writeFileSync(tempPath, content);
        if (mode !== undefined) {
            chmodSync(tempPath, mode);
        }
        renameSync(tempPath, targetPath);
    } finally {
        rmSync(tempPath, { force: true });
    }
}

/**
 * Async atomic file write with optional permissions applied before rename.
 * @param {string} targetPath
 * @param {Uint8Array | string} content
 * @param {{mode?: number}} [options]
 */
export async function writeFileAtomic(targetPath, content, { mode } = {}) {
    await mkdir(path.dirname(targetPath), { recursive: true });
    const tempPath = `${targetPath}.${process.pid}.${randomUUID()}.tmp`;
    try {
        await writeFile(tempPath, content);
        if (mode !== undefined) {
            await chmod(tempPath, mode);
        }
        await rename(tempPath, targetPath);
    } finally {
        await rm(tempPath, { force: true });
    }
}

/**
 * Atomically writes a cache entry so concurrent worktrees never observe
 * truncated bytes. Fail-open: filesystem errors return `false` instead of
 * failing the build.
 * @param {string} targetPath
 * @param {Uint8Array | string} content
 * @param {{mode?: number}} [options]
 * @returns {boolean}
 */
export function writeLocalCacheFileAtomic(targetPath, content, options) {
    try {
        writeFileAtomicSync(targetPath, content, options);
        return true;
    } catch {
        return false;
    }
}

/**
 * Reads a cached artifact payload and its companion `.sha256` file, verifies
 * the digest and optional extra validator, evicts both files on corruption,
 * and touches the payload on hit so LRU pruning keeps active entries warm.
 * @param {{
 *   cacheDir: string,
 *   cacheKey: string,
 *   payloadExt: string,
 *   validate?: (bytes: Buffer) => void,
 *   onInvalid?: (error: unknown) => void,
 * }} options
 * @returns {{bytes: Buffer, payloadPath: string, sha256: string} | null}
 */
export function readVerifiedLocalCacheEntry({ cacheDir, cacheKey, payloadExt, validate, onInvalid }) {
    const payloadPath = path.join(cacheDir, `${cacheKey}${payloadExt}`);
    const shaPath = path.join(cacheDir, `${cacheKey}.sha256`);
    const bytes = readLocalCacheFile(payloadPath);
    const expectedShaRaw = readLocalCacheFile(shaPath);
    if (!bytes || !expectedShaRaw) {
        return null;
    }
    const expectedSha = expectedShaRaw.toString('utf8').trim();
    const sha256 = sha256Hex(bytes);
    try {
        if (!expectedSha || sha256 !== expectedSha) {
            throw new Error('cached artifact differs from its recorded digest');
        }
        validate?.(bytes);
    } catch (error) {
        onInvalid?.(error);
        rmSync(payloadPath, { force: true });
        rmSync(shaPath, { force: true });
        return null;
    }
    touchLocalCacheFile(payloadPath);
    return { bytes, payloadPath, sha256 };
}

/**
 * Publishes an artifact's `.sha256` digest before its payload so concurrent
 * readers never observe a payload without its digest, then prunes old entries.
 * @param {{
 *   bytes: Uint8Array,
 *   cacheDir: string,
 *   cacheKey: string,
 *   keepCount: number,
 *   payloadExt: string,
 *   sha256?: string,
 * }} options
 * @returns {boolean}
 */
export function storeVerifiedLocalCacheEntry({ bytes, cacheDir, cacheKey, keepCount, payloadExt, sha256 }) {
    const digest = sha256 ?? sha256Hex(bytes);
    const shaPath = path.join(cacheDir, `${cacheKey}.sha256`);
    const payloadPath = path.join(cacheDir, `${cacheKey}${payloadExt}`);
    if (!writeLocalCacheFileAtomic(shaPath, `${digest}\n`) || !writeLocalCacheFileAtomic(payloadPath, bytes)) {
        return false;
    }
    pruneLocalCacheDirectory(cacheDir, {
        keepCount,
        relatedExtensions: ['.sha256'],
        suffix: payloadExt,
    });
    return true;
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
