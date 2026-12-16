import { startBrowserExtensionLaunch } from '@app/platform/browserExtensionLaunch';
import { browserPlatformApi, openBrowserExtensionLaunchDocument, warmBrowserPdfOpenEngines } from '@app/platform/browserPlatformApi';
import { BrowserLogger } from '@app/utils/browserLogger';
import { isBrowserExtensionPage } from '@app/utils/isBrowserExtensionPage';
import {
    isInstalledAndroidApp,
    loadBrowserPlatformApi,
    notifyBrowserWorkspaceMounted,
    setBrowserPlatformApi,
    shouldPreferDesktopPlatform,
} from '@app/utils/platform';
import { scheduleIdleWork } from '@app/utils/scheduleIdleWork';

// The hosted build binds its platform implementation once, before any page
// mounts, so every caller reads one plain object without a post-entry chunk hop.
export default defineNuxtPlugin({
    name: 'browser-platform',
    parallel: false,
    async setup(nuxtApp) {
        const routePath = useRoute().path;
        if (!shouldPreferDesktopPlatform(routePath)) {
            // Overlap the extension's HTTP document fetch with loading the
            // browser platform shell and mounting the workspace.
            const extensionLaunch = routePath === '/' ? startBrowserExtensionLaunch() : undefined;
            try {
                if (isInstalledAndroidApp()) {
                    await loadBrowserPlatformApi();
                } else {
                    setBrowserPlatformApi(browserPlatformApi);
                }
            } catch (error) {
                extensionLaunch?.abort();
                throw error;
            }
            if (import.meta.client) {
                nuxtApp.hook('app:mounted', () => {
                    void notifyBrowserWorkspaceMounted().catch((error: unknown) =>
                        BrowserLogger.warn('browser-platform', 'Bundle health check failed', error),
                    );
                });
                scheduleIdleWork(
                    () =>
                        warmBrowserPdfOpenEngines().catch((error: unknown) =>
                            BrowserLogger.warn('browser-platform', 'The PDF engines could not be prefetched', error),
                        ),
                    { timeoutMs: 2_000 },
                );
            }
            if (extensionLaunch && isBrowserExtensionPage()) {
                void openBrowserExtensionLaunchDocument(extensionLaunch).catch((error: unknown) => {
                    extensionLaunch.fail(error);
                    BrowserLogger.warn('browser-platform', 'The extension could not open its document', error);
                });
            }
        }
    },
});
