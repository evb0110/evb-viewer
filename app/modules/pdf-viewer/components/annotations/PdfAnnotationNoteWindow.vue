<template>
    <div
        ref="noteWindowRef"
        class="note-window"
        :class="{
            'is-pane-sized': isPaneSizedPresentation,
            'is-page-offscreen': isPageOffscreen,
        }"
        :style="windowStyle"
        role="region"
        :aria-label="title"
        :data-annotation-id="annotationId"
        :data-page-number="pageNumber"
        :data-user-placement="userPlacementSequence"
        @pointerdown="focusNote"
        @focusin="focusNote"
    >
        <header
            class="note-window__title"
            @pointerdown="startDrag"
        >
            <div class="note-window__title-main">
                <AppTooltip
                    :text="title"
                    usefulness="overflow"
                >
                    <strong class="note-window__summary">{{ title }}</strong>
                </AppTooltip>
                <AppTooltip
                    :text="authorText"
                    usefulness="overflow"
                >
                    <span class="note-window__meta">{{ authorText }}</span>
                </AppTooltip>
            </div>
            <div class="note-window__title-side">
                <div class="note-window__actions">
                    <button
                        type="button"
                        class="note-window__delete"
                        :aria-label="t('noteWindow.deleteNote')"
                        @click.stop="deleteNote"
                        @dblclick.stop.prevent
                    >
                        <AppIcon
                            name="i-ph-trash"
                            class="note-window__action-icon"
                        />
                    </button>
                    <button
                        type="button"
                        class="note-window__close"
                        :aria-label="t('noteWindow.minimizeNote')"
                        @click="minimizeNote"
                    >
                        <AppIcon
                            name="i-ph-minus"
                            class="note-window__action-icon"
                        />
                    </button>
                </div>
                <span class="note-window__date">{{ timestampText }}</span>
            </div>
        </header>

        <textarea
            ref="noteInputRef"
            class="note-window__textarea app-scrollbar app-scroll-region--balanced"
            :value="text"
            :maxlength="PDF_NATIVE_MUTATION_LIMITS.noteTextLength"
            rows="8"
            :aria-label="t('noteWindow.writeNote')"
            :placeholder="t('noteWindow.writeNote')"
            @keydown.esc.stop.prevent="minimizeNote"
            @input="updateText"
        ></textarea>

        <p
            v-if="saving"
            class="note-window__status"
            role="status"
            aria-live="polite"
            >{{ t('noteWindow.saving') }}</p
        >
    </div>
</template>

<script setup lang="ts">
import type { TPageNumber } from '@contracts/pageNumbers';
import type { CSSProperties } from 'vue';

import { useEventListener, useResizeObserver } from '@vueuse/core';
import type { IAnnotationMarkerRect } from '@app/types/annotations';
import type { IAnnotationNotePosition } from '@app/types/annotationNoteWindow';
import { NOTE_WINDOW } from '@app/constants/pdfLayout';
import {
    type IAnnotationNoteWindowBounds,
    clampAnnotationNoteWindowPosition,
    clampAnnotationNoteWindowSize,
    captureAnnotationNoteWindowPageAnchor,
    isAnnotationNoteWindowPageVisible,
    resolveAnnotationNoteWindowClipPath,
    resolveAnnotationNoteWindowPagePosition,
    type IAnnotationNoteWindowPageAnchor,
} from '@app/modules/pdf-viewer/engine/annotationNoteWindowBounds';
import { createRafCoalescedCallback } from '@app/utils/createRafCoalescedCallback';
import { PDF_NATIVE_MUTATION_LIMITS } from '@contracts/nativePdfMutations';

interface IProps {
    annotationId: string;
    pageNumber: TPageNumber;
    author: string | null;
    color?: string | null;
    createdAt: number | null;
    modifiedAt: number | null;
    text: string;
    saving?: boolean;
    position?: IAnnotationNotePosition | null;
    zIndex?: number;
    paneBounds?: IAnnotationNoteWindowBounds | null;
    pageRect?: IAnnotationNoteWindowBounds | null;
    markerRect?: IAnnotationMarkerRect | null;
}

const {
    annotationId,
    pageNumber,
    author,
    color = null,
    createdAt,
    modifiedAt,
    text,
    saving = false,
    position = null,
    zIndex = NOTE_WINDOW.DEFAULT_Z_INDEX,
    paneBounds = null,
    pageRect = null,
    markerRect = null,
} = defineProps<IProps>();

