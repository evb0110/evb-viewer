<template>
    <div
        ref="editor"
        class="zone-editor-overlay"
        :style="frameStyle"
        tabindex="0"
        role="group"
        :aria-label="t('scanCleanup.zones.editorLabel')"
        @keydown.enter.self.stop.prevent="addZoneByKey"
        @keydown.delete.stop.prevent="deleteSelectedZone"
        @keydown.esc.stop.prevent="cancelDrag"
        @pointermove="updateDrag"
        @pointerup="finishDrag"
        @pointercancel="cancelPointerDrag"
        @lostpointercapture="cancelPointerDrag"
    >
        <svg
            class="zone-editor-polygons"
            viewBox="0 0 1 1"
            preserveAspectRatio="none"
            @pointerdown.stop="startDrawing"
        >
            <polygon
                v-for="zone in renderedZones"
                :key="zone.id"
                class="zone-editor-polygon"
                :class="[`is-${zone.selection.kind}`, { 'is-selected': isSelected(zone.selection) }]"
                :points="polygonPoints(zone.polygon)"
                vector-effect="non-scaling-stroke"
                tabindex="0"
                role="button"
                :aria-label="
                    t('scanCleanup.zones.zoneLabel', {
                        number: zone.selection.index + 1,
                        kind: t(`scanCleanup.zones.${zone.selection.kind}`),
                    })
                "
                :aria-pressed="isSelected(zone.selection)"
                @focus="!disabled && emit('update:selected', zone.selection)"
                @pointerdown.stop="startMoving($event, zone.selection, zone.polygon)"
            />
            <polygon
                v-if="draft?.kind === 'drawing' && draft.polygon"
                class="zone-editor-polygon is-draft"
                :class="`is-${zoneKind}`"
                :points="polygonPoints(draft.polygon)"
                vector-effect="non-scaling-stroke"
            />
        </svg>

        <template v-if="selectedBounds">
            <button
                v-for="handle in handles"
                :key="handle"
                type="button"
                class="zone-editor-handle"
                :class="`is-${handle}`"
                :style="handleStyle(handle)"
                :aria-label="
                    t('scanCleanup.zones.resizeHandle', {
                        direction: t(`scanCleanup.preview.resizeDirections.${handle}`),
                    })
                "
                @pointerdown.stop="startResizing($event, handle)"
                @keydown="resizeByKey($event, handle)"
            />
            <AppButton
                class="zone-editor-delete"
                type="button"
                color="error"
                variant="solid"
                size="xs"
                square
                icon="i-ph-trash"
                :style="deleteStyle"
                :aria-label="t('scanCleanup.zones.delete')"
                @pointerdown.stop
                @click.stop="deleteSelectedZone"
            />
        </template>
    </div>
</template>

<script setup lang="ts">
import type {
    IScanCleanupManualZones,
    IScanCleanupNormalizedZonePolygon,
    TScanCleanupPageRotation,
} from '@contracts/scan-cleanup/electronApiScanCleanup';
import type { CSSProperties } from 'vue';
import { SCAN_CLEANUP_INPUT_MAX_ZONES_PER_PAGE } from '@contracts/scan-cleanup/inputLimits';
import {
    cloneScanCleanupZonePolygon,
    createScanCleanupRectangleZone,
    moveScanCleanupZonePolygon,
    previewPxToNormalizedZonePoint,
    resizeScanCleanupZonePolygon,
    resolveScanCleanupZoneBounds,
    type IScanCleanupZonePreviewFrame,
    type IScanCleanupZoneSelection,
    type TScanCleanupZoneCorner,
    type TScanCleanupZoneKind,
} from '@app/modules/scan-cleanup/geometry/zoneGeometry';

interface IDrawingZoneDrag {
    kind: 'drawing';
    pointerId: number;
    polygon: IScanCleanupNormalizedZonePolygon | null;
    start: ReturnType<typeof previewPxToNormalizedZonePoint>;
}

