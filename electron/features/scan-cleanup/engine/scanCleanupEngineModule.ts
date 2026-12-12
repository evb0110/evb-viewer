import { createHash } from 'node:crypto';
import { existsSync, readFileSync, statSync } from 'node:fs';
import { stat } from 'node:fs/promises';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';
import { hashFileSha256 } from '@electron/utils/hashFileSha256';
import type { IScanCleanupEngineIdentity } from '@electron/features/scan-cleanup/engine/scanCleanupEngineProtocol';

const moduleDir = dirname(fileURLToPath(import.meta.url));

/**
 * Output-affecting runner revision embedded in OCR and conversion identities
 * alongside the compiled WASM module SHA-256 digests.
 */
export const SCAN_CLEANUP_ENGINE_RUNNER_REVISION = '1';

export const SCAN_CLEANUP_SINGLE_WASM_FILENAME = 'evb-scan-cleanup.wasm';
export const SCAN_CLEANUP_THREADS_WASM_FILENAME = 'evb-scan-cleanup-threads.wasm';

interface IElectronProcessFields {
    readonly defaultApp?: boolean;
    readonly resourcesPath?: string;
    readonly electronVersion?: string;
}

interface ICachedModuleDigest {
    wasmPath: string;
    size: number;
    mtimeMs: number;
    sha256: string;
}

export interface IScanCleanupEngineModuleDescriptor {
    wasmPath: string;
    sha256: string;
    identity: IScanCleanupEngineIdentity;
}

export interface IScanCleanupEngineWasmFileDescriptor {
    wasmPath: string;
    sha256: string;
}

let cachedSingleDigest: ICachedModuleDigest | null = null;
let cachedThreadsDigest: ICachedModuleDigest | null = null;
let testWasmPathOverride: string | null | undefined;
let testThreadsWasmPathOverride: string | null | undefined;

function getElectronProcess(): IElectronProcessFields {
    const defaultApp: unknown = Reflect.get(process, 'defaultApp');
    const resourcesPath: unknown = Reflect.get(process, 'resourcesPath');
    const electronVersion: unknown = Reflect.get(process.versions, 'electron');
    return {
        ...(typeof defaultApp === 'boolean' ? { defaultApp } : {}),
        ...(typeof resourcesPath === 'string' ? { resourcesPath } : {}),
        ...(typeof electronVersion === 'string' ? { electronVersion } : {}),
    };
}

export function isPackagedElectronRuntime(currentDir = moduleDir): boolean {
    if (currentDir.includes('app.asar')) {
        return true;
    }
    const proc = getElectronProcess();
    return (
        typeof proc.electronVersion === 'string' &&
        proc.defaultApp !== true &&
        typeof proc.resourcesPath === 'string' &&
        proc.resourcesPath.length > 0
    );
}

function resolvePackagedOrDevWasmPath(fileName: string): string | null {
    if (isPackagedElectronRuntime(moduleDir)) {
        const resourcesPath = getElectronProcess().resourcesPath;
        if (!resourcesPath) {
            return null;
        }
        const unpacked = join(resourcesPath, 'app.asar.unpacked', 'nuxt-output', 'public', 'wasm', fileName);
        return existsSync(unpacked) ? unpacked : null;
    }
    const candidates = [
        join(moduleDir, '..', 'public', 'wasm', fileName),
        join(moduleDir, '..', '..', '..', '..', 'public', 'wasm', fileName),
        join(process.cwd(), 'public', 'wasm', fileName),
        join(moduleDir, '..', 'nuxt-output', 'public', 'wasm', fileName),
        join(process.cwd(), 'nuxt-output', 'public', 'wasm', fileName),
    ];
    return candidates.find((candidate) => existsSync(candidate)) ?? null;
}

/**
 * Resolves the filesystem path of `evb-scan-cleanup.wasm`.
 * Packaged Electron apps read exclusively from `app.asar.unpacked/nuxt-output/public/wasm/`.
 */
export function resolveScanCleanupSingleWasmPath(): string | null {
    if (testWasmPathOverride !== undefined) {
        return testWasmPathOverride;
    }
    return resolvePackagedOrDevWasmPath(SCAN_CLEANUP_SINGLE_WASM_FILENAME);
}

/**
 * Resolves the filesystem path of `evb-scan-cleanup-threads.wasm`.
 * Packaged Electron apps read exclusively from `app.asar.unpacked/nuxt-output/public/wasm/`.
 */
export function resolveScanCleanupThreadsWasmPath(): string | null {
    if (testThreadsWasmPathOverride !== undefined) {
        return testThreadsWasmPathOverride;
    }
    return resolvePackagedOrDevWasmPath(SCAN_CLEANUP_THREADS_WASM_FILENAME);
}

function buildIdentity(singleSha256: string, threadsSha256: string | null): IScanCleanupEngineIdentity {
    return {
        engine: 'wasm',
        modules: {
            single: singleSha256,
            threads: threadsSha256,
        },
        runner: SCAN_CLEANUP_ENGINE_RUNNER_REVISION,
    };
}

