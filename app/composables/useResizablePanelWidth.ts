import type {Ref} from 'vue';
import {useEventListener} from '@vueuse/core';
import {clamp} from 'es-toolkit/math';
import {createRafCoalescedCallback} from '@app/utils/createRafCoalescedCallback';

/**
 * The panel edge its sash sits on. An `end` sash (a panel docked at the start
 * of the window) widens the panel as it moves right; a `start` sash (a panel
 * docked at the end) widens it as it moves left.
 */
export type TResizablePanelEdge = 'start' | 'end';

export interface IResizablePanelBounds {
    minWidth: number;
    maxWidth: number;
    /** Width the content beside the panel keeps before the panel stops growing. */
    minNeighborWidth: number;
}

export interface IResizablePanelDragChange {
    previousWidth: number;
    nextWidth: number;
    deltaX: number;
    event: PointerEvent;
}

export function resolvePanelEffectiveMaxWidth(containerWidth: number, bounds: IResizablePanelBounds) {
    if (!Number.isFinite(containerWidth)) {
        return bounds.maxWidth;
    }

    return Math.max(bounds.minWidth, Math.min(bounds.maxWidth, containerWidth - bounds.minNeighborWidth));
}

/**
 * The width of a panel the user resizes with a sash, by pointer or keyboard.
 *
 * `width` is the user's preference and its owner decides where it lives. The
 * container only constrains how wide the panel is presented, so a narrow pane
 * or a hidden tab never rewrites the preference: a drag or key step writes it
 * only when it changes the presented width.
 */
export function useResizablePanelWidth(options: {
    width: Ref<number>;
    bounds: IResizablePanelBounds;
    edge: TResizablePanelEdge;
    onDragResize?: (change: IResizablePanelDragChange) => void;
}) {
    const {width, bounds, edge, onDragResize} = options;
    const containerWidth = ref(Number.POSITIVE_INFINITY);
    const effectiveMaxWidth = computed(() => resolvePanelEffectiveMaxWidth(containerWidth.value, bounds));
    const presentedWidth = computed(() => clamp(width.value, bounds.minWidth, effectiveMaxWidth.value));
    const isDragging = ref(false);
    const direction = edge === 'end' ? 1 : -1;
    let dragStartX = 0;
    let lastDragClientX = 0;
    let dragStartWidth = 0;

    function applyWidth(requestedWidth: number) {
        // Whole pixels: a sash centred on a half pixel must not persist one.
        const nextWidth = Math.round(clamp(requestedWidth, bounds.minWidth, effectiveMaxWidth.value));
        if (nextWidth === Math.round(presentedWidth.value)) {
            return false;
        }
        width.value = nextWidth;
        return true;
    }

    function handleDrag(event: PointerEvent) {
        if (!isDragging.value) {
            return;
        }
        lastDragClientX = event.clientX;
        const previousWidth = presentedWidth.value;
        const deltaX = event.clientX - dragStartX;
        if (applyWidth(dragStartWidth + direction * deltaX)) {
            onDragResize?.({
                previousWidth,
                nextWidth: presentedWidth.value,
                deltaX,
                event,
            });
        }
    }

    const drag = createRafCoalescedCallback(handleDrag);
    let detachDragListeners: (() => void) | null = null;
    let activePointerId: number | null = null;
    let capturedTarget: {element: HTMLElement; pointerId: number} | null = null;

    function releaseDrag() {
        drag.cancel();
        detachDragListeners?.();
        detachDragListeners = null;
        if (capturedTarget !== null) {
            try {
                if (capturedTarget.element.hasPointerCapture?.(capturedTarget.pointerId)) {
                    capturedTarget.element.releasePointerCapture(capturedTarget.pointerId);
                }
            } catch {
                // Ignore if the element detached or capture was already released.
            }
            capturedTarget = null;
        }
        activePointerId = null;
    }

    function stopDrag(event?: PointerEvent) {
        if (!isDragging.value) {
            return;
        }
        if (event !== undefined && activePointerId !== null && event.pointerId !== activePointerId) {
            return;
        }
        if (event) {
            drag.flush(event);
        } else {
            drag.flushPending();
        }
        isDragging.value = false;
        releaseDrag();
    }

    function handlePointerMove(event: PointerEvent) {
        if (activePointerId !== null && event.pointerId !== activePointerId) {
            return;
        }
        drag.schedule(event);
    }

    // Window-level pointer listeners exist only for the duration of a drag so
    // idle mouse movement does not schedule a frame callback per pointermove.
    function startDrag(event: PointerEvent) {
        if (isDragging.value) {
            return;
        }
        event.preventDefault();
        releaseDrag();
        isDragging.value = true;
        activePointerId = event.pointerId;
        dragStartX = event.clientX;
        lastDragClientX = event.clientX;
        dragStartWidth = presentedWidth.value;
        const captureEl = typeof HTMLElement !== 'undefined' && event.currentTarget instanceof HTMLElement ? event.currentTarget : null;
        if (captureEl !== null && typeof captureEl.setPointerCapture === 'function') {
            try {
                captureEl.setPointerCapture(event.pointerId);
                capturedTarget = {
                    element: captureEl,
                    pointerId: event.pointerId,
                };
            } catch {
                // Synthetic pointer events in tests or unsupported browsers may reject capture.
            }
        }
        const target = typeof window !== 'undefined' ? window : undefined;
        const stops = [
            useEventListener(target, 'pointermove', handlePointerMove),
            useEventListener(target, 'pointerup', stopDrag),
            useEventListener(target, 'pointercancel', stopDrag),
            ...(captureEl === null ? [] : [useEventListener(captureEl, 'lostpointercapture', stopDrag)]),
        ];
        detachDragListeners = () => {
            for (const stop of stops) {
                stop();
            }
        };
    }

    // A keyboard step moves the presented width within the bounds a drag has.
    function resizeBy(delta: number) {
        applyWidth(presentedWidth.value + delta);
    }

    function setContainerWidth(nextContainerWidth: number) {
        // Hidden tabs (`display: none`) report zero width; keep the last real
        // width so returning to the tab does not clamp and grow back.
        if (!Number.isFinite(nextContainerWidth) || nextContainerWidth <= 0) {
            return;
        }
        const constraintChanged = isDragging.value && resolvePanelEffectiveMaxWidth(nextContainerWidth, bounds) !== effectiveMaxWidth.value;
        if (constraintChanged) {
            drag.flushPending();
        }
        containerWidth.value = nextContainerWidth;
        if (constraintChanged) {
            dragStartWidth = presentedWidth.value;
            dragStartX = lastDragClientX;
        }
    }

    onScopeDispose(releaseDrag, true);

    return {
        presentedWidth,
        effectiveMaxWidth,
        isDragging,
        startDrag,
        stopDrag,
        releaseDrag,
        resizeBy,
        setContainerWidth,
    };
}
