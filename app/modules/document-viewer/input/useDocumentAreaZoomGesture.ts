import type { Ref } from 'vue';
import { tryOnScopeDispose, useEventListener } from '@vueuse/core';
import { clamp } from 'es-toolkit/math';
import {
    DOCUMENT_AREA_ZOOM_MIN_SIZE_PX,
    isDocumentAreaZoomModifier,
    readDocumentViewportClientBox,
} from '@app/modules/document-viewer/input/documentAreaZoom';
import {
    getRectHeight,
    getRectWidth,
    normalizeClientRect,
    type IClientRect,
    type ILocalRect,
} from '@app/modules/document-viewer/regionGeometry';

interface IUseDocumentAreaZoomGestureOptions {
    /** The positioned box the selection is drawn in. */
    root: Readonly<Ref<HTMLElement | null>>;
    viewport: Readonly<Ref<HTMLElement | null>>;
    /** Zooms the mounted renderer so the area fills its viewport; false when it could not. */
    zoomToArea: (area: IClientRect) => boolean;
    /** The drag is the reader moving the view, as a scroll is. */
    observeInteraction: () => void;
}

interface IAreaZoomDrag {
    pointerId: number;
    bounds: IClientRect;
    startX: number;
    startY: number;
    area: IClientRect;
}

/**
 * Zoom to an area, as a drag over the document: with the wheel-zoom modifier
 * held, or once after `arm()`. The drag owns the pointer from its press, so
 * the renderer starts no text selection, hand pan or annotation under it, and
 * the click that ends it reaches nothing.
 */
export const useDocumentAreaZoomGesture = (options: IUseDocumentAreaZoomGestureOptions) => {
    const armed = ref(false);
    const drag = shallowRef<IAreaZoomDrag | null>(null);
    const selectionRect = computed<ILocalRect | null>(() => {
        const current = drag.value;
        const root = options.root.value;
        if (!current || !root) {
            return null;
        }
        const origin = root.getBoundingClientRect();
        return {
            x: current.area.left - origin.left,
            y: current.area.top - origin.top,
            width: getRectWidth(current.area),
            height: getRectHeight(current.area),
        };
    });
    let releaseClickGuard: (() => void) | null = null;

    function endDrag() {
        const current = drag.value;
        drag.value = null;
        const root = options.root.value;
        if (current && root?.hasPointerCapture(current.pointerId)) {
            root.releasePointerCapture(current.pointerId);
        }
    }

    function cancel() {
        endDrag();
        armed.value = false;
    }

    function swallowNextClick() {
        releaseClickGuard?.();
        const swallow = (event: MouseEvent) => {
            event.preventDefault();
            event.stopPropagation();
            releaseClickGuard?.();
        };
        window.addEventListener('click', swallow, { capture: true });
        // The click follows its pointerup in the same task; a drag that ended
        // off the press target gets none, so the guard expires on its own.
        const timer = window.setTimeout(() => releaseClickGuard?.(), 0);
        releaseClickGuard = () => {
            window.removeEventListener('click', swallow, { capture: true });
            window.clearTimeout(timer);
            releaseClickGuard = null;
        };
    }

    function readArea(current: IAreaZoomDrag, event: PointerEvent) {
        const { bounds } = current;
        return normalizeClientRect(
            current.startX,
            current.startY,
            clamp(event.clientX, bounds.left, bounds.right),
            clamp(event.clientY, bounds.top, bounds.bottom),
        );
    }

    function handlePointerDown(event: PointerEvent) {
        // A finger drag is a pan unless the reader armed the area zoom first.
        const startsArea = armed.value || (event.pointerType !== 'touch' && isDocumentAreaZoomModifier(event));
        if (drag.value || event.button !== 0 || !startsArea) {
            return;
        }
        const viewport = options.viewport.value;
        const root = options.root.value;
        if (!viewport || !root) {
            return;
        }
        const bounds = readDocumentViewportClientBox(viewport);
        // A press on a scrollbar or outside the page area is not a drag over the document.
        if (event.clientX < bounds.left || event.clientX > bounds.right || event.clientY < bounds.top || event.clientY > bounds.bottom) {
            return;
        }
        event.preventDefault();
        event.stopPropagation();
        root.setPointerCapture(event.pointerId);
        drag.value = {
            pointerId: event.pointerId,
            bounds,
            startX: event.clientX,
            startY: event.clientY,
            area: normalizeClientRect(event.clientX, event.clientY, event.clientX, event.clientY),
        };
    }

    function handlePointerMove(event: PointerEvent) {
        const current = drag.value;
        if (current?.pointerId !== event.pointerId) {
            return;
        }
        event.preventDefault();
        drag.value = { ...current, area: readArea(current, event) };
    }

    function handlePointerUp(event: PointerEvent) {
        const current = drag.value;
        if (current?.pointerId !== event.pointerId) {
            return;
        }
        const area = readArea(current, event);
        const wasArmed = armed.value;
        cancel();
        const isArea = getRectWidth(area) >= DOCUMENT_AREA_ZOOM_MIN_SIZE_PX && getRectHeight(area) >= DOCUMENT_AREA_ZOOM_MIN_SIZE_PX;
        // A modifier click without a drag stays a click; an armed click only disarms.
        if (!isArea && !wasArmed) {
            return;
        }
        swallowNextClick();
        if (isArea) {
            options.observeInteraction();
            options.zoomToArea(area);
        }
    }

    useEventListener(options.root, 'pointerdown', handlePointerDown, { capture: true });
    useEventListener(options.root, 'pointermove', handlePointerMove);
    useEventListener(options.root, 'pointerup', handlePointerUp);
    useEventListener(options.root, 'pointercancel', cancel);
    useEventListener(options.root, 'lostpointercapture', () => {
        if (drag.value) {
            cancel();
        }
    });
    useEventListener(
        () => (armed.value || drag.value ? window : null),
        'keydown',
        (event: KeyboardEvent) => {
            if (event.key === 'Escape') {
                event.preventDefault();
                event.stopPropagation();
                cancel();
            }
        },
        { capture: true },
    );
    tryOnScopeDispose(() => {
        releaseClickGuard?.();
    });

    return {
        /** Waiting for its one drag: the next press over the document draws the area. */
        armed: readonly(armed),
        isDragging: computed(() => drag.value !== null),
        selectionRect,
        /** Arms one drag, or disarms a pending one. */
        toggle: () => {
            if (armed.value || drag.value) {
                cancel();
            } else {
                armed.value = true;
            }
        },
        cancel,
    };
};