async function resolveCachedWasmFileAsync(
    wasmPath: string | null,
    getCache: () => ICachedModuleDigest | null,
    setCache: (entry: ICachedModuleDigest) => void,
    signal?: AbortSignal,
): Promise<IScanCleanupEngineWasmFileDescriptor | null> {
    if (wasmPath === null) {
        return null;
    }
    try {
        const info = await stat(wasmPath);
        if (!info.isFile() || info.size <= 0) {
            return null;
        }
        const cached = getCache();
        if (cached !== null && cached.wasmPath === wasmPath && cached.size === info.size && cached.mtimeMs === info.mtimeMs) {
            return {
                wasmPath,
                sha256: cached.sha256,
            };
        }
        const sha256 = await hashFileSha256(wasmPath, signal);
        setCache({
            wasmPath,
            size: info.size,
            mtimeMs: info.mtimeMs,
            sha256,
        });
        return {
            wasmPath,
            sha256,
        };
    } catch {
        return null;
    }
}

function resolveCachedWasmFileSync(
    wasmPath: string | null,
    getCache: () => ICachedModuleDigest | null,
    setCache: (entry: ICachedModuleDigest) => void,
): IScanCleanupEngineWasmFileDescriptor | null {
    if (wasmPath === null) {
        return null;
    }
    try {
        const info = statSync(wasmPath);
        if (!info.isFile() || info.size <= 0) {
            return null;
        }
        const cached = getCache();
        if (cached !== null && cached.wasmPath === wasmPath && cached.size === info.size && cached.mtimeMs === info.mtimeMs) {
            return {
                wasmPath,
                sha256: cached.sha256,
            };
        }
        const sha256 = createHash('sha256').update(readFileSync(wasmPath)).digest('hex');
        setCache({
            wasmPath,
            size: info.size,
            mtimeMs: info.mtimeMs,
            sha256,
        });
        return {
            wasmPath,
            sha256,
        };
    } catch {
        return null;
    }
}

/**
 * Resolves the threaded WASM module path and hashes its exact bytes using
 * streaming `hashFileSha256`, caching by `(path, size, mtimeMs)`.
 */
export async function resolveScanCleanupEngineThreadsModuleDescriptor(
    signal?: AbortSignal,
): Promise<IScanCleanupEngineWasmFileDescriptor | null> {
    return resolveCachedWasmFileAsync(
        resolveScanCleanupThreadsWasmPath(),
        () => cachedThreadsDigest,
        (entry) => {
            cachedThreadsDigest = entry;
        },
        signal,
    );
}

/**
 * Resolves the single-threaded WASM module path and hashes its exact bytes
 * using streaming `hashFileSha256`, caching by `(path, size, mtimeMs)`.
 * Also resolves `modules.threads` SHA-256 for the engine identity.
 */
export async function resolveScanCleanupEngineModuleDescriptor(signal?: AbortSignal): Promise<IScanCleanupEngineModuleDescriptor | null> {
    const single = await resolveCachedWasmFileAsync(
        resolveScanCleanupSingleWasmPath(),
        () => cachedSingleDigest,
        (entry) => {
            cachedSingleDigest = entry;
        },
        signal,
    );
    if (single === null) {
        return null;
    }
    const threads = await resolveScanCleanupEngineThreadsModuleDescriptor(signal);
    return {
        wasmPath: single.wasmPath,
        sha256: single.sha256,
        identity: buildIdentity(single.sha256, threads?.sha256 ?? null),
    };
}

/**
 * Frozen public identity probe: returns the loadable WASM engine identity or
 * `null` when the module is absent or unreadable.
 */
export async function getScanCleanupEngineIdentity(): Promise<IScanCleanupEngineIdentity | null> {
    const descriptor = await resolveScanCleanupEngineModuleDescriptor();
    return descriptor?.identity ?? null;
}

/**
 * Synchronous identity probe for synchronous recipe/policy callers (such as
 * OCR checkpoint fingerprinting and concurrency policy resolution). Shares
 * the same digest cache as `getScanCleanupEngineIdentity`.
 */
export function getScanCleanupEngineIdentitySync(): IScanCleanupEngineIdentity | null {
    const single = resolveCachedWasmFileSync(
        resolveScanCleanupSingleWasmPath(),
        () => cachedSingleDigest,
        (entry) => {
            cachedSingleDigest = entry;
        },
    );
    if (single === null) {
        return null;
    }
    const threads = resolveCachedWasmFileSync(
        resolveScanCleanupThreadsWasmPath(),
        () => cachedThreadsDigest,
        (entry) => {
            cachedThreadsDigest = entry;
        },
    );
    return buildIdentity(single.sha256, threads?.sha256 ?? null);
}

export function isScanCleanupEngineAvailableSync(): boolean {
    return getScanCleanupEngineIdentitySync() !== null;
}

/** Test-only helper for injecting missing/custom single-threaded WASM module paths. */
export function setScanCleanupEngineWasmPathOverrideForTests(override: string | null | undefined) {
    testWasmPathOverride = override;
    cachedSingleDigest = null;
}

/** Test-only helper for injecting missing/custom threaded WASM module paths. */
export function setScanCleanupEngineThreadsWasmPathOverrideForTests(override: string | null | undefined) {
    testThreadsWasmPathOverride = override;
    cachedThreadsDigest = null;
}

export function clearScanCleanupEngineIdentityCacheForTests() {
    cachedSingleDigest = null;
    cachedThreadsDigest = null;
}