interface IMovingZoneDrag {
    kind: 'moving';
    original: IScanCleanupNormalizedZonePolygon;
    pointerId: number;
    polygon: IScanCleanupNormalizedZonePolygon;
    selection: IScanCleanupZoneSelection;
    start: ReturnType<typeof previewPxToNormalizedZonePoint>;
}

interface IResizingZoneDrag {
    corner: TScanCleanupZoneCorner;
    kind: 'resizing';
    original: IScanCleanupNormalizedZonePolygon;
    pointerId: number;
    polygon: IScanCleanupNormalizedZonePolygon;
    selection: IScanCleanupZoneSelection;
}

interface IRenderedZone {
    id: string;
    polygon: IScanCleanupNormalizedZonePolygon;
    selection: IScanCleanupZoneSelection;
}

interface ITrackedZone {
    id: string;
    signature: string;
}

type TZoneDrag = IDrawingZoneDrag | IMovingZoneDrag | IResizingZoneDrag;

const {
    disabled = false,
    frame,
    manualZones,
    rotationDegrees,
    selected,
    zoneKind,
} = defineProps<{
    disabled?: boolean;
    frame: IScanCleanupZonePreviewFrame;
    manualZones?: IScanCleanupManualZones | undefined;
    rotationDegrees: TScanCleanupPageRotation;
    selected: IScanCleanupZoneSelection | null;
    zoneKind: TScanCleanupZoneKind;
}>();
const emit = defineEmits<{
    'update:manualZones': [value: IScanCleanupManualZones];
    'update:selected': [value: IScanCleanupZoneSelection | null];
}>();
const { t } = useTypedI18n();
const editor = useTemplateRef<HTMLElement>('editor');
const draft = shallowRef<TZoneDrag | null>(null);
const handles: readonly TScanCleanupZoneCorner[] = ['nw', 'ne', 'se', 'sw'];
const frameStyle = computed<CSSProperties>(() => ({
    height: `${frame.height}px`,
    left: `${frame.left}px`,
    top: `${frame.top}px`,
    width: `${frame.width}px`,
}));
const zones = computed<IScanCleanupManualZones>(
    () =>
        manualZones ?? {
            picture: [],
            fill: [],
        },
);

let nextZoneKeyId = 0;
let pendingDeletedZone: IScanCleanupZoneSelection | null = null;

function createZoneId(kind: TScanCleanupZoneKind) {
    nextZoneKeyId += 1;
    return `${kind}-${nextZoneKeyId}`;
}

function zonePolygonSignature(polygon: IScanCleanupNormalizedZonePolygon) {
    return `${polygon.rotationDegrees}:${polygon.points.map((point) => `${point.xNormalized},${point.yNormalized}`).join(';')}`;
}

function reconcileTrackedZones(
    kind: TScanCleanupZoneKind,
    signatures: readonly string[],
    previous: readonly ITrackedZone[],
    pendingDeletedIndex: number | null,
): ITrackedZone[] {
    if (
        pendingDeletedIndex !== null &&
        pendingDeletedIndex >= 0 &&
        pendingDeletedIndex < previous.length &&
        signatures.length === previous.length - 1
    ) {
        const remaining = previous.filter((_, index) => index !== pendingDeletedIndex);
        return signatures.map((signature, index) => ({
            id: remaining[index]?.id ?? createZoneId(kind),
            signature,
        }));
    }
    if (signatures.length === previous.length) {
        return signatures.map((signature, index) => ({
            id: previous[index]?.id ?? createZoneId(kind),
            signature,
        }));
    }
    // Equal zones keep their order: the first unclaimed one is matched first.
    const unclaimed = new Map<string, string[]>();
    for (const { id, signature } of previous.toReversed()) {
        const ids = unclaimed.get(signature);
        if (ids) {
            ids.push(id);
        } else {
            unclaimed.set(signature, [id]);
        }
    }
    return signatures.map((signature) => ({
        id: unclaimed.get(signature)?.pop() ?? createZoneId(kind),
        signature,
    }));
}

const zoneSignatures = computed(() => ({
    picture: zones.value.picture.map((zone) => `${zone.layer}:${zonePolygonSignature(zone.polygon)}`),
    fill: zones.value.fill.map(zonePolygonSignature),
}));

