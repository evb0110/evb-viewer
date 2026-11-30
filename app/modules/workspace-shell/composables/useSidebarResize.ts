import type {Ref} from 'vue';
import {useEventListener} from '@vueuse/core';
import {clamp} from 'es-toolkit/math';
import {SIDEBAR} from '@app/constants/pdfLayout';
import {BrowserLogger} from '@app/utils/browserLogger';
import {createRafCoalescedCallback} from '@app/utils/createRafCoalescedCallback';

export function resolveSidebarEffectiveMaxWidth(containerWidth: number) {
    if (!Number.isFinite(containerWidth)) {
        return SIDEBAR.MAX_WIDTH;
    }

    return Math.max(SIDEBAR.MIN_WIDTH, Math.min(SIDEBAR.MAX_WIDTH, containerWidth - SIDEBAR.MIN_VIEWER_WIDTH));
}

export const useSidebarResize = (deps: {showSidebar: Ref<boolean>; initialWidth?: number | undefined}) => {
    const {showSidebar} = deps;

    const initialWidth = clamp(deps.initialWidth ?? SIDEBAR.DEFAULT_WIDTH, SIDEBAR.MIN_WIDTH, SIDEBAR.MAX_WIDTH);
    // The requested width is the tab's preference; geometry only constrains how
    // wide the sidebar is presented, so a hidden or narrow pane never rewrites it.
    const sidebarWidth = ref(initialWidth);
    const isPointerResizingSidebar = ref(false);
    // The sidebar host reports the open/close slide it animates; while either
    // a pointer drag or that slide runs, the viewer beside the sidebar is
    // resizing continuously and must not commit a fit scale per frame.
    const isSlidingSidebar = ref(false);
    const isResizingSidebar = computed(() => isPointerResizingSidebar.value || isSlidingSidebar.value);
    const containerWidth = ref(Number.POSITIVE_INFINITY);
    const effectiveMaxWidth = computed(() => resolveSidebarEffectiveMaxWidth(containerWidth.value));
    const sidebarContentWidth = computed(() => Math.min(sidebarWidth.value, effectiveMaxWidth.value));

    let resizeStartX = 0;
    let resizeStartWidth = 0;
    const sidebarWrapperStyle = computed(() => ({
        width: `${sidebarContentWidth.value + SIDEBAR.RESIZER_WIDTH}px`,
        minWidth: '0',
    }));

    let detachDragListeners: (() => void) | null = null;

    function cleanupSidebarResizeListeners() {
        sidebarResize.cancel();
        detachDragListeners?.();
        detachDragListeners = null;
    }

    function handleSidebarResize(event: PointerEvent) {
        if (!isPointerResizingSidebar.value) {
            return;
        }
        const deltaX = event.clientX - resizeStartX;
        const nextWidth = resizeStartWidth + deltaX;

        const clampedWidth = clamp(nextWidth, SIDEBAR.MIN_WIDTH, effectiveMaxWidth.value);
        // A drag that does not change the presented width (a press and release
        // on a sidebar a narrow pane holds below its preference) leaves the
        // preference alone.
        if (Math.round(clampedWidth) === Math.round(sidebarContentWidth.value)) {
            return;
        }
        BrowserLogger.diagnostic(
            'pdf-nav',
            `[sidebar-resize] width ${Math.round(sidebarContentWidth.value)}->${Math.round(clampedWidth)}`,
            {
                previousWidth: Math.round(sidebarContentWidth.value),
                nextWidth: Math.round(clampedWidth),
                deltaX: Math.round(deltaX),
                pointerX: Math.round(event.clientX),
            },
        );
        sidebarWidth.value = clampedWidth;
    }

    const sidebarResize = createRafCoalescedCallback(handleSidebarResize);

    function stopSidebarResize(event?: PointerEvent) {
        if (!isPointerResizingSidebar.value) {
            return;
        }

        if (event) {
            sidebarResize.flush(event);
        } else {
            sidebarResize.flushPending();
        }
        isPointerResizingSidebar.value = false;
        cleanupSidebarResizeListeners();
    }

    function startSidebarResize(event: PointerEvent) {
        if (!showSidebar.value) {
            return;
        }

        event.preventDefault();

        isPointerResizingSidebar.value = true;
        resizeStartX = event.clientX;
        resizeStartWidth = sidebarContentWidth.value;
        BrowserLogger.diagnostic('pdf-nav', '[sidebar-resize] start', {
            pointerX: Math.round(event.clientX),
            startWidth: Math.round(resizeStartWidth),
        });

        cleanupSidebarResizeListeners();
        attachDragListeners();
    }

    // Window-level pointer listeners exist only for the duration of a drag so idle
    // mouse movement does not schedule a frame callback for every pointermove.
    function attachDragListeners() {
        const target = typeof window !== 'undefined' ? window : undefined;
        const stops = [
            useEventListener(target, 'pointermove', sidebarResize.schedule),
            useEventListener(target, 'pointerup', stopSidebarResize),
            useEventListener(target, 'pointercancel', stopSidebarResize),
        ];
        detachDragListeners = () => {
            for (const stop of stops) {
                stop();
            }
        };
    }

    onScopeDispose(cleanupSidebarResizeListeners, true);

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

    // A keyboard step moves the presented width within the bounds a drag has.
    function resizeSidebarBy(delta: number) {
        const nextWidth = clamp(sidebarContentWidth.value + delta, SIDEBAR.MIN_WIDTH, effectiveMaxWidth.value);
        if (Math.round(nextWidth) !== Math.round(sidebarContentWidth.value)) {
            sidebarWidth.value = nextWidth;
        }
    }

    function setSidebarContainerWidth(width: number) {
        // Hidden tabs (`display: none`) report zero width; keep the last real
        // pane width so returning to the tab does not clamp and grow back.
        if (!Number.isFinite(width) || width <= 0) {
            return;
        }
        containerWidth.value = width;
    }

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
