<template>
    <div
        :id="viewportId"
        :ref="setViewportElement"
        data-document-viewer-chassis-viewport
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
                    :deferred="deferOpeningSkeleton"
                />
            </section>
        </div>
        <slot />
    </div>
</template>

<script setup lang="ts">
import type {ComponentPublicInstance} from 'vue';
import DocumentPageSkeleton from '@app/components/document-viewer/DocumentPageSkeleton.vue';
import {useEventListener} from '@vueuse/core';
import {
    resolveDocumentPinchZoomDeltaPx,
    resolveDocumentWheelInteraction,
    type IDocumentWheelInteraction,
} from '@app/modules/document-viewer/input/documentWheelInteraction';
import type {IDocumentOpeningPageShell} from '@app/modules/document-viewer/runtime/documentOpeningPageFrame';
import type {TDocumentOpeningPageVisual} from '@app/modules/document-viewer/runtime/documentViewerRuntime';

const {
    deferOpeningSkeleton = true,
    openingPageShell,
    openingPageVisual,
    setOpeningPage,
    setViewport,
    viewportId = undefined,
} = defineProps<{
    deferOpeningSkeleton?: boolean | undefined;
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
    'touch-double-tap': [point: {clientX: number; clientY: number; timeStamp: number}];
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
 * A two-finger pinch zooms the document, not the page: the page forbids the
 * browser's own pinch zoom (touch-action in the app shell), and each move of
 * the pinch reaches the viewer as the zoom interaction a trackpad pinch makes,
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

let pinch: ITouchPinch | null = null;
let stopFollowingPinch: (() => void) | null = null;

/*
 * A browser the page cannot refuse (Android's "Force enable zoom") may still
 * magnify the page itself, and only its own pinch brings that back. While the
 * page is magnified at all, however slightly, the pinch is the browser's.
 */
function isPageMagnified() {
    return (window.visualViewport?.scale ?? 1) !== 1;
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
    pinch = null;
    stopFollowingPinch?.();
    stopFollowingPinch = null;
}

function moveTouchPinch(event: TouchEvent) {
    const viewport = viewportElement.value;
    const next = readTouchPinch(event);
    if (!viewport || !next || !pinch || isPageMagnified()) {
        endTouchPinch();
        return;
    }
    // Each finger's target receives the same move; act on it once.
    if (next.span === pinch.span && next.x === pinch.x && next.y === pinch.y) {
        return;
    }
    // A second finger added during a one-finger scroll arrives as moves the
    // browser already scrolls with and will not let us cancel; scrolling them
    // again would double the speed.
    if (event.cancelable) {
        event.preventDefault();
        viewport.scrollBy(pinch.x - next.x, pinch.y - next.y);
    }
    const deltaPx = resolveDocumentPinchZoomDeltaPx(pinch.span, next.span);
    pinch = next;
    emit('wheel', {
        deltaPx,
        intent: 'zoom',
        event: {
            cancelable: event.cancelable,
            clientX: next.x,
            clientY: next.y,
            defaultPrevented: event.defaultPrevented,
            deltaX: 0,
            deltaY: deltaPx,
            timeStamp: event.timeStamp,
            // The move was already canceled above wherever the browser allows it.
            preventDefault: () => {},
        },
    });
}

function startTouchPinch(event: TouchEvent) {
    const start = readTouchPinch(event);
    if (!start || isPageMagnified()) {
        return;
    }
    // Once the first finger has drifted into a scroll the browser no longer
    // lets a move be canceled, but it still lets the second finger's
    // touchstart be: canceling it is what stops the browser's own pinch.
    if (event.cancelable) {
        event.preventDefault();
    }
    endTouchPinch();
    pinch = start;
    const targets = new Set(Array.from(event.touches, (touch) => touch.target));
    const stops = [...targets].flatMap((target) => [
        useEventListener(target, 'touchmove', moveTouchPinch, {passive: false}),
        useEventListener(target, ['touchend', 'touchcancel'], (touchEvent: TouchEvent) => {
            if (touchEvent.touches.length < 2) {
                endTouchPinch();
            }
        }),
    ]);
    stopFollowingPinch = () => stops.forEach((stop) => stop());
}

const DOUBLE_TAP_MAX_DELAY_MS = 300;
const DOUBLE_TAP_MAX_DISTANCE_PX = 28;
const DOUBLE_TAP_MAX_DRIFT_PX = 12;

let lastCompletedTap: {clientX: number; clientY: number; timeStamp: number} | null = null;
let stopFollowingTap: (() => void) | null = null;

function endSingleTouch() {
    stopFollowingTap?.();
    stopFollowingTap = null;
}

function isInteractiveTouchTarget(target: EventTarget | null) {
    return (
        target instanceof Element &&
        target.closest(
            'a, button, input, textarea, select, [contenteditable="true"], .annotationLayer a, .pdf-annotation-editor-layer, .pdf-note-annotation',
        ) !== null
    );
}

function handleTouchStart(event: TouchEvent) {
    endSingleTouch();
    if (event.touches.length === 1) {
        const touch = event.touches.item(0);
        const viewport = viewportElement.value;
        if (!touch || !viewport || isPageMagnified() || isInteractiveTouchTarget(event.target)) {
            lastCompletedTap = null;
            return;
        }
        const startX = touch.clientX;
        const startY = touch.clientY;
        const startScrollLeft = viewport.scrollLeft;
        const startScrollTop = viewport.scrollTop;
        const stops = [
            useEventListener(
                viewport,
                'touchmove',
                (moveEvent: TouchEvent) => {
                    const current = moveEvent.touches.length === 1 ? moveEvent.touches.item(0) : null;
                    if (!current || Math.hypot(current.clientX - startX, current.clientY - startY) > DOUBLE_TAP_MAX_DRIFT_PX) {
                        endSingleTouch();
                        lastCompletedTap = null;
                    }
                },
                {passive: true},
            ),
            useEventListener(
                viewport,
                'touchend',
                (endEvent: TouchEvent) => {
                    endSingleTouch();
                    const ended =
                        endEvent.touches.length === 0 && endEvent.changedTouches.length === 1 ? endEvent.changedTouches.item(0) : null;
                    if (!ended || isPageMagnified()) {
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
                        Math.hypot(ended.clientX - lastCompletedTap.clientX, ended.clientY - lastCompletedTap.clientY) <=
                            DOUBLE_TAP_MAX_DISTANCE_PX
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
                    lastCompletedTap = {clientX: ended.clientX, clientY: ended.clientY, timeStamp: now};
                },
                {passive: false},
            ),
            useEventListener(viewport, 'touchcancel', () => {
                endSingleTouch();
                lastCompletedTap = null;
            }),
        ];
        stopFollowingTap = () => stops.forEach((stop) => stop());
        return;
    }
    lastCompletedTap = null;
    startTouchPinch(event);
}

useEventListener(viewportElement, 'touchstart', handleTouchStart, {passive: false});
onBeforeUnmount(() => {
    endSingleTouch();
    endTouchPinch();
});
</script>

<style scoped>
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
