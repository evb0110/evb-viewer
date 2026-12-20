<template>
    <div
        v-if="placement"
        ref="frameRef"
        class="pdf-image-placement"
        :style="frameStyle"
        @mousedown.stop.prevent
        @mouseup.stop
        @click.stop
        @dblclick.stop
        @contextmenu.prevent.stop
    >
        <div
            ref="transformRef"
            class="pdf-image-placement__transform"
            :style="transformStyle"
        >
            <img
                class="pdf-image-placement__preview"
                :src="placement.previewUrl"
                :alt="placement.fileName"
                draggable="false"
            />
            <button
                type="button"
                class="pdf-image-placement__surface"
                :disabled="busy"
                :aria-label="t('annotations.moveImage')"
                @mousedown.stop.prevent
                @pointerdown.stop.prevent="handleMovePointerDown"
            />
            <div class="pdf-image-placement__resizers">
                <button
                    v-for="handle in resizeHandles"
                    :key="handle"
                    type="button"
                    class="pdf-image-placement__resizer"
                    :class="`pdf-image-placement__resizer--${handle}`"
                    :style="getResizeHandleStyle(handle)"
                    :disabled="busy"
                    :aria-label="getResizeHandleAriaLabel(handle)"
                    @mousedown.stop.prevent
                    @pointerdown.stop.prevent="handleResizePointerDown(handle, $event)"
                />
                <button
                    ref="rotateHandleRef"
                    type="button"
                    class="pdf-image-placement__rotate-handle"
                    :disabled="busy"
                    :aria-label="t('annotations.rotateImage')"
                    @mousedown.stop.prevent
                    @pointerdown.stop.prevent="handleRotatePointerDown"
                />
            </div>
        </div>
        <div
            ref="controlsRef"
            class="pdf-image-placement__controls"
            :data-side="controlsPosition?.side ?? 'below'"
            :style="controlsStyle"
        >
            <button
                type="button"
                class="pdf-image-placement__action pdf-image-placement__action--secondary"
                :disabled="busy"
                @mousedown.stop.prevent
                @click.stop="cancelPlacement"
            >
                {{ t('annotations.cancelImagePlacement') }}
            </button>
            <button
                type="button"
                class="pdf-image-placement__action pdf-image-placement__action--primary"
                :disabled="busy"
                @mousedown.stop.prevent
                @click.stop="finalizePlacement"
            >
                {{ t('annotations.embedImageToPage') }}
            </button>
        </div>
    </div>
</template>

<script setup lang="ts">
import { isReleasedPointerCapture } from '@app/modules/pdf-viewer/annotations/editor/isReleasedPointerCapture';
import { useEventListener, useResizeObserver } from '@vueuse/core';
import { annotationEditorSurfaceKey } from '@app/modules/pdf-viewer/runtime/annotations/usePdfAnnotationEditorSurface';
import type { IPdfImagePlacementDraft, IPdfImagePlacementRectUpdate } from '@app/types/pdfImagePlacement';
import { getImagePlacementResizeCursorStyle } from '@app/modules/pdf-viewer/engine/pdf-image-placement-sizing/getImagePlacementResizeCursorStyle';
import { moveImagePlacementRect } from '@app/modules/pdf-viewer/engine/pdf-image-placement-sizing/moveImagePlacementRect';
import {
    getImagePlacementResizeHandleViewportPosition,
    getImagePlacementRotateHandleViewportPosition,
    type IImagePlacementContainerRect,
    type IImagePlacementRectPx,
    type TImagePlacementResizeHandle,
} from '@app/modules/pdf-viewer/engine/pdf-image-placement-sizing/pdfImagePlacementGeometry';
import {
    resolveImagePlacementControlsPosition,
    type IImagePlacementClientBox,
    type IImagePlacementControlsPosition,
} from '@app/modules/pdf-viewer/engine/pdf-image-placement-sizing/resolveImagePlacementControlsPosition';
import { resizeImagePlacementRect } from '@app/modules/pdf-viewer/engine/pdf-image-placement-sizing/resizeImagePlacementRect';
import { rotateImagePlacementRect } from '@app/modules/pdf-viewer/engine/pdf-image-placement-sizing/rotateImagePlacementRect';
import { createRafCoalescedCallback } from '@app/utils/createRafCoalescedCallback';
import { hasNoShortcutModifiers } from '@app/utils/shortcutKey';

