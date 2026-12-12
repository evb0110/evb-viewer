import { lstatSync } from 'node:fs';
import type { WebContents } from 'electron';
import { sep } from 'path';
import { createLogger } from '@electron/utils/createLogger';
import { onSenderLifetimeEnd } from '@electron/utils/onSenderLifetimeEnd';
import { normalizeExistingPath } from '@electron/utils/normalizeExistingPath';
import { isReservedTempPath } from '@electron/utils/pathValidator';
import { normalizePathForLookup } from '@electron/file-access/normalizePathForLookup';
import type { TBrand } from '@contracts/brand';

export type TOpenPath = TBrand<string, 'OpenPath'>;

const logger = createLogger('open-path-capabilities');
interface IOpenPathGrant {
    expiresAtMs: number;
}

const allowedOpenPathsByOwner = new Map<number, Map<string, IOpenPathGrant>>();
const exportsByOwner = new Map<number, Map<string, IOpenPathGrant>>();
const allowedRevealPathsByOwner = new Map<number, Map<string, IOpenPathGrant>>();
const ownerCleanupRegistered = new Set<number>();
export const MAX_ALLOWED_OPEN_PATHS = 2_048;
export const OPEN_PATH_CAPABILITY_TTL_MS = 24 * 60 * 60 * 1000;

function pruneAllowedPathMap(allowedPathsByOwner: Map<number, Map<string, IOpenPathGrant>>, now: number) {
    for (const [ownerId, allowedOpenPaths] of allowedPathsByOwner.entries()) {
        for (const [filePath, grant] of allowedOpenPaths.entries()) {
            if (grant.expiresAtMs <= now) {
                allowedOpenPaths.delete(filePath);
            }
        }

        while (allowedOpenPaths.size > MAX_ALLOWED_OPEN_PATHS) {
            const oldestPath = allowedOpenPaths.keys().next().value;
            if (!oldestPath) {
                return;
            }
            allowedOpenPaths.delete(oldestPath);
        }

        if (allowedOpenPaths.size === 0) {
            allowedPathsByOwner.delete(ownerId);
        }
    }
}

function pruneAllowedPaths(now = Date.now()) {
    pruneAllowedPathMap(allowedOpenPathsByOwner, now);
    pruneAllowedPathMap(allowedRevealPathsByOwner, now);
    pruneAllowedPathMap(exportsByOwner, now);
}

function getAllowedPaths(allowedPathsByOwner: Map<number, Map<string, IOpenPathGrant>>, ownerId: number) {
    let allowedOpenPaths = allowedPathsByOwner.get(ownerId);
    if (!allowedOpenPaths) {
        allowedOpenPaths = new Map<string, IOpenPathGrant>();
        allowedPathsByOwner.set(ownerId, allowedOpenPaths);
    }
    return allowedOpenPaths;
}

function removeAllowedPathsForOwner(ownerId: number) {
    allowedOpenPathsByOwner.delete(ownerId);
    allowedRevealPathsByOwner.delete(ownerId);
    exportsByOwner.delete(ownerId);
    ownerCleanupRegistered.delete(ownerId);
}

function getOwnerId(owner: number | WebContents) {
    if (typeof owner === 'number') {
        return owner;
    }

    return typeof owner.id === 'number' ? owner.id : 0;
}

function registerOwnerCleanup(owner: number | WebContents, ownerId: number) {
    if (typeof owner === 'number' || ownerId === 0 || ownerCleanupRegistered.has(ownerId)) {
        return;
    }

    if (typeof owner.isDestroyed === 'function' && owner.isDestroyed()) {
        removeAllowedPathsForOwner(ownerId);
        return;
    }

    if (typeof owner.on !== 'function') {
        return;
    }

    ownerCleanupRegistered.add(ownerId);
    const stop = onSenderLifetimeEnd(
        owner,
        () => {
            stop();
            removeAllowedPathsForOwner(ownerId);
        },
        { navigation: true },
    );
}

function isDestroyedOwner(owner: number | WebContents) {
    return typeof owner !== 'number' && typeof owner.isDestroyed === 'function' && owner.isDestroyed();
}

