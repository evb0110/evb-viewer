import { traceRendererStartup } from '@app/utils/traceRendererStartup';

interface IUseAppShellLifecycleOptions {
    cleanupEmptyPanes: () => void;
    ensureUpdatesInitialized: () => Promise<unknown>;
    cleanupDirectionalTabs: () => void;
    cleanupExternalFileDrop: () => void;
}

export const useAppShellLifecycle = (options: IUseAppShellLifecycleOptions) => {
    const { cleanupEmptyPanes, ensureUpdatesInitialized, cleanupDirectionalTabs, cleanupExternalFileDrop } = options;

    onMounted(() => {
        const start = performance.now();
        traceRendererStartup('index.vue onMounted start');

        cleanupEmptyPanes();
        void ensureUpdatesInitialized();

        traceRendererStartup('index.vue onMounted finished', { durationMs: Math.round(performance.now() - start) });
    });

    onUnmounted(() => {
        cleanupDirectionalTabs();
        cleanupExternalFileDrop();
    });
};