const {
    placement,
    busy = false,
    equalizePageWidths = false,
} = defineProps<{
    placement: IPdfImagePlacementDraft | null;
    busy?: boolean;
    equalizePageWidths?: boolean;
}>();

const emit = defineEmits<{
    updateRect: [payload: IPdfImagePlacementRectUpdate];
    finalize: [];
    cancel: [];
}>();

const { t } = useTypedI18n();
const frameRef = useTemplateRef<HTMLElement>('frameRef');
const GLOBAL_CURSOR_ATTRIBUTE = 'data-pdf-image-placement-cursor';
// Only the active viewer's placement takes the keyboard: another pane may
// hold a placement of its own.
const surface = inject(annotationEditorSurfaceKey, null);
const placementKeyboardTarget = computed(() =>
    placement && !busy && surface?.isActive.value !== false && typeof window !== 'undefined' ? window : null,
);
const resizeHandles: TImagePlacementResizeHandle[] = ['nw', 'n', 'ne', 'e', 'se', 's', 'sw', 'w'];

const frameStyle = computed((): Record<string, string> => {
    if (!placement) {
        return {};
    }

    return {
        left: `${placement.x * 100}%`,
        top: `${placement.y * 100}%`,
        width: `${placement.width * 100}%`,
        height: `${placement.height * 100}%`,
    };
});

const transformStyle = computed((): Record<string, string> => ({
    '--pdf-image-placement-rotation': `${placement?.rotationDegrees ?? 0}deg`,
}));

function getResizeHandleStyle(handle: TImagePlacementResizeHandle) {
    return { cursor: getImagePlacementResizeCursorStyle(handle, placement?.rotationDegrees ?? 0) };
}

function getResizeHandleAriaLabel(handle: TImagePlacementResizeHandle) {
    return t('annotations.resizeImageHandle', {
        direction: t(`scanCleanup.preview.resizeDirections.${handle}`),
    });
}

const transformRef = useTemplateRef<HTMLElement>('transformRef');
const rotateHandleRef = useTemplateRef<HTMLElement>('rotateHandleRef');
const controlsRef = useTemplateRef<HTMLElement>('controlsRef');
// The scroll viewport that clips the page; the controls stay inside it.
const viewerElement = shallowRef<HTMLElement | null>(null);
const controlsPosition = shallowRef<IImagePlacementControlsPosition | null>(null);
const CONTROLS_OFFSET_PROPERTY = '--app-pdf-image-placement-controls-offset';

const controlsStyle = computed((): Record<string, string> => {
    const position = controlsPosition.value;
    return position ? { left: `${position.left}px`, top: `${position.top}px` } : {};
});

function toClientBox(rect: DOMRect): IImagePlacementClientBox {
    return {
        left: rect.left,
        top: rect.top,
        right: rect.right,
        bottom: rect.bottom,
    };
}

function unionClientBoxes(boxes: IImagePlacementClientBox[]): IImagePlacementClientBox {
    return {
        left: Math.min(...boxes.map((box) => box.left)),
        top: Math.min(...boxes.map((box) => box.top)),
        right: Math.max(...boxes.map((box) => box.right)),
        bottom: Math.max(...boxes.map((box) => box.bottom)),
    };
}

function readControlsGapPx(frame: HTMLElement) {
    const value = getComputedStyle(frame).getPropertyValue(CONTROLS_OFFSET_PROPERTY).trim();
    const amount = Number.parseFloat(value);
    if (!Number.isFinite(amount)) {
        return 0;
    }
    return value.endsWith('rem') ? amount * getRemPx() : amount;
}