function isReservedOpenPath(rawPath: string, normalizedPath: string) {
    return isReservedTempPath(rawPath) || isReservedTempPath(normalizedPath);
}

/** Grants every path that resolves; one expiration sweep covers the whole batch. */
function allowPathsForWebContents(
    allowedPathsByOwner: Map<number, Map<string, IOpenPathGrant>>,
    owner: number | WebContents,
    filePaths: readonly string[],
) {
    const normalizedPaths = filePaths.map((filePath) => {
        const normalizedPath = normalizeExistingPath(filePath);
        if (normalizedPath === null || isReservedOpenPath(filePath, normalizedPath)) {
            return null;
        }
        return normalizedPath as TOpenPath;
    });
    if (normalizedPaths.every((normalizedPath) => normalizedPath === null)) {
        return normalizedPaths;
    }

    if (isDestroyedOwner(owner)) {
        return normalizedPaths.map(() => null);
    }

    const ownerId = getOwnerId(owner);
    registerOwnerCleanup(owner, ownerId);
    const allowedOpenPaths = getAllowedPaths(allowedPathsByOwner, ownerId);
    const expiresAtMs = Date.now() + OPEN_PATH_CAPABILITY_TTL_MS;
    for (const normalizedPath of normalizedPaths) {
        if (normalizedPath !== null) {
            const identity = normalizePathForLookup(normalizedPath);
            allowedOpenPaths.delete(identity);
            allowedOpenPaths.set(identity, { expiresAtMs });
        }
    }
    pruneAllowedPaths();
    // A batch larger than the owner's cap loses its oldest grants to the
    // prune; report only the paths that are still granted.
    return normalizedPaths.map((normalizedPath) =>
        normalizedPath !== null && allowedOpenPaths.has(normalizePathForLookup(normalizedPath)) ? normalizedPath : null,
    );
}

export function allowOpenPath(filePath: string, owner: WebContents) {
    return allowPathsForWebContents(allowedOpenPathsByOwner, owner, [filePath])[0] ?? null;
}

export function allowOpenPaths(filePaths: readonly string[], owner: WebContents) {
    return allowPathsForWebContents(allowedOpenPathsByOwner, owner, filePaths);
}

const OPENABLE_EXPORT = /\.(?:docx|pdf|png|jpe?g|webp|tiff?|bmp)$/iu;

// Only completed exports may be opened in the OS default application.
export function allowExportPath(filePath: string, owner: WebContents) {
    const path = allowRevealPath(filePath, owner);
    if (path && OPENABLE_EXPORT.test(path)) {
        allowPathsForWebContents(exportsByOwner, owner, [path]);
    }
}

export function resolveExportPath(filePath: string, owner: WebContents) {
    const path = normalizeExistingPath(filePath);
    if (!path || !OPENABLE_EXPORT.test(path) || !isAllowedPath(exportsByOwner, path, owner)) {
        return null;
    }
    return lstatSync(path, { throwIfNoEntry: false })?.isFile() ? path : null;
}

export function allowRevealPath(filePath: string, owner: WebContents) {
    return allowPathsForWebContents(allowedRevealPathsByOwner, owner, [filePath])[0] ?? null;
}

export function allowRevealPaths(filePaths: readonly string[], owner: WebContents) {
    return allowPathsForWebContents(allowedRevealPathsByOwner, owner, filePaths);
}

/**
 * Narrow numeric-owner grant helpers strictly for non-WebContents call sites
 * (such as unit tests or headless main-process setup). IPC-originated grants
 * must use `allowOpenPath` / `allowOpenPaths` / `allowRevealPath` /
 * `allowRevealPaths` with a live `WebContents` so destroyed renderers are
 * rejected and cleaned up automatically.
 */
export function allowOpenPathForOwnerId(filePath: string, ownerId = 0) {
    return allowPathsForWebContents(allowedOpenPathsByOwner, ownerId, [filePath])[0] ?? null;
}

export function allowOpenPathsForOwnerId(filePaths: readonly string[], ownerId = 0) {
    return allowPathsForWebContents(allowedOpenPathsByOwner, ownerId, filePaths);
}

export function allowRevealPathForOwnerId(filePath: string, ownerId = 0) {
    return allowPathsForWebContents(allowedRevealPathsByOwner, ownerId, [filePath])[0] ?? null;
}

