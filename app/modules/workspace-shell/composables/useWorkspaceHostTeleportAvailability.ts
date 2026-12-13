import { useTimeoutFn } from '@vueuse/core';

interface IWorkspaceHostTeleportAvailability {
    toolbarHostId: string;
    statusHostId: string;
    compact?: boolean;
}

export const useWorkspaceHostTeleportAvailability = (options: IWorkspaceHostTeleportAvailability) => {
    const canTeleportToolbar = ref(false);
    const canTeleportStatus = ref(false);
    const canTeleportCompact = ref(false);
    const allHostsAvailable = () => canTeleportToolbar.value && canTeleportStatus.value && (!options.compact || canTeleportCompact.value);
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
        canTeleportCompact.value = ['editor-global-search-host', 'compact-bottom-chips-host', 'compact-bottom-modebar-host'].every(
            (id) => document.getElementById(id) !== null,
        );
        if (allHostsAvailable()) {
            stopObservation();
        }
    }

    onMounted(() => {
        refreshTeleportHosts();
        if (
            !allHostsAvailable() &&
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
        canTeleportCompact,
        canTeleportToolbar,
    };
};
