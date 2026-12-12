import { startBrowserExtensionLaunch } from '@app/platform/browserExtensionLaunch';
import { BrowserLogger } from '@app/utils/browserLogger';
import { isBrowserExtensionPage } from '@app/utils/isBrowserExtensionPage';
import { loadBrowserPlatformApi, shouldPreferDesktopPlatform } from '@app/utils/platform';
import { scheduleIdleWork } from '@app/utils/scheduleIdleWork';

// The hosted build loads its platform implementation once, before any page
// mounts, so every caller reads one plain object.
export default defineNuxtPlugin({
    name: 'browser-platform',
    parallel: false,
    async setup() {
        const routePath = useRoute().path;
        if (!shouldPreferDesktopPlatform(routePath)) {
            // Overlap the extension's HTTP document fetch with loading the
            // browser platform shell and mounting the workspace.
            const extensionLaunch = routePath === '/' ? startBrowserExtensionLaunch() : undefined;
            try {
                await loadBrowserPlatformApi();
            } catch (error) {
                extensionLaunch?.abort();
                throw error;
            }
            if (import.meta.client) {
                scheduleIdleWork(
                    () =>
                        import('@app/platform/browserPlatformApi')
                            .then((platform) => platform.warmBrowserPdfOpenEngines())
                            .catch((error: unknown) =>
                                BrowserLogger.warn('browser-platform', 'The PDF engines could not be prefetched', error),
                            ),
                    { timeoutMs: 2_000 },
                );
            }
            if (extensionLaunch && isBrowserExtensionPage()) {
                void import('@app/platform/browserPlatformApi')
                    .then((platform) => platform.openBrowserExtensionLaunchDocument(extensionLaunch))
                    .catch((error: unknown) => {
                        extensionLaunch.fail(error);
                        BrowserLogger.warn('browser-platform', 'The extension could not open its document', error);
                    });
            }
        }
    },
});
