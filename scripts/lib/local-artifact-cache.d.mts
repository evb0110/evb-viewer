export const ARTIFACT_CACHE_MISS_EXIT_CODE: 3;
export class ArtifactCacheMissError extends Error {}
export function getArtifactCliExitCode(error: unknown): number;
export function resolveLocalArtifactCacheDir(env?: NodeJS.ProcessEnv): string | null;

export function normalizeProjectRootForCache<T>(value: T, projectRoot: string): T;

export function normalizeCacheInputLabel(projectRoot: string, filePath: string): string;

export function sha256Hex(bytes: Uint8Array | string): string;

export function readLocalCacheFile(targetPath: string): Buffer | null;

export function touchLocalCacheFile(targetPath: string): void;

export function writeFileAtomicSync(targetPath: string, content: Uint8Array | string, options?: { mode?: number }): void;

export function writeFileAtomic(targetPath: string, content: Uint8Array | string, options?: { mode?: number }): Promise<void>;

export function writeLocalCacheFileAtomic(targetPath: string, content: Uint8Array | string, options?: { mode?: number }): boolean;

export function readVerifiedLocalCacheEntry(options: {
    cacheDir: string;
    cacheKey: string;
    payloadExt: string;
    validate?: (bytes: Buffer) => void;
    onInvalid?: (error: unknown) => void;
}): { bytes: Buffer; payloadPath: string; sha256: string } | null;

export function storeVerifiedLocalCacheEntry(options: {
    bytes: Uint8Array;
    cacheDir: string;
    cacheKey: string;
    keepCount: number;
    payloadExt: string;
    sha256?: string;
}): boolean;

export function pruneLocalCacheDirectory(
    dirPath: string,
    options?: {
        keepCount?: number;
        relatedExtensions?: string[];
        suffix?: string;
    },
): void;
