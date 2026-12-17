import { awaitWithAbort } from '@app/utils/asyncHelpers';
import { installAndroidDocuments } from '@app/platform/android/androidExternalDocuments';
import { androidUpdatesCapability, onShutdownSaveFlushRequest } from '@app/platform/android/androidUpdatesCapability';
import { bootProbePdf } from '@app/platform/android/bootProbePdf';
import { evbShell } from '@app/platform/android/bridge';
import { browserPlatformApi } from '@app/platform/browserPlatformApi';
import { sanitizeAllowedExternalUrl } from '@contracts/externalUrl';
import type { IPlatformApi } from '@contracts/platformApi';

export const ANDROID_OVERRIDDEN_CAPABILITIES = [
    'updates',
    'shell',
    'scanCleanup',
    'ocr',
    'pageOps',
] as const satisfies readonly (keyof IPlatformApi)[];

const androidOverrides = {
    updates: androidUpdatesCapability,
    shell: {
        openExternal: (url: string) => evbShell.openExternal({ url: sanitizeAllowedExternalUrl(url) }),
    },
    // Until a native engine passes parity, keep execution in the foreground
    // using the same lazy worker transports, settings and cancellation as web.
    scanCleanup: { ...browserPlatformApi.scanCleanup },
    ocr: { ...browserPlatformApi.ocr },
    pageOps: { ...browserPlatformApi.pageOps },
} satisfies Required<Pick<IPlatformApi, (typeof ANDROID_OVERRIDDEN_CAPABILITIES)[number]>>;

export const androidPlatformApi = { ...browserPlatformApi, ...androidOverrides } satisfies IPlatformApi;

export function initializeAndroidPlatform() {
    installAndroidDocuments();
    androidPlatformApi.system.onShutdownSaveFlushRequest = onShutdownSaveFlushRequest;
    return androidPlatformApi;
}

export async function markBundleHealthy() {
    // A main-thread WASM load does not exercise WebView worker routing.
    // Include queue time in the deadline and leave room for the native boot watchdog.
    const { runBrowserEngine } = await import('@app/platform/browser-api/runBrowserEngine');
    const signal = AbortSignal.timeout(15_000);
    const probe = runBrowserEngine({ kind: 'pdf-structure', options: { kind: 'page-count' } }, [new Blob([bootProbePdf()])], { signal });
    const { report } = await awaitWithAbort(probe, signal);
    if (report.pageCount !== 1 || report.warnings.length) {
        throw new Error('The document engine failed the Android bundle health check');
    }
    await evbShell.markBundleHealthy();
}
