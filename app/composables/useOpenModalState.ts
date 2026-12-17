import { computed, onScopeDispose, readonly, ref, watch } from 'vue';

const openModalCount = ref(0);

function syncDocumentModalAttribute() {
    if (typeof document !== 'undefined') {
        document.documentElement.toggleAttribute('data-modal-open', openModalCount.value > 0);
    }
}

export function useOpenModalState() {
    const hasOpenModal = computed(() => openModalCount.value > 0);

    function trackModalOpen(isOpen: () => boolean) {
        let counted = false;

        const acquire = () => {
            if (counted) {
                return;
            }
            counted = true;
            openModalCount.value += 1;
            syncDocumentModalAttribute();
        };

        const release = () => {
            if (!counted) {
                return;
            }
            counted = false;
            openModalCount.value = Math.max(0, openModalCount.value - 1);
            syncDocumentModalAttribute();
        };

        watch(
            isOpen,
            (nextOpen) => {
                if (nextOpen) {
                    acquire();
                } else {
                    release();
                }
            },
            { immediate: true, flush: 'sync' },
        );
        onScopeDispose(release);
    }

    return {
        hasOpenModal,
        openModalCount: readonly(openModalCount),
        trackModalOpen,
    };
}