function updateControlsPosition() {
    const frame = frameRef.value;
    const controls = controlsRef.value;
    const viewer = frame?.closest<HTMLElement>('.pdfViewer') ?? null;
    viewerElement.value = viewer;
    if (!frame || !controls || !viewer) {
        controlsPosition.value = null;
        return;
    }
    const viewerRect = viewer.getBoundingClientRect();
    const visibleLeft = viewerRect.left + viewer.clientLeft;
    const visibleTop = viewerRect.top + viewer.clientTop;
    const frameBox = toClientBox(frame.getBoundingClientRect());
    const drawnBoxes = [transformRef.value, rotateHandleRef.value].flatMap((element) =>
        element ? [toClientBox(element.getBoundingClientRect())] : [],
    );
    const next = resolveImagePlacementControlsPosition({
        frame: frameBox,
        occupied: unionClientBoxes([frameBox, ...drawnBoxes]),
        visible: {
            left: visibleLeft,
            top: visibleTop,
            right: visibleLeft + viewer.clientWidth,
            bottom: visibleTop + viewer.clientHeight,
        },
        controlsWidth: controls.offsetWidth,
        controlsHeight: controls.offsetHeight,
        gapPx: readControlsGapPx(frame),
    });
    const current = controlsPosition.value;
    if (
        next === current ||
        (next !== null && current !== null && next.left === current.left && next.top === current.top && next.side === current.side)
    ) {
        return;
    }
    controlsPosition.value = next;
}

watch(
    [
        frameRef,
        () => placement?.x,
        () => placement?.y,
        () => placement?.width,
        () => placement?.height,
        () => placement?.rotationDegrees,
        () => placement?.viewRotation,
    ],
    updateControlsPosition,
    { flush: 'post' },
);
const pageContainerElement = computed(() => frameRef.value?.parentElement ?? null);
useResizeObserver([viewerElement, pageContainerElement, frameRef, controlsRef], updateControlsPosition);
useEventListener(viewerElement, 'scroll', updateControlsPosition, { passive: true });

interface IActiveInteraction {
    mode: 'move' | 'resize' | 'rotate';
    handle?: TImagePlacementResizeHandle | undefined;
    pointerId: number;
    captureElement: HTMLElement | null;
    originRectPx: IImagePlacementRectPx;
    startClientX: number;
    startClientY: number;
    containerRect: IImagePlacementContainerRect;
    originRotationDegrees: number;
    activeCursor: string;
}

let activeInteraction: IActiveInteraction | null = null;
const interactionWindowTarget = shallowRef<Window | undefined>();

function setGlobalInteractionCursor(cursor: string) {
    const root = document.documentElement;
    root.style.setProperty('--pdf-image-placement-active-cursor', cursor);
    root.setAttribute(GLOBAL_CURSOR_ATTRIBUTE, '');
}

function clearGlobalInteractionCursor() {
    const root = document.documentElement;
    root.style.removeProperty('--pdf-image-placement-active-cursor');
    root.removeAttribute(GLOBAL_CURSOR_ATTRIBUTE);
}

let virtualCursorElement: HTMLElement | null = null;

function createVirtualCursor(cursorSvgDataUri: string) {
    removeVirtualCursor();
    const element = document.createElement('div');
    element.className = 'pdf-image-placement-virtual-cursor';
    element.innerHTML = cursorSvgDataUri;
    document.body.appendChild(element);
    virtualCursorElement = element;
}

function updateVirtualCursorPosition(x: number, y: number) {
    if (!virtualCursorElement) {
        return;
    }
    virtualCursorElement.style.left = `${x}px`;
    virtualCursorElement.style.top = `${y}px`;
}

function removeVirtualCursor() {
    virtualCursorElement?.remove();
    virtualCursorElement = null;
}

const ROTATE_HANDLE_OFFSET_REM = 2.4;

function getRemPx() {
    return parseFloat(getComputedStyle(document.documentElement).fontSize) || 16;
}

