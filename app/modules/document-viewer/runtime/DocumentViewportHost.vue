<template>
    <div
        :id="viewportId"
        :ref="setViewportElement"
        data-document-viewer-chassis-viewport
        :class="{ 'document-viewer-chassis__viewport--pinch': !pageMagnified }"
        @scroll.passive="emit('scroll', $event)"
        @wheel="handleWheel"
        @mousedown="emit('mousedown', $event)"
        @mousemove="emit('mousemove', $event)"
        @mouseup="emit('mouseup', $event)"
        @mouseleave="emit('mouseleave')"
        @click="emit('click', $event)"
        @dblclick="emit('dblclick', $event)"
        @contextmenu="emit('contextmenu', $event)"
        @selectstart="emit('selectstart', $event)"
    >
        <div
            v-if="openingPageShell && openingPageVisual !== 'fresh'"
            class="document-viewer-chassis__opening-layer"
        >
            <section
                :id="openingPageShell.id"
                :ref="setOpeningPageElement"
                class="document-viewer-chassis__opening-page"
                :style="openingPageShell.style"
                :data-page-number="openingPageShell.pageNumber"
                :data-document-page-number="openingPageShell.pageNumber"
                :data-document-opening-shell-id="openingPageShell.id"
                :data-open-surface-generation="openingPageShell.generation"
                :data-open-surface-frame-owner="openingPageShell.ownerId"
                :data-page-source-visual="openingPageVisual"
                data-testid="document-page-source-page"
            >
                <DocumentPageSkeleton
                    :content-height="openingPageShell.height"
                    deferred
                    opening
                />
            </section>
        </div>
        <slot />
    </div>
</template>

<script setup lang="ts">
import type { ComponentPublicInstance } from 'vue';
import DocumentPageSkeleton from '@app/components/document-viewer/DocumentPageSkeleton.vue';
import { useEventListener } from '@vueuse/core';
import {
    resolveDocumentPinchZoomDeltaPx,
    resolveDocumentWheelInteraction,
    type IDocumentWheelInteraction,
} from '@app/modules/document-viewer/input/documentWheelInteraction';
import type { IDocumentOpeningPageShell } from '@app/modules/document-viewer/runtime/documentOpeningPageFrame';
import type { TDocumentOpeningPageVisual } from '@app/modules/document-viewer/runtime/documentViewerRuntime';

const {
    openingPageShell,
    openingPageVisual,
    setOpeningPage,
    setViewport,
    viewportId = undefined,
} = defineProps<{
    openingPageShell: IDocumentOpeningPageShell | null;
    openingPageVisual: TDocumentOpeningPageVisual;
    setOpeningPage: (element: HTMLElement | null) => void;
    setViewport: (element: HTMLElement | null) => void;
    viewportId?: string | undefined;
}>();

const emit = defineEmits<{
    scroll: [event: Event];
    wheel: [interaction: IDocumentWheelInteraction];
    mousedown: [event: MouseEvent];
    mousemove: [event: MouseEvent];
    mouseup: [event: MouseEvent];
    mouseleave: [];
    click: [event: MouseEvent];
    dblclick: [event: MouseEvent];
    contextmenu: [event: MouseEvent];
    selectstart: [event: Event];
    'touch-double-tap': [point: { clientX: number; clientY: number; timeStamp: number }];
}>();

const viewportElement = shallowRef<HTMLElement | null>(null);

function setViewportElement(element: Element | ComponentPublicInstance | null) {
    viewportElement.value = element instanceof HTMLElement ? element : null;
    setViewport(viewportElement.value);
}

function setOpeningPageElement(element: Element | ComponentPublicInstance | null) {
    setOpeningPage(element instanceof HTMLElement ? element : null);
}

function handleWheel(event: WheelEvent) {
    const viewport = viewportElement.value;
    if (!viewport) {
        return;
    }
    emit('wheel', resolveDocumentWheelInteraction(event, viewport));
}

/*
 * A two-finger pinch on an unmagnified document zooms the document. Each move
 * reaches the viewer as the zoom interaction a trackpad pinch makes,
 * anchored between the fingers. Moving both fingers scrolls the document.
 *
 * Zooming re-renders the page under the fingers, and touch events stay with
 * the element each finger first touched: once that element is replaced they
 * reach neither the viewport nor the window, only the element itself. The
 * pinch therefore listens on the fingers' own targets while it lasts. Only
 * touchstart blocks the browser, so ordinary scrolling keeps passive moves.
 */
