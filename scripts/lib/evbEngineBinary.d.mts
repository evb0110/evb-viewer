export function resolveEvbEngineBinary(
    repositoryRoot: string,
    options?: {
        env?: NodeJS.ProcessEnv;
        platform?: NodeJS.Platform;
        arch?: string;
        exists?: (path: string) => boolean;
    },
): {
    binaryPath: string | null;
    configuredPath: string | null;
    source: 'env' | 'discovered';
    searchedPaths: string[];
};
