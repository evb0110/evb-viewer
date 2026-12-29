function readRuntimeConfigAppVersion(): string {
    if (typeof useRuntimeConfig !== 'function') {
        return '';
    }
    try {
        const value: unknown = useRuntimeConfig().public.appVersion;
        return typeof value === 'string' ? value.trim() : '';
    } catch {
        return '';
    }
}

/**
 * Single renderer owner for the application version.
 * Reads Nuxt's `runtimeConfig.public.appVersion` with an optional fallback.
 */
export function resolveRendererAppVersion(fallbackVersion?: string): string {
    const runtimeVersion = readRuntimeConfigAppVersion();
    if (runtimeVersion) {
        return runtimeVersion;
    }
    return fallbackVersion?.trim() ?? '';
}
