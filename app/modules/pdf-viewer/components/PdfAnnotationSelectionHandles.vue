<template>
    <div
        v-if="rect"
        ref="handlesRef"
        class="pdf-annotation-selection-handles"
        :style="handlesStyle"
    >
        <p
            v-if="readOnly"
            ref="moveHandleRef"
            class="pdf-annotation-read-only-notice"
            data-pdf-annotation-read-only-notice
            role="status"
            :style="moveHandleStyle"
        >
            {{ t('annotations.readOnlyBorderStyle') }}
        </p>
        <AppTooltip
            v-else-if="entity?.kind === 'text-box'"
            :text="t('annotations.moveTextBox')"
        >
            <button
                ref="moveHandleRef"
                type="button"
                tabindex="-1"
                class="pdf-annotation-move-handle"
                data-pdf-annotation-move-handle
                :aria-label="t('annotations.moveTextBox')"
                :style="moveHandleStyle"
                @pointerdown.stop.prevent="emit('move-start', $event)"
                @click.stop
                @dblclick.stop
            >
                <UIcon name="i-ph-arrows-out-cardinal" />
            </button>
        </AppTooltip>
        <span
            v-for="handle in handles"
            :key="handle"
            class="pdf-annotation-selection-handle"
            :class="`pdf-annotation-selection-handle--${handle}`"
            :data-pdf-annotation-resize-handle="handle"
            aria-hidden="true"
            @pointerdown.stop.prevent="handlePointerDown(handle, $event)"
        ></span>
    </div>
</template>

<script setup lang="ts">
import { useEventListener, useResizeObserver } from '@vueuse/core';
import { isReadOnlyAnnotation, type AnnotationEntity } from '@app/modules/pdf-viewer/engine/annotations/domain/annotationEntity';
import type { IAnnotationMarkerRect } from '@app/types/annotations';
import type { TAnnotationResizeHandle } from '@app/modules/pdf-viewer/engine/annotation-editor-geometry/annotationEditorGeometry';

const MOVE_HANDLE_OFFSET_UPDATE_THRESHOLD_PX = 0.25;

const {
    entity,
    displayRect,
    viewRotation = 0,
} = defineProps<{
    entity: AnnotationEntity | null;
    displayRect?: IAnnotationMarkerRect | undefined;
    viewRotation?: number;
}>();
const emit = defineEmits<{
    'resize-start': [handle: TAnnotationResizeHandle, event: PointerEvent];
    'move-start': [event: PointerEvent];
}>();
const { t } = useTypedI18n();
// A read-only label explains itself where its move grip would be, and has no grips.
const readOnly = computed(() => Boolean(entity && isReadOnlyAnnotation(entity)));
const handlesRef = useTemplateRef<HTMLElement>('handlesRef');
const moveHandleRef = useTemplateRef<HTMLElement>('moveHandleRef');
const moveOffset = shallowRef({
    x: 0,
    y: 0,
});
const moveHandleStyle = computed(() => ({
    '--pdf-annotation-move-offset-x': `${moveOffset.value.x}px`,
    '--pdf-annotation-move-offset-y': `${moveOffset.value.y}px`,
}));

function positionMoveHandle() {
    const root = handlesRef.value;
    const grip = moveHandleRef.value;
    const viewport = root?.closest<HTMLElement>('.pdfViewer');
    if (!root || !grip || !viewport || !viewport.clientWidth || !viewport.clientHeight) {
        return;
    }
    const bounds = viewport.getBoundingClientRect();
    const button = grip.getBoundingClientRect();
    const angle = (((entity && 'rotation' in entity ? entity.rotation : 0) + viewRotation) * Math.PI) / 180;
    const cos = Math.cos(angle);
    const sin = Math.sin(angle);
    const naturalX = button.x + button.width / 2 - (moveOffset.value.x * cos - moveOffset.value.y * sin);
    const naturalY = button.y + button.height / 2 - (moveOffset.value.x * sin + moveOffset.value.y * cos);
    const left = bounds.left + viewport.clientLeft + button.width / 2;
    const top = bounds.top + viewport.clientTop + button.height / 2;
    const right = bounds.left + viewport.clientLeft + viewport.clientWidth - button.width / 2;
    const bottom = bounds.top + viewport.clientTop + viewport.clientHeight - button.height / 2;
    const fits = (x: number, y: number) => x >= left && x <= right && y >= top && y <= bottom;
    let x = naturalX;
    let y = naturalY;
    if (!fits(x, y)) {
        // Try the opposite edge before moving the grip inside the visible area.
        const gap = Number.parseFloat(getComputedStyle(grip).marginBottom) || 0;
        const oppositeDistance = root.offsetHeight + grip.offsetHeight + 2 * gap;
        const oppositeX = naturalX - oppositeDistance * sin;
        const oppositeY = naturalY + oppositeDistance * cos;
        if (fits(oppositeX, oppositeY)) {
            x = oppositeX;
            y = oppositeY;
        }
    }
    const dx = Math.max(left, Math.min(x, right)) - naturalX;
    const dy = Math.max(top, Math.min(y, bottom)) - naturalY;
    const next = {
        x: dx * cos + dy * sin,
        y: dy * cos - dx * sin,
    };
    if (
        Math.abs(next.x - moveOffset.value.x) > MOVE_HANDLE_OFFSET_UPDATE_THRESHOLD_PX ||
        Math.abs(next.y - moveOffset.value.y) > MOVE_HANDLE_OFFSET_UPDATE_THRESHOLD_PX
    ) {
        moveOffset.value = next;
    }
}