const emit = defineEmits<{
    'update:text': [value: string];
    'update:position': [value: IAnnotationNotePosition];
    'position-applied': [];
    minimize: [focusDocument: Document | null];
    delete: [];
    focus: [];
}>();

const { t, locale } = useTypedI18n();

const NOTE_WINDOW_INITIAL_OFFSET_X = 14;
const NOTE_WINDOW_INITIAL_OFFSET_Y = 72;

const noteInputRef = useTemplateRef<HTMLTextAreaElement>('noteInputRef');
const noteWindowRef = useTemplateRef<HTMLElement>('noteWindowRef');
const offsetX = ref(NOTE_WINDOW_INITIAL_OFFSET_X);
const offsetY = ref(NOTE_WINDOW_INITIAL_OFFSET_Y);
// The displayed size, which a short or narrow pane clamps. The size the reader
// asked for is kept apart and is what the window reports, so a pane that
// shrinks for a moment gives the note its size back when it grows again.
const width = ref(NOTE_WINDOW.DEFAULT_WIDTH);
const height = ref(NOTE_WINDOW.DEFAULT_HEIGHT);
const requestedSize = {
    width: NOTE_WINDOW.DEFAULT_WIDTH,
    height: NOTE_WINDOW.DEFAULT_HEIGHT,
};
let dragStartX = 0;
let dragStartY = 0;
let frameStartX = 0;
let frameStartY = 0;
let isDragging = false;
let activeDragPointerId: number | null = null;
// Published on the element because a drag deliberately suspends page
// following, so a window the reader is moving breaks the anchor delta on
// purpose. An observer that compares two moments needs to tell that apart from
// a window that failed to follow its page; the counter changes for as long as
// the reader is placing the window.
const userPlacementSequence = ref(0);
let initialFocusRepairFrame: number | null = null;
let unmounted = false;
const dragWindowTarget = shallowRef<Window | undefined>();
const clipPath = ref<string | undefined>();
const isPageOffscreen = ref(false);
let pageAnchor: IAnnotationNoteWindowPageAnchor | null = null;

function focusNote() {
    emit('focus');
}

function deleteNote() {
    emit('delete');
}

function minimizeNote() {
    const root = noteWindowRef.value;
    const focusDocument = root?.contains(root.ownerDocument.activeElement) ? root.ownerDocument : null;
    emit('minimize', focusDocument);
}

function updateText(event: Event) {
    emit('update:text', (event.target as HTMLTextAreaElement).value);
}

// Dates read in the app's selected language, and follow a language switch.
const timeFormatter = computed(
    () =>
        new Intl.DateTimeFormat(locale.value, {
            dateStyle: 'medium',
            timeStyle: 'short',
        }),
);

const title = computed(() => t('noteWindow.popUpNote', { page: pageNumber }));
const authorText = computed(() => {
    const commentAuthor = author?.trim();
    if (commentAuthor) {
        return commentAuthor;
    }
    return t('noteWindow.unknownAuthor');
});
const timestampText = computed(() => {
    const timestamp = modifiedAt ?? createdAt;
    if (!timestamp) {
        return t('noteWindow.noDate');
    }
    return timeFormatter.value.format(new Date(timestamp));
});

const windowStyle = computed<CSSProperties>(() => ({
    ...(color ? { '--annotation-note-color': color } : {}),
    left: `${offsetX.value}px`,
    top: `${offsetY.value}px`,
    width: `${width.value}px`,
    height: `${height.value}px`,
    minWidth: `${Math.min(NOTE_WINDOW.MIN_WIDTH, width.value)}px`,
    minHeight: `${Math.min(NOTE_WINDOW.MIN_HEIGHT, height.value)}px`,
    zIndex: String(zIndex),
    clipPath: clipPath.value,
}));
const isPaneSizedPresentation = computed(() => width.value < NOTE_WINDOW.MIN_WIDTH || height.value < NOTE_WINDOW.MIN_HEIGHT);

async function focusTextInput() {
    await nextTick();
    if (unmounted) {
        return;
    }
    const input = noteInputRef.value;
    if (!input) {
        return;
    }
    input.focus({ preventScroll: true });
    const end = input.value.length;
    input.setSelectionRange(end, end);
}

