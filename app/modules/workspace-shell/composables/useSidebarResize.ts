import type {Ref} from 'vue';
import {clamp} from 'es-toolkit/math';
import {SIDEBAR} from '@app/constants/pdfLayout';
import {resolvePanelEffectiveMaxWidth, useResizablePanelWidth, type IResizablePanelBounds} from '@app/composables/useResizablePanelWidth';
import {BrowserLogger} from '@app/utils/browserLogger';

const SIDEBAR_BOUNDS: IResizablePanelBounds = {
    minWidth: SIDEBAR.MIN_WIDTH,
    maxWidth: SIDEBAR.MAX_WIDTH,
    minNeighborWidth: SIDEBAR.MIN_VIEWER_WIDTH,
};

export function resolveSidebarEffectiveMaxWidth(containerWidth: number) {
    return resolvePanelEffectiveMaxWidth(containerWidth, SIDEBAR_BOUNDS);
}

export const useSidebarResize = (deps: {showSidebar: Ref<boolean>; initialWidth?: number | undefined}) => {
    const {showSidebar} = deps;

    // The requested width is the tab's preference; geometry only constrains how
    // wide the sidebar is presented, so a hidden or narrow pane never rewrites it.
    const sidebarWidth = ref(clamp(deps.initialWidth ?? SIDEBAR.DEFAULT_WIDTH, SIDEBAR.MIN_WIDTH, SIDEBAR.MAX_WIDTH));
    const {
        presentedWidth: sidebarContentWidth,
        effectiveMaxWidth,
        isDragging: isPointerResizingSidebar,
        startDrag,
        stopDrag: stopSidebarResize,
        releaseDrag: cleanupSidebarResizeListeners,
        resizeBy: resizeSidebarBy,
        setContainerWidth: setSidebarContainerWidth,
    } = useResizablePanelWidth({
        width: sidebarWidth,
        bounds: SIDEBAR_BOUNDS,
        edge: 'end',
        onDragResize: ({previousWidth, nextWidth, deltaX, event}) => {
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

    const sidebarWrapperStyle = computed(() => ({
        width: `${sidebarContentWidth.value + SIDEBAR.RESIZER_WIDTH}px`,
        minWidth: '0',
    }));

    function startSidebarResize(event: PointerEvent) {
        if (!showSidebar.value) {
            return;
        }
        startDrag(event);
        BrowserLogger.diagnostic('pdf-nav', '[sidebar-resize] start', {
            pointerX: Math.round(event.clientX),
            startWidth: Math.round(sidebarContentWidth.value),
        });
    }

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
