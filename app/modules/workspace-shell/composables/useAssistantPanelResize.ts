import { useStorage } from '@vueuse/core';
import { clamp } from 'es-toolkit/math';
import { useResizablePanelWidth, type IResizablePanelBounds } from '@app/composables/useResizablePanelWidth';
import { getLocalStorageForVueUse } from '@app/utils/localStorage';

const ASSISTANT_PANEL = {
    DEFAULT_WIDTH: 384,
    MIN_WIDTH: 320,
    MAX_WIDTH: 560,
} as const;

const ASSISTANT_PANEL_BOUNDS: IResizablePanelBounds = {
    minWidth: ASSISTANT_PANEL.MIN_WIDTH,
    maxWidth: ASSISTANT_PANEL.MAX_WIDTH,
    minNeighborWidth: 0,
};

const ASSISTANT_PANEL_WIDTH_STORAGE_KEY = 'evb-viewer:assistant:panel-width';

function normalizePanelWidth(value: unknown) {
    return typeof value === 'number' && Number.isFinite(value)
        ? Math.round(clamp(value, ASSISTANT_PANEL.MIN_WIDTH, ASSISTANT_PANEL.MAX_WIDTH))
        : ASSISTANT_PANEL.DEFAULT_WIDTH;
}

export const useAssistantPanelResize = () => {
    const persistedPanelWidth = useStorage(ASSISTANT_PANEL_WIDTH_STORAGE_KEY, ASSISTANT_PANEL.DEFAULT_WIDTH, getLocalStorageForVueUse());
    // Stored values come from an earlier version or another window, so they are
    // normalized once on load instead of trusted.
    const initialPanelWidth = normalizePanelWidth(persistedPanelWidth.value);
    if (persistedPanelWidth.value !== initialPanelWidth) {
        persistedPanelWidth.value = initialPanelWidth;
    }
    // The panel is docked to the right edge, so dragging its left-edge handle
    // toward the viewer must grow the panel.
    const { presentedWidth, isDragging, startDrag } = useResizablePanelWidth({
        width: persistedPanelWidth,
        bounds: ASSISTANT_PANEL_BOUNDS,
        edge: 'start',
    });

    return {
        panelWidth: presentedWidth,
        isResizingPanel: isDragging,
        startPanelResize: startDrag,
    };
};
