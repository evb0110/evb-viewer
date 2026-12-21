export function resolveLocalArtifactCacheDir(env?: NodeJS.ProcessEnv): string | null;

export function normalizeProjectRootForCache<T>(value: T, projectRoot: string): T;

export function normalizeCacheInputLabel(projectRoot: string, filePath: string): string;

export function readLocalCacheFile(targetPath: string): Buffer | null;

export function touchLocalCacheFile(targetPath: string): void;

export function writeLocalCacheFileAtomic(targetPath: string, content: Uint8Array | string): boolean;

export function pruneLocalCacheDirectory(
    dirPath: string,
    options?: {
        keepCount?: number;
        relatedExtensions?: string[];
        suffix?: string;
    },
): void;
