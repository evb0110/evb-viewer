import type { Ref } from 'vue';
import type { IEditorPaneState } from '@contracts/editorPanes';

/**
 * One pane shown alone in the window while the others keep their place in the
 * layout, mounted but hidden. Only the active pane can be maximized, and the
 * window shows every pane again as soon as another pane becomes active or
 * the pane count changes, so the active pane is never hidden.
 */
export const useMaximizedPane = (options: {
    panes: Readonly<Ref<readonly IEditorPaneState[]>>;
    activePaneId: Readonly<Ref<string | null>>;
}) => {
    const maximizedPaneId = ref<string | null>(null);
    const canMaximizePane = computed(() => options.panes.value.length > 1 && options.activePaneId.value !== null);

    watch(
        [options.activePaneId, () => options.panes.value.length],
        ([activePaneId], [previousActivePaneId, previousPaneCount]) => {
            if (
                maximizedPaneId.value !== null &&
                (activePaneId !== previousActivePaneId || options.panes.value.length !== previousPaneCount)
            ) {
                maximizedPaneId.value = null;
            }
        },
        { flush: 'sync' },
    );

    function toggleMaximizedPane() {
        if (maximizedPaneId.value !== null) {
            maximizedPaneId.value = null;
            return;
        }
        if (canMaximizePane.value) {
            maximizedPaneId.value = options.activePaneId.value;
        }
    }

    function restorePanes() {
        maximizedPaneId.value = null;
    }

    return {
        maximizedPaneId: readonly(maximizedPaneId),
        canMaximizePane,
        toggleMaximizedPane,
        restorePanes,
    };
};