function resolveCursorThemeColors() {
    const styles = getComputedStyle(document.documentElement);
    // Fallbacks shadow the design tokens --app-text and --app-bg for SVG
    // attribute strings (canvas/inline-style requires concrete colors).
    const fill = styles.getPropertyValue('--app-text').trim() || '#0f172a';
    const outline = styles.getPropertyValue('--app-bg').trim() || '#ffffff';
    return {
        fill,
        outline,
    };
}

function buildVirtualCursorSvg(mode: IActiveInteraction['mode'], handle?: TImagePlacementResizeHandle) {
    const { fill, outline } = resolveCursorThemeColors();
    if (mode === 'rotate') {
        return `<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 0 24 24"><path d="M12 5V1L7 6l5 5V7c3.31 0 6 2.69 6 6s-2.69 6-6 6-6-2.69-6-6H4c0 4.42 3.58 8 8 8s8-3.58 8-8-3.58-8-8-8z" fill="${fill}" stroke="${outline}" stroke-width="0.5"/></svg>`;
    }
    if (mode === 'move') {
        return `<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 0 24 24"><path d="M13 6v5h5V8l4 4-4 4v-3h-5v5h3l-4 4-4-4h3v-5H6v3l-4-4 4-4v3h5V6H8l4-4 4 4h-3z" fill="${fill}" stroke="${outline}" stroke-width="0.5"/></svg>`;
    }
    const angleDeg = IMAGE_PLACEMENT_HANDLE_ANGLES_FOR_CURSOR[handle ?? 'e'] + (placement?.rotationDegrees ?? 0);
    return `<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 0 24 24"><g transform="rotate(${angleDeg} 12 12)"><line x1="6" y1="12" x2="18" y2="12" stroke="${outline}" stroke-width="4" stroke-linecap="round"/><path d="M8.5 9 L5 12 L8.5 15" fill="none" stroke="${outline}" stroke-width="4" stroke-linecap="round" stroke-linejoin="round"/><path d="M15.5 9 L19 12 L15.5 15" fill="none" stroke="${outline}" stroke-width="4" stroke-linecap="round" stroke-linejoin="round"/><line x1="6" y1="12" x2="18" y2="12" stroke="${fill}" stroke-width="2" stroke-linecap="round"/><path d="M8.5 9 L5 12 L8.5 15" fill="none" stroke="${fill}" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"/><path d="M15.5 9 L19 12 L15.5 15" fill="none" stroke="${fill}" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"/></g></svg>`;
}

const IMAGE_PLACEMENT_HANDLE_ANGLES_FOR_CURSOR: Record<TImagePlacementResizeHandle, number> = {
    n: -90,
    ne: -45,
    e: 0,
    se: 45,
    s: 90,
    sw: 135,
    w: 180,
    nw: 225,
};

function getInteractionCursor(mode: IActiveInteraction['mode'], handle?: TImagePlacementResizeHandle) {
    if (mode === 'move' || mode === 'rotate') {
        return 'grabbing';
    }

    if (!handle) {
        return 'move';
    }

    return getImagePlacementResizeCursorStyle(handle, placement?.rotationDegrees ?? 0);
}

function getContainerRect(): IImagePlacementContainerRect | null {
    const pageContainer = frameRef.value?.parentElement;
    if (!pageContainer) {
        return null;
    }
    const rect = pageContainer.getBoundingClientRect();
    if (rect.width <= 0 || rect.height <= 0) {
        return null;
    }
    return {
        left: rect.left,
        top: rect.top,
        width: rect.width,
        height: rect.height,
    };
}

function getOriginRectPx(containerRect: IImagePlacementContainerRect, placement: IPdfImagePlacementDraft): IImagePlacementRectPx {
    return {
        left: placement.x * containerRect.width,
        top: placement.y * containerRect.height,
        width: placement.width * containerRect.width,
        height: placement.height * containerRect.height,
    };
}