const trackedZones = shallowRef<Record<TScanCleanupZoneKind, ITrackedZone[]>>({
    picture: [],
    fill: [],
});

watch(
    zoneSignatures,
    (signatures) => {
        const deletion = pendingDeletedZone;
        pendingDeletedZone = null;
        const previous = trackedZones.value;
        trackedZones.value = {
            picture: reconcileTrackedZones(
                'picture',
                signatures.picture,
                previous.picture,
                deletion?.kind === 'picture' ? deletion.index : null,
            ),
            fill: reconcileTrackedZones('fill', signatures.fill, previous.fill, deletion?.kind === 'fill' ? deletion.index : null),
        };
    },
    { immediate: true },
);

const zoneIdsByKind = computed<Record<TScanCleanupZoneKind, string[]>>(() => ({
    picture: trackedZones.value.picture.map((entry) => entry.id),
    fill: trackedZones.value.fill.map((entry) => entry.id),
}));

const renderedZones = computed<IRenderedZone[]>(() => {
    const pictureIds = zoneIdsByKind.value.picture;
    const fillIds = zoneIdsByKind.value.fill;
    const picture = zones.value.picture.map((zone, index): IRenderedZone => ({
        id: pictureIds[index] ?? `picture-${index}`,
        polygon:
            draftPolygon({
                kind: 'picture',
                index,
            }) ?? zone.polygon,
        selection: {
            kind: 'picture',
            index,
        },
    }));
    const fill = zones.value.fill.map((polygon, index): IRenderedZone => ({
        id: fillIds[index] ?? `fill-${index}`,
        polygon:
            draftPolygon({
                kind: 'fill',
                index,
            }) ?? polygon,
        selection: {
            kind: 'fill',
            index,
        },
    }));
    return [...picture, ...fill];
});
const selectedPolygon = computed(() => {
    if (!selected) {
        return null;
    }
    return renderedZones.value.find((zone) => isSelected(zone.selection))?.polygon ?? null;
});
const selectedBounds = computed(() => (selectedPolygon.value ? resolveScanCleanupZoneBounds(selectedPolygon.value) : null));
const deleteStyle = computed<CSSProperties>(() =>
    selectedBounds.value
        ? {
              left: `${selectedBounds.value.right * 100}%`,
              top: `${selectedBounds.value.top * 100}%`,
          }
        : {},
);

function sameSelection(left: IScanCleanupZoneSelection, right: IScanCleanupZoneSelection) {
    return left.kind === right.kind && left.index === right.index;
}

function isSelected(selection: IScanCleanupZoneSelection) {
    return selected !== null && sameSelection(selection, selected);
}

function draftPolygon(selection: IScanCleanupZoneSelection) {
    const current = draft.value;
    if (!current || current.kind === 'drawing' || !sameSelection(current.selection, selection)) {
        return null;
    }
    return current.polygon;
}

function polygonPoints(polygon: IScanCleanupNormalizedZonePolygon) {
    return polygon.points.map((point) => `${point.xNormalized},${point.yNormalized}`).join(' ');
}

function pointFromEvent(event: PointerEvent) {
    const rect = editor.value?.getBoundingClientRect();
    return previewPxToNormalizedZonePoint(
        {
            xPx: event.clientX,
            yPx: event.clientY,
        },
        rect
            ? {
                  height: rect.height,
                  left: rect.left,
                  top: rect.top,
                  width: rect.width,
              }
            : frame,
    );
}

function capturePointer(event: PointerEvent) {
    if (disabled || draft.value !== null || event.button !== 0 || !editor.value) {
        return false;
    }
    editor.value.focus();
    editor.value.setPointerCapture(event.pointerId);
    return true;
}

function canAddZone() {
    return zones.value.picture.length + zones.value.fill.length < SCAN_CLEANUP_INPUT_MAX_ZONES_PER_PAGE;
}

function startDrawing(event: PointerEvent) {
    if (!canAddZone() || !capturePointer(event)) {
        return;
    }
    const start = pointFromEvent(event);
    emit('update:selected', null);
    draft.value = {
        kind: 'drawing',
        pointerId: event.pointerId,
        polygon: null,
        start,
    };
}