watch(
    [() => entity, () => displayRect, () => viewRotation],
    async () => {
        await nextTick();
        positionMoveHandle();
    },
    { flush: 'post' },
);
const viewportRef = computed(() => handlesRef.value?.closest<HTMLElement>('.pdfViewer') ?? null);
const resizeTargets = computed(() => (handlesRef.value && viewportRef.value ? [handlesRef.value, viewportRef.value] : []));
useResizeObserver(resizeTargets, positionMoveHandle);
useEventListener(viewportRef, 'scroll', positionMoveHandle, { passive: true });
useEventListener(() => (viewportRef.value && typeof window !== 'undefined' ? window : null), 'resize', positionMoveHandle);
watch(
    handlesRef,
    (root) => {
        if (root && viewportRef.value) {
            positionMoveHandle();
        }
    },
    { flush: 'post' },
);

function normalizeSelectionRect(value: IAnnotationMarkerRect): IAnnotationMarkerRect {
    const right = value.left + value.width;
    const bottom = value.top + value.height;
    return {
        left: Math.min(value.left, right),
        top: Math.min(value.top, bottom),
        width: Math.abs(value.width),
        height: Math.abs(value.height),
    };
}

const handles = computed(() =>
    (['nw', 'n', 'ne', 'e', 'se', 's', 'sw', 'w'] as const).filter(
        (handle) => !readOnly.value && (entity?.kind !== 'text-box' || (handle !== 'n' && handle !== 's')),
    ),
);

const rect = computed(() => {
    const currentEntity = entity;
    if (!currentEntity) {
        return null;
    }
    return currentEntity.kind === 'shape' || currentEntity.kind === 'text-box' || currentEntity.kind === 'placed-image'
        ? normalizeSelectionRect(displayRect ?? currentEntity.rect)
        : null;
});

const handlesStyle = computed(() =>
    rect.value
        ? {
              left: `${rect.value.left * 100}%`,
              top: `${rect.value.top * 100}%`,
              width: `${rect.value.width * 100}%`,
              height: `${rect.value.height * 100}%`,
              transform: `rotate(${entity && 'rotation' in entity ? entity.rotation : 0}deg)`,
          }
        : undefined,
);

function resolveNearestHandle(fallback: TAnnotationResizeHandle, event: PointerEvent): TAnnotationResizeHandle {
    const root = handlesRef.value;
    if (!root || event.pointerType !== 'touch') {
        return fallback;
    }
    let nearest = fallback;
    let bestDistanceSq = Number.POSITIVE_INFINITY;
    for (const element of root.querySelectorAll<HTMLElement>('[data-pdf-annotation-resize-handle]')) {
        const candidate = element.dataset.pdfAnnotationResizeHandle as TAnnotationResizeHandle | undefined;
        if (!candidate) {
            continue;
        }
        const box = element.getBoundingClientRect();
        if (box.width <= 0 && box.height <= 0) {
            continue;
        }
        const dx = event.clientX - (box.left + box.width / 2);
        const dy = event.clientY - (box.top + box.height / 2);
        const distanceSq = dx * dx + dy * dy;
        if (distanceSq < bestDistanceSq) {
            bestDistanceSq = distanceSq;
            nearest = candidate;
        }
    }
    return nearest;
}

function handlePointerDown(handle: TAnnotationResizeHandle, event: PointerEvent) {
    if (entity?.kind === 'text-box' || entity?.kind === 'placed-image' || entity?.kind === 'shape') {
        emit('resize-start', resolveNearestHandle(handle, event), event);
    }
}
</script>

<style scoped>
.pdf-annotation-selection-handles .pdf-annotation-move-handle,
.pdf-annotation-read-only-notice {
    transform: translate(calc(-50% + var(--pdf-annotation-move-offset-x, 0px)), var(--pdf-annotation-move-offset-y, 0));
}

.pdf-annotation-read-only-notice {
    position: absolute;
    left: 50%;
    bottom: 100%;
    margin: 0 0 var(--app-space-sm);
    padding: var(--app-space-2xs) var(--app-space-sm);
    border: 1px solid var(--app-toolbar-focus-ring);
    border-radius: var(--app-radius-xs);
    background: var(--ui-bg);
    color: var(--ui-text);
    font-size: var(--app-text-size-caption);
    white-space: nowrap;
    pointer-events: none;
}

.pdf-annotation-selection-handle {
    touch-action: none;
}

@media (pointer: coarse) {
    .pdf-annotation-selection-handle::after {
        content: '';
        position: absolute;
        inset: calc(var(--app-space-6xl) * -1);
    }
}
</style>