function toNormalizedRect(
    containerRect: IImagePlacementContainerRect,
    rectPx: IImagePlacementRectPx,
    rotationDegrees?: number,
): IPdfImagePlacementRectUpdate {
    const update: IPdfImagePlacementRectUpdate = {
        x: rectPx.left / containerRect.width,
        y: rectPx.top / containerRect.height,
        width: rectPx.width / containerRect.width,
        height: rectPx.height / containerRect.height,
    };
    if (typeof rotationDegrees === 'number' && Number.isFinite(rotationDegrees)) {
        update.rotationDegrees = rotationDegrees;
    }
    return update;
}

function startInteraction(mode: IActiveInteraction['mode'], event: PointerEvent, handle?: TImagePlacementResizeHandle) {
    if (!placement || busy || event.button !== 0) {
        return;
    }

    const containerRect = getContainerRect();
    if (!containerRect) {
        return;
    }

    stopInteraction();

    const captureElement = event.currentTarget instanceof HTMLElement ? event.currentTarget : null;
    const activeCursor = getInteractionCursor(mode, handle);

    captureElement?.setPointerCapture(event.pointerId);

    activeInteraction = {
        mode,
        ...(handle !== undefined ? { handle } : {}),
        pointerId: event.pointerId,
        captureElement,
        originRectPx: getOriginRectPx(containerRect, placement),
        startClientX: event.clientX,
        startClientY: event.clientY,
        containerRect,
        originRotationDegrees: placement.rotationDegrees,
        activeCursor,
    };
    setGlobalInteractionCursor('none');
    createVirtualCursor(buildVirtualCursorSvg(mode, handle));
    updateVirtualCursorPosition(event.clientX, event.clientY);
    interactionWindowTarget.value = window;
}

function stopInteraction() {
    imagePlacementMove.cancel();
    const interaction = activeInteraction;
    activeInteraction = null;
    if (interaction?.captureElement && interaction.captureElement.hasPointerCapture(interaction.pointerId)) {
        interaction.captureElement.releasePointerCapture(interaction.pointerId);
    }

    interactionWindowTarget.value = undefined;
    clearGlobalInteractionCursor();
    removeVirtualCursor();
}

function handleMovePointerDown(event: PointerEvent) {
    startInteraction('move', event);
}

function handleResizePointerDown(handle: TImagePlacementResizeHandle, event: PointerEvent) {
    startInteraction('resize', event, handle);
}

function handleRotatePointerDown(event: PointerEvent) {
    startInteraction('rotate', event);
}

function applyMoveInteraction(interaction: IActiveInteraction, event: PointerEvent) {
    const rectPx = moveImagePlacementRect({
        originRectPx: interaction.originRectPx,
        containerRect: interaction.containerRect,
        deltaX: event.clientX - interaction.startClientX,
        deltaY: event.clientY - interaction.startClientY,
        rotationDegrees: interaction.originRotationDegrees,
    });

    updateVirtualCursorPosition(event.clientX, event.clientY);

    emit('updateRect', toNormalizedRect(interaction.containerRect, rectPx));
}

function applyResizeInteraction(interaction: IActiveInteraction, event: PointerEvent) {
    const handle = interaction.handle;
    if (!handle) {
        return;
    }

    const rectPx = resizeImagePlacementRect({
        originRectPx: interaction.originRectPx,
        containerRect: interaction.containerRect,
        handle,
        startClientX: interaction.startClientX,
        startClientY: interaction.startClientY,
        clientX: event.clientX,
        clientY: event.clientY,
        rotationDegrees: interaction.originRotationDegrees,
        shiftKey: event.shiftKey,
    });

    const containerOrigin = {
        x: interaction.containerRect.left,
        y: interaction.containerRect.top,
    };
    const handlePos = getImagePlacementResizeHandleViewportPosition(rectPx, handle, interaction.originRotationDegrees, containerOrigin);
    updateVirtualCursorPosition(handlePos.x, handlePos.y);

    emit('updateRect', toNormalizedRect(interaction.containerRect, rectPx));
}