function clearInitialFocusRepair() {
    if (initialFocusRepairFrame !== null && typeof window !== 'undefined') {
        window.cancelAnimationFrame(initialFocusRepairFrame);
    }
    initialFocusRepairFrame = null;
}

function scheduleInitialFocusRepair() {
    if (typeof window === 'undefined') {
        return;
    }
    clearInitialFocusRepair();
    initialFocusRepairFrame = window.requestAnimationFrame(() => {
        initialFocusRepairFrame = null;
        const activeElement = document.activeElement instanceof HTMLElement ? document.activeElement : null;
        // A single post-mount repair covers focus dropped to the document
        // body while the viewer replaces the annotation layer. Any explicit Tab/click target wins.
        if (!activeElement || activeElement === document.body) {
            void focusTextInput();
        }
    });
}

// Position is the overlay's UI-only projection. Its parent writer is the
// update emitted below, so a prop sync after the first capture must retain the
// page anchor instead of treating feedback as a new placement.
function syncPosition(position: IAnnotationNotePosition | null) {
    const previous = getCurrentPosition();
    requestedSize.width = position?.width ?? requestedSize.width;
    requestedSize.height = position?.height ?? requestedSize.height;
    const nextSize = applyRequestedSize();

    placeClamped(position?.x ?? offsetX.value, position?.y ?? offsetY.value, nextSize.width, nextSize.height, pageAnchor === null);
    return positionChanged(previous);
}

function applyRequestedSize() {
    const nextSize = clampSize(requestedSize.width, requestedSize.height);
    width.value = nextSize.width;
    height.value = nextSize.height;
    return nextSize;
}

function emitPositionUpdate() {
    emit('update:position', {
        x: offsetX.value,
        y: offsetY.value,
        width: requestedSize.width,
        height: requestedSize.height,
    });
}

function getCurrentPosition(): IAnnotationNotePosition {
    return {
        x: offsetX.value,
        y: offsetY.value,
        width: width.value,
        height: height.value,
    };
}

function positionChanged(previous: IAnnotationNotePosition) {
    return (
        previous.x !== offsetX.value || previous.y !== offsetY.value || previous.width !== width.value || previous.height !== height.value
    );
}

function clampSize(nextWidth: number, nextHeight: number) {
    return clampAnnotationNoteWindowSize(nextWidth, nextHeight, paneBounds);
}

function clampPosition(x: number, y: number, nextWidth: number, nextHeight: number) {
    return clampAnnotationNoteWindowPosition(x, y, nextWidth, nextHeight, paneBounds);
}

function refreshClipPath() {
    const rootRect = paneBounds;
    clipPath.value =
        rootRect && rootRect.width > 0 && rootRect.height > 0
            ? resolveAnnotationNoteWindowClipPath(offsetX.value, offsetY.value, width.value, height.value, rootRect)
            : undefined;
}

// Every user-driven placement lands inside the viewer and becomes the spot the
// window keeps on its page.
function placeClamped(x: number, y: number, nextWidth: number, nextHeight: number, captureAnchor = true) {
    const clamped = clampPosition(x, y, nextWidth, nextHeight);
    offsetX.value = clamped.x;
    offsetY.value = clamped.y;
    if (captureAnchor) {
        isPageOffscreen.value = false;
        if (pageRect) {
            pageAnchor = captureAnnotationNoteWindowPageAnchor(clamped.x, clamped.y, pageRect, markerRect);
        } else if (!pageAnchor) {
            isPageOffscreen.value = true;
        }
    }
    refreshClipPath();
    if (!isDragging) {
        followPage();
    }
}

// Scroll and zoom move the page, and the window follows its normalized page
// anchor. A visible page keeps the whole note inside the pane; an offscreen
// page hides the note without discarding its open state or anchor.
function followPage() {
    if (isDragging) {
        return;
    }
    const bounds = paneBounds;
    if (!pageRect || !bounds) {
        isPageOffscreen.value = true;
        clipPath.value = undefined;
        return;
    }

    pageAnchor ??= captureAnnotationNoteWindowPageAnchor(offsetX.value, offsetY.value, pageRect, markerRect);
    if (!isAnnotationNoteWindowPageVisible(pageRect, bounds)) {
        isPageOffscreen.value = true;
        clipPath.value = undefined;
        return;
    }

    const next = resolveAnnotationNoteWindowPagePosition(pageAnchor, pageRect, markerRect);
    const clamped = clampPosition(next.x, next.y, width.value, height.value);
    isPageOffscreen.value = false;
    offsetX.value = clamped.x;
    offsetY.value = clamped.y;
    clipPath.value = undefined;
}

