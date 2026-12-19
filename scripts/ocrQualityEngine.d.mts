declare module '@scripts/ocrQualityEngine.mjs' {
    export function resolveEvbEngineBinary(
        repositoryRoot: string,
        options?: { env?: NodeJS.ProcessEnv; platform?: NodeJS.Platform; arch?: string; exists?: (path: string) => boolean },
    ): { binaryPath: string | null; configuredPath: string | null; source: 'env' | 'discovered'; searchedPaths: string[] };
    export function runEvbEngineJob(
        binaryPath: string,
        request: Record<string, unknown>,
        options?: { onProgress?: (completed: number, total: number) => void; timeoutMs?: number },
    ): Promise<{
        result: { output: string | null; kind: string; report: Record<string, unknown> };
        progressEvents: Array<{ completed: number; total: number }>;
    }>;
}