function startMoving(event: PointerEvent, selection: IScanCleanupZoneSelection, polygon: IScanCleanupNormalizedZonePolygon) {
    if (!capturePointer(event)) {
        return;
    }
    emit('update:selected', selection);
    draft.value = {
        kind: 'moving',
        original: cloneScanCleanupZonePolygon(polygon),
        pointerId: event.pointerId,
        polygon: cloneScanCleanupZonePolygon(polygon),
        selection,
        start: pointFromEvent(event),
    };
}

function startResizing(event: PointerEvent, corner: TScanCleanupZoneCorner) {
    if (!selected || !selectedPolygon.value || !capturePointer(event)) {
        return;
    }
    draft.value = {
        corner,
        kind: 'resizing',
        original: cloneScanCleanupZonePolygon(selectedPolygon.value),
        pointerId: event.pointerId,
        polygon: cloneScanCleanupZonePolygon(selectedPolygon.value),
        selection: selected,
    };
}

function updateDrag(event: PointerEvent) {
    const current = draft.value;
    if (!current || current.pointerId !== event.pointerId) {
        return;
    }
    const point = pointFromEvent(event);
    if (current.kind === 'drawing') {
        current.polygon = createScanCleanupRectangleZone(current.start, point, rotationDegrees, 0);
    } else if (current.kind === 'moving') {
        current.polygon = moveScanCleanupZonePolygon(
            current.original,
            point.xNormalized - current.start.xNormalized,
            point.yNormalized - current.start.yNormalized,
        );
    } else {
        current.polygon = resizeScanCleanupZonePolygon(current.original, current.corner, point);
    }
    draft.value = { ...current };
}

function cloneZones() {
    return {
        picture: zones.value.picture.map((zone) => ({
            layer: zone.layer,
            polygon: cloneScanCleanupZonePolygon(zone.polygon),
        })),
        fill: zones.value.fill.map(cloneScanCleanupZonePolygon),
    };
}

function replaceZone(next: IScanCleanupManualZones, selection: IScanCleanupZoneSelection, polygon: IScanCleanupNormalizedZonePolygon) {
    if (selection.kind === 'picture') {
        const current = next.picture[selection.index];
        if (current) {
            next.picture[selection.index] = {
                ...current,
                polygon,
            };
        }
    } else if (next.fill[selection.index]) {
        next.fill[selection.index] = polygon;
    }
}

function samePolygon(left: IScanCleanupNormalizedZonePolygon, right: IScanCleanupNormalizedZonePolygon) {
    return (
        left.rotationDegrees === right.rotationDegrees &&
        left.points.length === right.points.length &&
        left.points.every((point, index) => {
            const other = right.points[index];
            if (!other) {
                return false;
            }
            return point.xNormalized === other.xNormalized && point.yNormalized === other.yNormalized;
        })
    );
}

// Arrow keys move the focused corner by 1% of the frame, 5% with Shift, as
// the content box's corners do; each step is one edit.
function resizeByKey(event: KeyboardEvent, corner: TScanCleanupZoneCorner) {
    const polygon = selectedPolygon.value;
    const bounds = selectedBounds.value;
    const [dx, dy] =
        {
            ArrowLeft: [-1, 0],
            ArrowRight: [1, 0],
            ArrowUp: [0, -1],
            ArrowDown: [0, 1],
        }[event.key] ?? [];
    if (disabled || !selected || !polygon || !bounds || dx === undefined || dy === undefined) {
        return;
    }
    event.preventDefault();
    event.stopPropagation();
    const step = event.shiftKey ? 0.05 : 0.01;
    const resized = resizeScanCleanupZonePolygon(polygon, corner, {
        xNormalized: (corner.includes('w') ? bounds.left : bounds.right) + dx * step,
        yNormalized: (corner.includes('n') ? bounds.top : bounds.bottom) + dy * step,
    });
    if (samePolygon(polygon, resized)) {
        return;
    }
    const next = cloneZones();
    replaceZone(next, selected, resized);
    pendingDeletedZone = null;
    emit('update:manualZones', next);
}

