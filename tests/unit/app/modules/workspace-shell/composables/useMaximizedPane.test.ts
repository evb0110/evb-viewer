import { describe, expect, it } from 'vitest';
import { ref } from 'vue';
import type { IEditorPaneState } from '@contracts/editorPanes';
import { parsePaneId } from '@contracts/editorPanes';
import { useMaximizedPane } from '@app/modules/workspace-shell/composables/useMaximizedPane';

function pane(id: string): IEditorPaneState {
    const paneId = parsePaneId(id);
    if (!paneId) {
        throw new Error(`invalid pane id ${id}`);
    }
    return {
        paneId,
        tabIds: [],
        activeTabId: null,
    };
}

describe('useMaximizedPane', () => {
    it('shows the active pane alone and every pane again on the second toggle', () => {
        const panes = ref([pane('pane-1'), pane('pane-2')]);
        const activePaneId = ref<string | null>('pane-2');
        const maximized = useMaximizedPane({ panes, activePaneId });

        expect(maximized.canMaximizePane.value).toBe(true);
        maximized.toggleMaximizedPane();
        expect(maximized.maximizedPaneId.value).toBe('pane-2');
        maximized.toggleMaximizedPane();
        expect(maximized.maximizedPaneId.value).toBeNull();
    });

    it('does nothing with a single pane', () => {
        const maximized = useMaximizedPane({ panes: ref([pane('pane-1')]), activePaneId: ref('pane-1') });

        expect(maximized.canMaximizePane.value).toBe(false);
        maximized.toggleMaximizedPane();
        expect(maximized.maximizedPaneId.value).toBeNull();
    });

    it('never hides the active pane: another active pane or a changed pane count restores the layout', () => {
        const panes = ref([pane('pane-1'), pane('pane-2')]);
        const activePaneId = ref<string | null>('pane-1');
        const maximized = useMaximizedPane({ panes, activePaneId });

        maximized.toggleMaximizedPane();
        activePaneId.value = 'pane-2';
        expect(maximized.maximizedPaneId.value).toBeNull();
        // Returning to the pane does not maximize it again.
        activePaneId.value = 'pane-1';
        expect(maximized.maximizedPaneId.value).toBeNull();

        maximized.toggleMaximizedPane();
        panes.value = [...panes.value, pane('pane-3')];
        expect(maximized.maximizedPaneId.value).toBeNull();
    });
});
