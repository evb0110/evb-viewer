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

/** Single renderer owner for the application version. */
export function resolveRendererAppVersion(fallbackVersion?: string): string {
    return readRuntimeConfigAppVersion() || (fallbackVersion?.trim() ?? '');
}