function addZone(polygon: IScanCleanupNormalizedZonePolygon | null) {
    if (!polygon || !canAddZone()) {
        return;
    }
    const next = cloneZones();
    const selection: IScanCleanupZoneSelection = { kind: zoneKind, index: next[zoneKind].length };
    if (zoneKind === 'picture') {
        next.picture.push({ layer: 'painter2', polygon });
    } else {
        next.fill.push(polygon);
    }
    pendingDeletedZone = null;
    emit('update:manualZones', next);
    emit('update:selected', selection);
}

// Without a pointer a zone starts in the middle of the page; its corners then move by arrow key.
function addZoneByKey() {
    if (disabled || draft.value !== null) {
        return;
    }
    addZone(
        createScanCleanupRectangleZone({ xNormalized: 0.25, yNormalized: 0.25 }, { xNormalized: 0.75, yNormalized: 0.75 }, rotationDegrees),
    );
}

function finishDrag(event: PointerEvent) {
    const current = draft.value;
    if (!current || current.pointerId !== event.pointerId) {
        return;
    }
    if (current.kind === 'drawing') {
        addZone(createScanCleanupRectangleZone(current.start, pointFromEvent(event), rotationDegrees));
    } else {
        // The release position is the gesture's end, as for drawing and the
        // shared drag transaction, not whichever move event arrived last.
        updateDrag(event);
        if (!samePolygon(current.original, current.polygon)) {
            const next = cloneZones();
            replaceZone(next, current.selection, current.polygon);
            pendingDeletedZone = null;
            emit('update:manualZones', next);
        }
    }
    releasePointer(current.pointerId);
    draft.value = null;
}

function releasePointer(pointerId: number) {
    if (editor.value?.hasPointerCapture(pointerId)) {
        editor.value.releasePointerCapture(pointerId);
    }
}

function cancelPointerDrag(event: PointerEvent) {
    if (draft.value?.pointerId === event.pointerId) {
        cancelDrag();
    }
}

function cancelDrag() {
    if (draft.value) {
        releasePointer(draft.value.pointerId);
    }
    draft.value = null;
}

function deleteSelectedZone() {
    if (!selected) {
        return;
    }
    const next = cloneZones();
    if (selected.kind === 'picture') {
        next.picture.splice(selected.index, 1);
    } else {
        next.fill.splice(selected.index, 1);
    }
    pendingDeletedZone = { ...selected };
    emit('update:manualZones', next);
    emit('update:selected', null);
}

function handleStyle(corner: TScanCleanupZoneCorner): CSSProperties {
    const bounds = selectedBounds.value;
    if (!bounds) {
        return {};
    }
    return {
        left: `${corner.includes('w') ? bounds.left * 100 : bounds.right * 100}%`,
        top: `${corner.includes('n') ? bounds.top * 100 : bounds.bottom * 100}%`,
    };
}

watch([() => rotationDegrees, () => disabled], ([nextRotationDegrees, isDisabled], [previousRotationDegrees]) => {
    const rotationChanged = nextRotationDegrees !== previousRotationDegrees;
    if (rotationChanged || isDisabled) {
        cancelDrag();
    }
    if (rotationChanged) {
        emit('update:selected', null);
    }
});
</script>

<style scoped>
.zone-editor-overlay {
    --app-scan-zone-active-stroke-width: calc(var(--app-hairline-height) * 2);
    --app-scan-zone-dash-array: var(--app-space-3xl) var(--app-space-sm);
    --app-scan-zone-overlay-opacity: 14%;
}

.zone-editor-overlay {
    position: absolute;
    z-index: var(--app-z-local-overlay);
    box-sizing: border-box;
    overflow: visible;
    outline: none;
    pointer-events: auto;
    touch-action: none;
}

.zone-editor-overlay:focus-visible {
    outline: var(--app-hairline-height) solid var(--app-primary);
    outline-offset: var(--app-space-xs);
}