function handlePointerMove(event: PointerEvent) {
    if (!isDragging || (activeDragPointerId !== null && event.pointerId !== activeDragPointerId)) {
        return;
    }

    const nextX = frameStartX + (event.clientX - dragStartX);
    const nextY = frameStartY + (event.clientY - dragStartY);
    userPlacementSequence.value += 1;
    placeClamped(nextX, nextY, width.value, height.value);
    emitPositionUpdate();
}

const noteDragMove = createRafCoalescedCallback(handlePointerMove);

function stopDrag(event?: PointerEvent) {
    if (!isDragging) {
        return;
    }
    if (event && activeDragPointerId !== null && event.pointerId !== activeDragPointerId) {
        return;
    }

    if (event) {
        noteDragMove.flush(event);
    } else {
        noteDragMove.flushPending();
    }
    isDragging = false;
    activeDragPointerId = null;
    dragWindowTarget.value = undefined;
    followPage();
    emitPositionUpdate();
}

function startDrag(event: PointerEvent) {
    if (event.button !== 0 || (event.pointerType === 'touch' && !event.isPrimary)) {
        return;
    }
    if (event.target instanceof Element && event.target.closest('button')) {
        return;
    }
    event.preventDefault();
    emit('focus');
    userPlacementSequence.value += 1;
    isDragging = true;
    activeDragPointerId = event.pointerId;
    dragStartX = event.clientX;
    dragStartY = event.clientY;
    frameStartX = offsetX.value;
    frameStartY = offsetY.value;

    if (typeof window === 'undefined') {
        return;
    }
    dragWindowTarget.value = window;
}

function handleViewportResize() {
    const previous = getCurrentPosition();
    const clampedSize = applyRequestedSize();
    if (pageAnchor) {
        followPage();
    } else {
        placeClamped(offsetX.value, offsetY.value, clampedSize.width, clampedSize.height);
    }
    if (positionChanged(previous)) {
        emitPositionUpdate();
    }
}

function measureObservedWindowSize(entry: ResizeObserverEntry) {
    const target = entry.target instanceof HTMLElement ? entry.target : null;
    if (!target) {
        return {
            width: entry.contentRect.width,
            height: entry.contentRect.height,
        };
    }
    // Use border-box dimensions so we don't progressively shrink by border/padding
    // when syncing browser resize handles back into reactive state.
    return {
        width: target.offsetWidth,
        height: target.offsetHeight,
    };
}

// A release outside the window never reaches pointerup, and a window that loses
// focus mid-drag may never see one: either ends the drag where it last was.
useEventListener(dragWindowTarget, 'pointermove', (event: PointerEvent) => {
    if (activeDragPointerId !== null && event.pointerId !== activeDragPointerId) {
        return;
    }
    if (event.pointerType === 'mouse' && (event.buttons & 1) === 0) {
        stopDrag();
    } else {
        noteDragMove.schedule(event);
    }
});
useEventListener(dragWindowTarget, 'pointerup', stopDrag);
useEventListener(dragWindowTarget, 'pointercancel', stopDrag);
useEventListener(dragWindowTarget, 'blur', () => stopDrag());

useResizeObserver(
    noteWindowRef,
    (entries) => {
        const entry = entries[0];
        if (!entry || isDragging) {
            return;
        }
        const measuredSize = measureObservedWindowSize(entry);
        const nextSize = clampSize(measuredSize.width, measuredSize.height);
        if (nextSize.width === width.value && nextSize.height === height.value) {
            return;
        }
        // Only the reader's resize handle draws the window at a size other
        // than the displayed one; that is the size they now ask for. Update
        // each axis independently so resizing one does not save the other's
        // temporary pane clamp.
        const previous = getCurrentPosition();
        if (nextSize.width !== width.value) {
            requestedSize.width = nextSize.width;
        }
        if (nextSize.height !== height.value) {
            requestedSize.height = nextSize.height;
        }
        width.value = nextSize.width;
        height.value = nextSize.height;
        if (pageAnchor) {
            followPage();
        } else {
            placeClamped(offsetX.value, offsetY.value, nextSize.width, nextSize.height);
        }
        if (positionChanged(previous)) {
            emitPositionUpdate();
        }
    },
    { box: 'border-box' },
);