function applyRotateInteraction(interaction: IActiveInteraction, event: PointerEvent) {
    const containerOrigin = {
        x: interaction.containerRect.left,
        y: interaction.containerRect.top,
    };
    const { rotationDegrees } = rotateImagePlacementRect({
        originRectPx: interaction.originRectPx,
        containerOrigin,
        originRotationDegrees: interaction.originRotationDegrees,
        startClientX: interaction.startClientX,
        startClientY: interaction.startClientY,
        clientX: event.clientX,
        clientY: event.clientY,
        shiftKey: event.shiftKey,
    });

    const handlePos = getImagePlacementRotateHandleViewportPosition(
        interaction.originRectPx,
        rotationDegrees,
        containerOrigin,
        ROTATE_HANDLE_OFFSET_REM * getRemPx(),
    );
    updateVirtualCursorPosition(handlePos.x, handlePos.y);

    emit('updateRect', toNormalizedRect(interaction.containerRect, interaction.originRectPx, rotationDegrees));
}

function handleWindowPointerMove(event: PointerEvent) {
    const interaction = activeInteraction;
    if (!interaction || event.pointerId !== interaction.pointerId) {
        return;
    }

    if (interaction.mode === 'move') {
        applyMoveInteraction(interaction, event);
        return;
    }

    if (interaction.mode === 'rotate') {
        applyRotateInteraction(interaction, event);
        return;
    }

    applyResizeInteraction(interaction, event);
}

const imagePlacementMove = createRafCoalescedCallback(handleWindowPointerMove);

function handleWindowPointerUp(event: PointerEvent) {
    if (!activeInteraction || event.pointerId !== activeInteraction.pointerId) {
        return;
    }
    imagePlacementMove.flush(event);
    stopInteraction();
}

useEventListener(interactionWindowTarget, 'pointermove', imagePlacementMove.schedule);
useEventListener(interactionWindowTarget, 'pointerup', handleWindowPointerUp);
function handleWindowPointerCancel(event: PointerEvent) {
    const interaction = activeInteraction;
    if (!interaction || event.pointerId !== interaction.pointerId) {
        return;
    }
    stopInteraction();
    emit('updateRect', toNormalizedRect(interaction.containerRect, interaction.originRectPx, interaction.originRotationDegrees));
}

useEventListener(interactionWindowTarget, 'pointercancel', handleWindowPointerCancel);
useEventListener(interactionWindowTarget, 'lostpointercapture', (event: PointerEvent) => {
    if (isReleasedPointerCapture(event)) {
        handleWindowPointerUp(event);
    } else {
        handleWindowPointerCancel(event);
    }
});

watch(
    [() => placement?.stableKey, () => placement?.previewUrl, () => placement?.viewRotation, () => busy, () => equalizePageWidths],
    () => {
        stopInteraction();
    },
);

function isEditableTarget(target: EventTarget | null) {
    if (!(target instanceof HTMLElement)) {
        return false;
    }

    if (target.isContentEditable) {
        return true;
    }

    return ['INPUT', 'TEXTAREA', 'SELECT'].includes(target.tagName);
}

function handlePlacementKeydown(event: KeyboardEvent) {
    if (!placement || busy || event.defaultPrevented || event.isComposing || isEditableTarget(event.target)) {
        return;
    }

    if (event.key === 'Escape' && hasNoShortcutModifiers(event)) {
        event.preventDefault();
        stopInteraction();
        emit('cancel');
        return;
    }

    // Enter on any other control, such as Cancel, does what that control does.
    const control = event.target instanceof Element ? event.target.closest('button, summary, a[href], [role="button"]') : null;
    if (
        (event.key === 'Enter' || event.key === 'NumpadEnter') &&
        (control === null || control.closest('.pdf-image-placement__transform') !== null) &&
        hasNoShortcutModifiers(event)
    ) {
        event.preventDefault();
        stopInteraction();
        emit('finalize');
    }
}

useEventListener(placementKeyboardTarget, 'keydown', handlePlacementKeydown);

function cancelPlacement() {
    stopInteraction();
    emit('cancel');
}

function finalizePlacement() {
    stopInteraction();
    emit('finalize');
}

onBeforeUnmount(() => {
    stopInteraction();
    clearGlobalInteractionCursor();
    removeVirtualCursor();
});
</script>