.zone-editor-polygons {
    display: block;
    width: 100%;
    height: 100%;
    overflow: visible;
    cursor: crosshair;
}

.zone-editor-polygon {
    outline: none;
    stroke-width: var(--app-hairline-height);
    cursor: move;
    pointer-events: all;
}

.zone-editor-polygon.is-picture {
    fill: color-mix(in srgb, var(--app-primary) var(--app-scan-zone-overlay-opacity), transparent);
    stroke: var(--app-primary);
}

.zone-editor-polygon.is-fill {
    fill: color-mix(in srgb, var(--app-warning) var(--app-scan-zone-overlay-opacity), transparent);
    stroke: var(--app-warning);
}

.zone-editor-polygon.is-selected,
.zone-editor-polygon.is-draft,
.zone-editor-polygon:focus-visible {
    stroke-width: var(--app-scan-zone-active-stroke-width);
}

.zone-editor-polygon.is-draft,
.zone-editor-polygon:focus-visible {
    stroke-dasharray: var(--app-scan-zone-dash-array);
}

.zone-editor-polygon.is-draft {
    pointer-events: none;
}

.zone-editor-handle {
    position: absolute;
    z-index: var(--app-z-local-overlay);
    width: var(--app-space-9xl);
    height: var(--app-space-9xl);
    padding: 0;
    border: var(--app-hairline-height) solid var(--app-primary);
    border-radius: var(--app-radius-xs);
    background: var(--app-bg);
    box-shadow: var(--app-shadow-sm);
    pointer-events: auto;
    touch-action: none;
    transform: translate(-50%, -50%);
}

@media (pointer: coarse) {
    .zone-editor-handle {
        width: var(--app-compact-touch-target);
        height: var(--app-compact-touch-target);
        border: 0;
        border-radius: 0;
        background: transparent;
        box-shadow: none;
    }

    .zone-editor-handle::after {
        position: absolute;
        width: var(--app-space-9xl);
        height: var(--app-space-9xl);
        border: var(--app-hairline-height) solid var(--app-primary);
        border-radius: var(--app-radius-xs);
        background: var(--app-bg);
        box-shadow: var(--app-shadow-sm);
        content: '';
        transform: translate(-50%, -50%);
    }

    .zone-editor-handle.is-nw {
        transform: translate(calc(-100% + var(--app-space-3xl)), calc(-100% + var(--app-space-3xl)));
    }

    .zone-editor-handle.is-nw::after {
        inset: calc(100% - var(--app-space-3xl)) auto auto calc(100% - var(--app-space-3xl));
    }

    .zone-editor-handle.is-ne {
        transform: translate(calc(-1 * var(--app-space-3xl)), calc(-100% + var(--app-space-3xl)));
    }

    .zone-editor-handle.is-ne::after {
        inset: calc(100% - var(--app-space-3xl)) auto auto var(--app-space-3xl);
    }

    .zone-editor-handle.is-se {
        transform: translate(calc(-1 * var(--app-space-3xl)), calc(-1 * var(--app-space-3xl)));
    }

    .zone-editor-handle.is-se::after {
        inset: var(--app-space-3xl) auto auto var(--app-space-3xl);
    }

    .zone-editor-handle.is-sw {
        transform: translate(calc(-100% + var(--app-space-3xl)), calc(-1 * var(--app-space-3xl)));
    }

    .zone-editor-handle.is-sw::after {
        inset: var(--app-space-3xl) auto auto calc(100% - var(--app-space-3xl));
    }
}

.zone-editor-handle.is-nw,
.zone-editor-handle.is-se {
    cursor: nwse-resize;
}

.zone-editor-handle.is-ne,
.zone-editor-handle.is-sw {
    cursor: nesw-resize;
}

.zone-editor-delete {
    position: absolute;
    z-index: calc(var(--app-z-local-overlay) + 1);
    pointer-events: auto;
    transform: translate(calc(-100% - var(--app-space-sm)), calc(-100% - var(--app-space-sm)));
}

@media (forced-colors: active) {
    .zone-editor-polygon:focus-visible {
        stroke: Highlight;
    }
}
</style>