interface ITouchPinch {
    span: number;
    x: number;
    y: number;
}

let pinch: { point: ITouchPinch; end: AbortController } | null = null;

/*
 * A browser can magnify the interface itself, and only its own pinch brings
 * that back. While the page is magnified at all, however slightly, the pinch
 * is the browser's.
 */
const browserViewport = typeof window === 'undefined' ? null : window.visualViewport;
const pageMagnified = shallowRef((browserViewport?.scale ?? 1) !== 1);
if (browserViewport) {
    useEventListener(browserViewport, 'resize', () => {
        pageMagnified.value = browserViewport.scale !== 1;
    });
}

function readTouchPinch(event: TouchEvent): ITouchPinch | null {
    const first = event.touches.item(0);
    const second = event.touches.item(1);
    if (event.touches.length !== 2 || !first || !second) {
        return null;
    }
    return {
        span: Math.hypot(second.clientX - first.clientX, second.clientY - first.clientY),
        x: (first.clientX + second.clientX) / 2,
        y: (first.clientY + second.clientY) / 2,
    };
}

function endTouchPinch() {
    const current = pinch;
    pinch = null;
    current?.end.abort();
}

function moveTouchPinch(event: TouchEvent) {
    const next = readTouchPinch(event);
    if (!viewportElement.value || !next || !pinch || pageMagnified.value) {
        endTouchPinch();
        return;
    }
    const previous = pinch.point;
    if (next.span === previous.span && next.x === previous.x && next.y === previous.y) {
        return;
    }
    if (event.cancelable) {
        event.preventDefault();
    }
    const deltaPx = resolveDocumentPinchZoomDeltaPx(previous.span, next.span);
    pinch.point = next;
    emit('wheel', {
        deltaPx,
        intent: 'zoom',
        pinch: {
            signal: pinch.end.signal,
            panBy: { x: previous.x - next.x, y: previous.y - next.y },
        },
        event: {
            cancelable: event.cancelable,
            clientX: next.x,
            clientY: next.y,
            defaultPrevented: event.defaultPrevented,
            deltaX: 0,
            deltaY: deltaPx,
            timeStamp: event.timeStamp,
            preventDefault: () => {},
        },
    });
}

function startTouchPinch(event: TouchEvent) {
    const start = readTouchPinch(event);
    if (!start || pageMagnified.value) {
        return;
    }
    if (event.cancelable) {
        event.preventDefault();
    }
    endTouchPinch();
    pinch = { point: start, end: new AbortController() };
    const { signal } = pinch.end;
    // Once a one-finger drag has started scrolling, touchmove is no longer
    // cancelable. Hand panning to the two-finger gesture until either lifts.
    const viewport = viewportElement.value;
    if (!event.cancelable && viewport) {
        const { overflowX, overflowY } = viewport.style;
        viewport.style.overflow = 'hidden';
        signal.addEventListener(
            'abort',
            () => {
                viewport.style.overflowX = overflowX;
                viewport.style.overflowY = overflowY;
            },
            { once: true },
        );
    }
    const targets = new Set(Array.from(event.touches, (touch) => touch.target));
    const onTouchMove: EventListener = (touchEvent) => moveTouchPinch(touchEvent as TouchEvent);
    const onTouchEndOrCancel: EventListener = (touchEvent) => {
        if ((touchEvent as TouchEvent).touches.length < 2) {
            endTouchPinch();
        }
    };
    for (const target of targets) {
        target.addEventListener('touchmove', onTouchMove, { passive: false, signal });
        target.addEventListener('touchend', onTouchEndOrCancel, { signal });
        target.addEventListener('touchcancel', onTouchEndOrCancel, { signal });
    }
}

const DOUBLE_TAP_MAX_DELAY_MS = 300;
const DOUBLE_TAP_MAX_DISTANCE_PX = 28;
const DOUBLE_TAP_MAX_DRIFT_PX = 12;

let lastCompletedTap: { clientX: number; clientY: number; timeStamp: number } | null = null;
let stopFollowingTap: (() => void) | null = null;

function endSingleTouch() {
    stopFollowingTap?.();
    stopFollowingTap = null;
}

