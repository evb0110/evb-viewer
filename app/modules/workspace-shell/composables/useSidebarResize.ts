import type { Ref } from 'vue';
import { clamp } from 'es-toolkit/math';
import { SIDEBAR } from '@app/constants/pdfLayout';
import { resolvePanelEffectiveMaxWidth, useResizablePanelWidth, type IResizablePanelBounds } from '@app/composables/useResizablePanelWidth';
import { BrowserLogger } from '@app/utils/browserLogger';

const SIDEBAR_BOUNDS: IResizablePanelBounds = {
    minWidth: SIDEBAR.MIN_WIDTH,
    maxWidth: SIDEBAR.MAX_WIDTH,
    minNeighborWidth: SIDEBAR.RESIZER_WIDTH + SIDEBAR.MIN_VIEWER_WIDTH,
};

const SIDEBAR_DOCK_MIN_WIDTH = SIDEBAR_BOUNDS.minWidth + SIDEBAR_BOUNDS.minNeighborWidth;

export function resolveSidebarEffectiveMaxWidth(containerWidth: number) {
    return resolvePanelEffectiveMaxWidth(containerWidth, SIDEBAR_BOUNDS);
}

export const useSidebarResize = (deps: {
    showSidebar: Ref<boolean>;
    initialWidth?: number | undefined;
    isCompactViewport?: Readonly<Ref<boolean>>;
}) => {
    const { showSidebar } = deps;

    // The requested width is the tab's preference; geometry only constrains how
    // wide the sidebar is presented, so a hidden or narrow pane never rewrites it.
    const sidebarWidth = ref(clamp(deps.initialWidth ?? SIDEBAR.DEFAULT_WIDTH, SIDEBAR.MIN_WIDTH, SIDEBAR.MAX_WIDTH));
    const {
        containerWidth,
        presentedWidth,
        effectiveMaxWidth,
        isDragging: isPointerResizingSidebar,
        startDrag,
        stopDrag: stopSidebarResize,
        releaseDrag: cleanupSidebarResizeListeners,
        resizeBy,
        setContainerWidth,
    } = useResizablePanelWidth({
        width: sidebarWidth,
        bounds: SIDEBAR_BOUNDS,
        edge: 'end',
        onDragResize: ({ previousWidth, nextWidth, deltaX, event }) => {
            BrowserLogger.diagnostic('pdf-nav', `[sidebar-resize] width ${Math.round(previousWidth)}->${Math.round(nextWidth)}`, {
                previousWidth: Math.round(previousWidth),
                nextWidth: Math.round(nextWidth),
                deltaX: Math.round(deltaX),
                pointerX: Math.round(event.clientX),
            });
        },
    });
    // The sidebar host reports the open/close slide it animates; while either
    // a pointer drag or that slide runs, the viewer beside the sidebar is
    // resizing continuously and must not commit a fit scale per frame.
    const isSlidingSidebar = ref(false);
    const isResizingSidebar = computed(() => isPointerResizingSidebar.value || isSlidingSidebar.value);
    const isSidebarOverlay = computed(() => containerWidth.value < SIDEBAR_DOCK_MIN_WIDTH || deps.isCompactViewport?.value === true);
    const sidebarContentWidth = computed(() =>
        deps.isCompactViewport?.value
            ? Math.min(Math.round(containerWidth.value * 0.85), 352)
            : isSidebarOverlay.value
              ? Math.min(sidebarWidth.value, containerWidth.value)
              : presentedWidth.value,
    );

    const sidebarWrapperStyle = computed(() => ({
        width: `${sidebarContentWidth.value + (isSidebarOverlay.value ? 0 : SIDEBAR.RESIZER_WIDTH)}px`,
        minWidth: '0',
    }));

    function setSidebarContainerWidth(width: number) {
        if (width > 0 && width < SIDEBAR_DOCK_MIN_WIDTH) {
            stopSidebarResize();
        }
        setContainerWidth(width);
    }

    function resizeSidebarBy(delta: number) {
        if (!isSidebarOverlay.value) {
            resizeBy(delta);
        }
    }

    function startSidebarResize(event: PointerEvent) {
        if (!showSidebar.value || isSidebarOverlay.value) {
            return;
        }
        startDrag(event);
        BrowserLogger.diagnostic('pdf-nav', '[sidebar-resize] start', {
            pointerX: Math.round(event.clientX),
            startWidth: Math.round(sidebarContentWidth.value),
        });
    }

    watch(isSidebarOverlay, (overlay) => {
        if (overlay) {
            stopSidebarResize();
        }
    });

    watch(showSidebar, (isOpen) => {
        BrowserLogger.diagnostic('pdf-nav', `[sidebar-state] open=${isOpen}`, {
            isOpen,
            sidebarWidth: Math.round(sidebarWidth.value),
            sidebarContentWidth: Math.round(sidebarContentWidth.value),
            isResizingSidebar: isResizingSidebar.value,
            isPointerResizingSidebar: isPointerResizingSidebar.value,
        });
        if (!isOpen) {
            stopSidebarResize();
        }
    });

    watch(sidebarWidth, (next, previous) => {
        if (Math.round(next) === Math.round(previous)) {
            return;
        }
        BrowserLogger.diagnostic('pdf-nav', `[sidebar-width-ref] ${Math.round(previous)}->${Math.round(next)}`, {
            previous: Math.round(previous),
            next: Math.round(next),
            open: showSidebar.value,
            isResizingSidebar: isResizingSidebar.value,
            isPointerResizingSidebar: isPointerResizingSidebar.value,
        });
    });

    return {
        sidebarWidth,
        sidebarContentWidth,
        sidebarWrapperStyle,
        isSidebarOverlay,
        isResizingSidebar,
        isPointerResizingSidebar,
        isSlidingSidebar,
        effectiveMaxWidth,
        setSidebarContainerWidth,
        startSidebarResize,
        resizeSidebarBy,
        cleanupSidebarResizeListeners,
    };
};