export function allowRevealPathsForOwnerId(filePaths: readonly string[], ownerId = 0) {
    return allowPathsForWebContents(allowedRevealPathsByOwner, ownerId, filePaths);
}

function isAllowedPath(allowedPathsByOwner: Map<number, Map<string, IOpenPathGrant>>, filePath: string, owner?: number | WebContents) {
    const normalizedPath = normalizeExistingPath(filePath);
    if (!normalizedPath || isReservedOpenPath(filePath, normalizedPath)) {
        return false;
    }

    if (owner !== undefined && isDestroyedOwner(owner)) {
        return false;
    }

    const ownerId = getOwnerId(owner ?? 0);
    const allowedOpenPaths = allowedPathsByOwner.get(ownerId);
    const identity = normalizePathForLookup(normalizedPath);
    const grant = allowedOpenPaths?.get(identity);
    if (!grant) {
        return false;
    }

    if (grant.expiresAtMs <= Date.now()) {
        allowedOpenPaths?.delete(identity);
        if (allowedOpenPaths?.size === 0) {
            allowedPathsByOwner.delete(ownerId);
        }
        return false;
    }

    return true;
}

/** Whether a path resolves to an existing file, independent of any grant. */
export function isOpenPathAccessible(rawPath: string) {
    if (typeof rawPath !== 'string' || rawPath.trim() === '') {
        return false;
    }
    const normalizedPath = normalizeExistingPath(rawPath);
    return normalizedPath !== null && !isReservedOpenPath(rawPath, normalizedPath);
}

export function requireOpenPath(rawPath: string, owner?: number | WebContents): TOpenPath {
    if (typeof rawPath !== 'string' || rawPath.trim() === '') {
        throw new Error('Path not accessible');
    }

    const normalizedPath = normalizeExistingPath(rawPath);
    if (!normalizedPath) {
        throw new Error('Path not accessible');
    }

    if (isReservedOpenPath(rawPath, normalizedPath) || !isAllowedPath(allowedOpenPathsByOwner, normalizedPath, owner)) {
        throw new Error(`Path not allowed: ${rawPath}`);
    }

    return normalizedPath as TOpenPath;
}

export function requireRevealPath(rawPath: string, owner?: number | WebContents): TOpenPath {
    if (typeof rawPath !== 'string' || rawPath.trim() === '') {
        throw new Error('Path not accessible');
    }

    const normalizedPath = normalizeExistingPath(rawPath);
    if (!normalizedPath) {
        throw new Error('Path not accessible');
    }

    if (
        isReservedOpenPath(rawPath, normalizedPath) ||
        (!isAllowedPath(allowedRevealPathsByOwner, normalizedPath, owner) && !isAllowedPath(allowedOpenPathsByOwner, normalizedPath, owner))
    ) {
        throw new Error(`Path not allowed: ${rawPath}`);
    }

    return normalizedPath as TOpenPath;
}

/** Revokes the path from every owner, or from `owner` alone when given. */
export function removeAllowedOpenPath(filePath: string, owner?: number | WebContents) {
    const normalizedPath = normalizeExistingPath(filePath);
    if (!normalizedPath) {
        return;
    }
    const owners = owner === undefined ? allowedOpenPathsByOwner.values() : [allowedOpenPathsByOwner.get(getOwnerId(owner))];
    for (const allowedOpenPaths of owners) {
        allowedOpenPaths?.delete(normalizePathForLookup(normalizedPath));
    }
}

export function removeAllowedRevealPath(filePath: string) {
    const normalizedPath = normalizeExistingPath(filePath);
    if (!normalizedPath) {
        return;
    }
    for (const allowedRevealPaths of allowedRevealPathsByOwner.values()) {
        allowedRevealPaths.delete(normalizePathForLookup(normalizedPath));
    }
}

export function logRejectedOpenPath(filePath: string) {
    const normalizedPath = normalizeExistingPath(filePath);
    const displayPath = normalizedPath ? normalizedPath.split(sep).slice(-3).join(sep) : '<invalid>';
    logger.warn('Rejected renderer direct-open request without a main-issued capability', { displayPath });
}
