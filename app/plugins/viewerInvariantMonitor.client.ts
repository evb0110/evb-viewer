import { isLocaleMessageSource } from '@i18n-core';
import { resolveRendererAppVersion } from '@app/utils/appVersion';
import { createPluginTranslate, readNuxtI18nLocale } from '@app/utils/createPluginTranslate';
import { isAutomationSession } from '@app/utils/isAutomationSession';

// The monitor is a development aid that automation sessions also load, so
// Electron E2E checks viewer invariants in the production renderer. Ordinary
// packaged sessions never fetch its chunk.
export default defineNuxtPlugin(async (nuxtApp) => {
    if (!import.meta.dev && !isAutomationSession()) {
        return;
    }

    const toast = useToast();
    const t = createPluginTranslate(
        (locale) => {
            const composer: unknown = nuxtApp.$i18n;
            return isLocaleMessageSource(composer) ? composer.getLocaleMessage(locale) : {};
        },
        () => readNuxtI18nLocale(nuxtApp.$i18n),
    );

    let disposed = false;
    let monitor: { dispose: () => void } | null = null;
    function cleanup() {
        if (disposed) {
            return;
        }
        disposed = true;
        monitor?.dispose();
        monitor = null;
    }

    nuxtApp.vueApp.onUnmount(cleanup);
    if (import.meta.hot) {
        import.meta.hot.dispose(cleanup);
    }

    const appVersion = resolveRendererAppVersion();
    const { installViewerInvariantMonitor } = await import('@app/modules/viewer-invariants/public');
    if (disposed) {
        return;
    }
    monitor = installViewerInvariantMonitor({
        appVersion,
        announceBugReport: (result) => {
            toast.add({
                color: result.written ? 'success' : 'warning',
                ...(result.written ? { description: result.directoryName } : {}),
                icon: 'i-ph-bug',
                title: result.written ? t('viewerInvariants.bugReportSaved') : t('viewerInvariants.bugReportUnavailable'),
            });
        },
    });
});