<style scoped>
:global(html[data-pdf-image-placement-cursor]) {
    /* stylelint-disable declaration-no-important -- css-important-allow: Image placement locks the pointer cursor across native controls and PDF layers. */
    cursor: var(--pdf-image-placement-active-cursor) !important;
    /* stylelint-enable declaration-no-important */
}

:global(html[data-pdf-image-placement-cursor]::after) {
    content: '';
    position: fixed;
    inset: 0;
    z-index: var(--app-z-pdf-image-placement-virtual-cursor);
    cursor: var(--pdf-image-placement-active-cursor);
}

:global(.pdf-image-placement-virtual-cursor) {
    position: fixed;
    pointer-events: none;
    z-index: var(--app-z-pdf-image-placement-virtual-cursor);
    width: var(--app-pdf-image-placement-virtual-cursor-size);
    height: var(--app-pdf-image-placement-virtual-cursor-size);
    transform: translate(
        calc(var(--app-pdf-image-placement-virtual-cursor-size) * -0.5),
        calc(var(--app-pdf-image-placement-virtual-cursor-size) * -0.5)
    );
    filter: drop-shadow(0 1px 2px var(--app-image-placement-shadow));
}

.pdf-image-placement {
    --pdf-image-placement-resizer-offset: calc(var(--app-pdf-image-placement-resizer-size) * -0.5);
    --pdf-image-placement-rotate-handle-offset: calc(var(--app-pdf-image-placement-rotate-handle-size) * -0.5);

    position: absolute;
    z-index: var(--app-z-pdf-image-placement);
    touch-action: none;
}

@media (pointer: coarse) {
    .pdf-image-placement {
        --app-pdf-image-placement-rotate-handle-size: var(--app-space-16xl);
    }
}

.pdf-image-placement__transform {
    position: absolute;
    inset: 0;
    border-radius: var(--app-radius-xl);
    transform: rotate(var(--pdf-image-placement-rotation, 0deg));
    transform-origin: center;
    box-shadow: 0 0 0 2px color-mix(in oklab, var(--app-primary) 70%, var(--app-bg) 30%);
}

.pdf-image-placement__preview {
    width: 100%;
    height: 100%;
    display: block;
    border-radius: inherit;
    object-fit: fill;
    pointer-events: none;
    user-select: none;
}

.pdf-image-placement__surface {
    position: absolute;
    inset: 0;
    border: none;
    border-radius: inherit;
    background: color-mix(in oklab, transparent 82%, var(--app-primary) 18%);
    cursor: move;
}

.pdf-image-placement__surface:disabled {
    cursor: progress;
}

.pdf-image-placement__resizers {
    position: absolute;
    inset: 0;
    pointer-events: none;
}

.pdf-image-placement__resizer {
    position: absolute;
    width: var(--app-pdf-image-placement-resizer-size);
    height: var(--app-pdf-image-placement-resizer-size);
    border: 1px solid var(--app-bg);
    border-radius: var(--app-radius-full);
    background: var(--app-primary);
    box-shadow: 0 1px 3px color-mix(in srgb, var(--app-bg-inverted) 22%, transparent);
    pointer-events: auto;
}

.pdf-image-placement__resizer::after {
    content: '';
    position: absolute;
    inset: var(--app-pdf-image-placement-resizer-hit-inset);
}

.pdf-image-placement__resizer:disabled {
    cursor: progress;
}

.pdf-image-placement__resizer--nw {
    top: var(--pdf-image-placement-resizer-offset);
    left: var(--pdf-image-placement-resizer-offset);
}

.pdf-image-placement__resizer--n {
    top: var(--pdf-image-placement-resizer-offset);
    left: calc(50% + var(--pdf-image-placement-resizer-offset));
}

.pdf-image-placement__resizer--ne {
    top: var(--pdf-image-placement-resizer-offset);
    right: var(--pdf-image-placement-resizer-offset);
}

.pdf-image-placement__resizer--e {
    top: calc(50% + var(--pdf-image-placement-resizer-offset));
    right: var(--pdf-image-placement-resizer-offset);
}

