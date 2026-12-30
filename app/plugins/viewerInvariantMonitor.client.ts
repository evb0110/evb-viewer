import { isAutomationSession } from '@app/utils/isAutomationSession';

// The monitor is a development aid that automation sessions also load, so
// browser E2E checks viewer invariants in the production renderer. Ordinary
// packaged sessions never fetch its chunk.
export default defineNuxtPlugin(async (nuxtApp) => {
    if (!import.meta.dev && !isAutomationSession()) {
        return;
    }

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

    const { installViewerInvariantMonitor } = await import('@app/modules/viewer-invariants/public');
    if (disposed) {
        return;
    }
    monitor = installViewerInvariantMonitor();
});