function isInteractiveTouchTarget(target: EventTarget | null) {
    return (
        target instanceof Element &&
        target.closest(
            'a, button, input, textarea, select, [contenteditable="true"], .pdf-annotation-editor-layer, .pdf-note-annotation',
        ) !== null
    );
}

function handleTouchStart(event: TouchEvent) {
    endSingleTouch();
    if (event.touches.length === 1) {
        const touch = event.touches.item(0);
        const viewport = viewportElement.value;
        if (!touch || !viewport || pageMagnified.value || isInteractiveTouchTarget(event.target)) {
            lastCompletedTap = null;
            return;
        }
        const startX = touch.clientX;
        const startY = touch.clientY;
        const startScrollLeft = viewport.scrollLeft;
        const startScrollTop = viewport.scrollTop;
        const onTouchMove = (moveEvent: TouchEvent) => {
            const current = moveEvent.touches.length === 1 ? moveEvent.touches.item(0) : null;
            if (!current || Math.hypot(current.clientX - startX, current.clientY - startY) > DOUBLE_TAP_MAX_DRIFT_PX) {
                endSingleTouch();
                lastCompletedTap = null;
            }
        };
        const onTouchEnd = (endEvent: TouchEvent) => {
            endSingleTouch();
            const ended = endEvent.touches.length === 0 && endEvent.changedTouches.length === 1 ? endEvent.changedTouches.item(0) : null;
            if (!ended || pageMagnified.value) {
                return;
            }
            if (
                Math.abs(viewport.scrollLeft - startScrollLeft) > DOUBLE_TAP_MAX_DRIFT_PX ||
                Math.abs(viewport.scrollTop - startScrollTop) > DOUBLE_TAP_MAX_DRIFT_PX
            ) {
                lastCompletedTap = null;
                return;
            }
            const now = endEvent.timeStamp;
            if (
                lastCompletedTap &&
                now - lastCompletedTap.timeStamp <= DOUBLE_TAP_MAX_DELAY_MS &&
                Math.hypot(ended.clientX - lastCompletedTap.clientX, ended.clientY - lastCompletedTap.clientY) <= DOUBLE_TAP_MAX_DISTANCE_PX
            ) {
                lastCompletedTap = null;
                if (endEvent.cancelable) {
                    endEvent.preventDefault();
                }
                emit('touch-double-tap', {
                    clientX: ended.clientX,
                    clientY: ended.clientY,
                    timeStamp: now,
                });
                return;
            }
            lastCompletedTap = { clientX: ended.clientX, clientY: ended.clientY, timeStamp: now };
        };
        const onTouchCancel = () => {
            endSingleTouch();
            lastCompletedTap = null;
        };
        viewport.addEventListener('touchmove', onTouchMove, { passive: true });
        viewport.addEventListener('touchend', onTouchEnd, { passive: false });
        viewport.addEventListener('touchcancel', onTouchCancel);
        stopFollowingTap = () => {
            viewport.removeEventListener('touchmove', onTouchMove);
            viewport.removeEventListener('touchend', onTouchEnd);
            viewport.removeEventListener('touchcancel', onTouchCancel);
        };
        return;
    }
    lastCompletedTap = null;
    startTouchPinch(event);
}

useEventListener(viewportElement, 'touchstart', handleTouchStart, { passive: false });
onBeforeUnmount(() => {
    endSingleTouch();
    endTouchPinch();
});
</script>

<style scoped>
/* Establish pinch ownership before a first finger can start native scroll.
   When already magnified, the browser needs its own pinch to zoom back out. */
.document-viewer-chassis__viewport--pinch {
    touch-action: pan-x pan-y;
}

.document-viewer-chassis__opening-page {
    position: absolute;

    /* This is the sole visible owner until the joined canvas/viewport commit.
       Keep the mounted live page track underneath so it can render without
       occluding the shell before the atomic ready handoff. */
    z-index: var(--app-workspace-transition-overlay-z-index);
    overflow: hidden;
    pointer-events: none;
    background: var(--app-document-page-bg);
    border-radius: var(--app-document-page-radius);
    box-shadow: var(--app-document-page-shadow);
}

.document-viewer-chassis__opening-layer {
    position: sticky;
    top: 0;
    left: 0;
    z-index: var(--app-workspace-transition-overlay-z-index);
    width: 100%;
    height: 0;
    overflow: visible;
    pointer-events: none;
}
</style>