.pdf-image-placement__resizer--se {
    right: var(--pdf-image-placement-resizer-offset);
    bottom: var(--pdf-image-placement-resizer-offset);
}

.pdf-image-placement__resizer--s {
    bottom: var(--pdf-image-placement-resizer-offset);
    left: calc(50% + var(--pdf-image-placement-resizer-offset));
}

.pdf-image-placement__resizer--sw {
    left: var(--pdf-image-placement-resizer-offset);
    bottom: var(--pdf-image-placement-resizer-offset);
}

.pdf-image-placement__resizer--w {
    top: calc(50% + var(--pdf-image-placement-resizer-offset));
    left: var(--pdf-image-placement-resizer-offset);
}

.pdf-image-placement__rotate-handle {
    position: absolute;
    top: var(--app-pdf-image-placement-rotate-handle-top);
    left: calc(50% + var(--pdf-image-placement-rotate-handle-offset));
    width: var(--app-pdf-image-placement-rotate-handle-size);
    height: var(--app-pdf-image-placement-rotate-handle-size);
    border: 1px solid var(--app-bg);
    border-radius: var(--app-radius-full);
    background: color-mix(in oklab, var(--app-bg) 18%, var(--app-primary) 82%);
    box-shadow: 0 1px 3px color-mix(in srgb, var(--app-bg-inverted) 22%, transparent);
    cursor: grab;
    pointer-events: auto;
}

.pdf-image-placement__rotate-handle::after {
    content: '';
    position: absolute;
    inset: var(--pdf-image-placement-resizer-offset);
}

.pdf-image-placement__rotate-handle::before {
    content: '';
    position: absolute;
    left: calc(50% - (var(--app-pdf-image-placement-rotate-stem-width) * 0.5));
    top: calc(100% - (var(--app-pdf-image-placement-rotate-stem-width) * 0.5));
    width: var(--app-pdf-image-placement-rotate-stem-width);
    height: var(--app-pdf-image-placement-rotate-stem-height);
    border-radius: var(--app-radius-full);
    background: color-mix(in oklab, var(--app-primary) 76%, var(--app-bg) 24%);
}

.pdf-image-placement__rotate-handle:active {
    cursor: grabbing;
}

.pdf-image-placement__rotate-handle:disabled {
    cursor: progress;
}

.pdf-image-placement__controls {
    position: absolute;
    left: 0;
    top: calc(100% + var(--app-pdf-image-placement-controls-offset));
    display: flex;
    gap: var(--app-space-2xl);
    align-items: center;
    padding: var(--app-space-md);
    border: 1px solid var(--app-pdf-context-menu-panel-action-border);
    border-radius: var(--app-radius-full);
    background: color-mix(in oklab, var(--app-bg) 94%, var(--app-bg-elevated) 6%);
    box-shadow: var(--app-pdf-context-menu-panel-shadow);
    white-space: nowrap;
}

.pdf-image-placement__action {
    border: 1px solid transparent;
    border-radius: var(--app-radius-full);
    min-height: 0;
    padding: var(--app-pdf-image-placement-action-padding);
    font-size: var(--app-text-size-fine);
    font-weight: var(--app-font-weight-semibold);
    line-height: 1.2;
    transition:
        background-color var(--app-transition-quick),
        border-color var(--app-transition-quick),
        color var(--app-transition-quick);
}

.pdf-image-placement__action--secondary {
    background: color-mix(in oklab, var(--app-bg-muted) 62%, var(--app-bg) 38%);
    border-color: var(--app-pdf-context-menu-panel-action-border);
    color: var(--app-text);
}

.pdf-image-placement__action--primary {
    background: color-mix(in oklab, var(--app-primary) 18%, var(--app-bg) 82%);
    border-color: color-mix(in oklab, var(--app-primary) 48%, var(--app-border) 52%);
    color: var(--app-text-highlighted);
}

.pdf-image-placement__action:disabled {
    opacity: var(--app-opacity-muted);
    cursor: progress;
}
</style>
