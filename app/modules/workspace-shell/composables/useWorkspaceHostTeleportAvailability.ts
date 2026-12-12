import { useTimeoutFn } from '@vueuse/core';

interface IWorkspaceHostTeleportAvailability {
    toolbarHostId: string;
    statusHostId: string;
}

export const useWorkspaceHostTeleportAvailability = (options: IWorkspaceHostTeleportAvailability) => {
    const canTeleportToolbar = ref(false);
    const canTeleportStatus = ref(false);
    let hostObserver: MutationObserver | null = null;

    function stopObservation() {
        hostObserver?.disconnect();
        hostObserver = null;
        stopObserverTimeout();
    }

    const { start: startObserverTimeout, stop: stopObserverTimeout } = useTimeoutFn(stopObservation, 5_000, { immediate: false });

    function refreshTeleportHosts() {
        if (typeof document === 'undefined') {
            return;
        }
        canTeleportToolbar.value = Boolean(document.getElementById(options.toolbarHostId));
        canTeleportStatus.value = Boolean(document.getElementById(options.statusHostId));
        if (canTeleportToolbar.value && canTeleportStatus.value) {
            stopObservation();
        }
    }

    onMounted(() => {
        refreshTeleportHosts();
        if (
            (!canTeleportToolbar.value || !canTeleportStatus.value) &&
            typeof MutationObserver !== 'undefined' &&
            typeof document !== 'undefined' &&
            document.documentElement
        ) {
            hostObserver = new MutationObserver(refreshTeleportHosts);
            hostObserver.observe(document.documentElement, {
                childList: true,
                subtree: true,
            });
            startObserverTimeout();
        }
        void nextTick(refreshTeleportHosts);
    });

    onScopeDispose(stopObservation);

    return {
        canTeleportStatus,
        canTeleportToolbar,
    };
};