// The overlay measures connectors from the rendered window. After the mount
// tick the window is attached with its synced geometry and its textarea takes
// focus; later geometry (page following, clamping, drag, resize) is reported
// once it is in the DOM.
onMounted(async () => {
    if (syncPosition(position)) {
        emitPositionUpdate();
    }
    scheduleInitialFocusRepair();
    await focusTextInput();
    if (unmounted) {
        return;
    }
    emit('position-applied');
});
watch(getCurrentPosition, () => emit('position-applied'), { flush: 'post' });

onBeforeUnmount(() => {
    unmounted = true;
    clearInitialFocusRepair();
    stopDrag();
});

watch(
    () => position,
    (nextPosition) => {
        if (isDragging) {
            return;
        }
        if (syncPosition(nextPosition)) {
            emitPositionUpdate();
        }
    },
);

watch(
    () => annotationId,
    () => {
        pageAnchor = null;
        if (syncPosition(position)) {
            emitPositionUpdate();
        }
        void focusTextInput();
        scheduleInitialFocusRepair();
    },
);

watch(
    [() => paneBounds, () => pageRect, () => markerRect?.left, () => markerRect?.top, () => markerRect?.width, () => markerRect?.height],
    ([bounds], [previousBounds]) => {
        if (bounds?.width !== previousBounds?.width || bounds?.height !== previousBounds?.height) {
            handleViewportResize();
        } else {
            followPage();
        }
    },
);
</script>

<style scoped>
.note-window {
    --app-pdf-note-title-padding: var(--app-space-xl) var(--app-space-3xl) var(--app-space-md);
    --app-pdf-note-title-main-gap: 0.12rem;
    --app-pdf-note-summary-font-size: 0.98rem;
    --app-pdf-note-meta-font-size: 0.88rem;
    --app-pdf-note-title-side-gap: 0.18rem;
    --app-pdf-note-actions-gap: 0.28rem;
    --app-pdf-note-date-font-size: 0.86rem;
    --app-pdf-note-action-size: 1.45rem;
    --app-pdf-note-textarea-font-size: 1.02rem;
    --app-pdf-note-status-padding: 0 var(--app-pdf-note-textarea-padding) 0.3rem;
    --app-pdf-note-bg: #fff5a0;
    --app-pdf-note-text: #2b2206;
    --app-pdf-note-text-heading: #473b08;
    --app-pdf-note-text-secondary: rgb(71 59 8 / 88%);
    --app-pdf-note-text-dim: rgb(71 59 8 / 84%);
    --app-pdf-note-text-status: rgb(71 59 8 / 82%);
    --app-pdf-note-button-border: rgb(88 72 7 / 28%);
    --app-pdf-note-button-bg: rgb(255 255 255 / 70%);
    --app-pdf-note-button-fg: #3e3307;
    --app-pdf-note-delete-border: rgb(161 23 23 / 26%);
    --app-pdf-note-delete-bg: rgb(255 255 255 / 72%);
    --app-pdf-note-delete-fg: #a61414;
    --app-pdf-note-shadow: 0 14px 28px rgb(0 0 0 / 16%), 0 4px 10px rgb(0 0 0 / 8%);
}

html.dark .note-window {
    --app-pdf-note-bg: #3d3520;
    --app-pdf-note-text: #e8dfc0;
    --app-pdf-note-text-heading: #f0e8d0;
    --app-pdf-note-text-secondary: rgb(232 223 192 / 80%);
    --app-pdf-note-text-dim: rgb(232 223 192 / 72%);
    --app-pdf-note-text-status: rgb(232 223 192 / 68%);
    --app-pdf-note-button-border: rgb(92 80 48 / 50%);
    --app-pdf-note-button-bg: rgb(0 0 0 / 22%);
    --app-pdf-note-button-fg: #e8dfc0;
    --app-pdf-note-delete-border: rgb(220 80 80 / 35%);
    --app-pdf-note-delete-bg: rgb(0 0 0 / 22%);
    --app-pdf-note-delete-fg: #f08080;
    --app-pdf-note-shadow: 0 14px 28px rgb(0 0 0 / 40%), 0 4px 10px rgb(0 0 0 / 25%);
}

.note-window__action-icon {
    width: var(--app-icon-size-xs);
    height: var(--app-icon-size-xs);
}

.note-window {
    --note-accent-color: var(--annotation-note-color, var(--app-warning));
    --note-bg: var(--app-pdf-note-bg);
    --note-border: color-mix(in srgb, var(--note-accent-color) 62%, var(--app-border));
    --note-title-bg: color-mix(in srgb, var(--note-accent-color) 18%, var(--app-bg));
    --note-title-border: color-mix(in srgb, var(--note-accent-color) 42%, var(--app-border));
    --note-text: var(--app-pdf-note-text);
    --note-text-heading: var(--app-pdf-note-text-heading);
    --note-text-secondary: var(--app-pdf-note-text-secondary);
    --note-text-dim: var(--app-pdf-note-text-dim);
    --note-text-status: var(--app-pdf-note-text-status);
    --note-btn-border: var(--app-pdf-note-button-border);
    --note-btn-bg: var(--app-pdf-note-button-bg);
    --note-btn-color: var(--app-pdf-note-button-fg);
    --note-delete-border: var(--app-pdf-note-delete-border);
    --note-delete-bg: var(--app-pdf-note-delete-bg);
    --note-delete-color: var(--app-pdf-note-delete-fg);
    --note-shadow: var(--app-pdf-note-shadow);

    position: fixed;
    z-index: auto;
    min-width: 0;
    min-height: 0;
    border: 1px solid var(--note-border);
    background: var(--note-bg);
    box-shadow: var(--note-shadow);
    display: grid;
    grid-template-rows: auto 1fr auto auto;
    resize: both;
    overflow: hidden;
}

.note-window.is-page-offscreen {
    visibility: hidden;
    pointer-events: none;
}

.note-window.is-pane-sized {
    resize: none;
    border-radius: var(--app-radius-lg);
}

.note-window.is-pane-sized .note-window__title {
    flex-wrap: wrap;
}

.note-window__title {
    display: flex;
    align-items: flex-start;
    justify-content: space-between;
    gap: var(--app-space-3xl);
    border-bottom: 1px solid var(--note-title-border);
    padding: var(--app-pdf-note-title-padding);
    cursor: move;
    user-select: none;
    touch-action: none;
    background: var(--note-title-bg);
}

.note-window__title-main {
    min-width: 0;
    display: grid;
    gap: var(--app-pdf-note-title-main-gap);
}

.note-window__summary {
    font-size: var(--app-pdf-note-summary-font-size);
    color: var(--note-text-heading);
    line-height: 1.25;
}

.note-window__meta {
    font-size: var(--app-pdf-note-meta-font-size);
    color: var(--note-text-secondary);
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
}

.note-window__title-side {
    display: grid;
    justify-items: end;
    gap: var(--app-pdf-note-title-side-gap);
}

.note-window__actions {
    display: inline-flex;
    align-items: center;
    gap: var(--app-pdf-note-actions-gap);
}

.note-window__date {
    font-size: var(--app-pdf-note-date-font-size);
    color: var(--note-text-dim);
    white-space: nowrap;
}

.note-window__close {
    border: 1px solid var(--note-btn-border);
    background: var(--note-btn-bg);
    color: var(--note-btn-color);
    width: var(--app-pdf-note-action-size);
    height: var(--app-pdf-note-action-size);
    display: inline-flex;
    align-items: center;
    justify-content: center;
    cursor: pointer;
}

.note-window__delete {
    border: 1px solid var(--note-delete-border);
    background: var(--note-delete-bg);
    color: var(--note-delete-color);
    width: var(--app-pdf-note-action-size);
    height: var(--app-pdf-note-action-size);
    display: inline-flex;
    align-items: center;
    justify-content: center;
    cursor: pointer;
}

.note-window__textarea {
    width: 100%;
    min-height: 100%;
    border: none;
    background: transparent;
    color: var(--note-text);
    line-height: 1.45;
    font-size: var(--app-pdf-note-textarea-font-size);
    resize: none;
    outline: none;
    padding: var(--app-pdf-note-textarea-padding);
}

.note-window__status {
    margin: 0;
    font-size: var(--app-text-size-compact);
    color: var(--note-text-status);
    padding: var(--app-pdf-note-status-padding);
}

@media (pointer: coarse) {
    .note-window__close,
    .note-window__delete {
        width: var(--app-action-size-sm);
        height: var(--app-action-size-sm);
    }
}
</style>
