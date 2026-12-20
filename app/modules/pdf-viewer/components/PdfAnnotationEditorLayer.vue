<template>
    <div
        ref="layerRef"
        class="pdf-annotation-editor-layer"
        :class="{ 'is-interactive': isInteractive, 'is-text-selecting': pointerGesture.isTextSelecting.value }"
        :style="{ touchAction: pointerGesture.textSelectionTouchAction.value, zIndex: 'auto' }"
        data-pdf-annotation-editor-surface
        :data-view-rotation="viewRotation"
        :data-pdf-annotation-editor-ready="editorReady ? 'true' : undefined"
        tabindex="0"
        @mousedown.stop
        @pointerdown.stop="handleSurfacePointerDown"
        @pointermove="handlePointerMove"
        @pointerup="handlePointerUp"
        @pointercancel="handlePointerCancel"
        @pointerleave="handlePointerLeave"
        @lostpointercapture="handleLostPointerCapture"
        @click.stop="handleSurfaceClick"
        @contextmenu="handleSurfaceContextMenu"
        @dblclick.stop="handleSurfaceDblClick"
        @keydown.capture="clearClickSuppression"
        @keydown="keyboardCommands.handleKeydown"
    >
        <div
            v-if="isPlacementTool"
            class="pdf-annotation-editor-surface__background"
            :data-placement-tool="surface.activeTool.value"
            :style="{ zIndex: 'var(--app-z-pdf-text-layer)' }"
            aria-hidden="true"
        />
        <svg
            v-if="hasHighlightFills"
            :id="highlightFillPlaneId"
            class="pdf-annotation-editor-surface__svg"
            viewBox="0 0 1 1"
            preserveAspectRatio="none"
            :style="{ ...planeStyle, mixBlendMode: 'multiply' }"
            aria-hidden="true"
        />
        <svg
            class="pdf-annotation-editor-surface__svg"
            viewBox="0 0 1 1"
            preserveAspectRatio="none"
            :style="planeStyle"
            aria-hidden="true"
        >
            <PdfTextMarkupAnnotation
                v-for="row in textMarkupRows"
                :key="row.entity.identity.id"
                :page-rotation="pageRotation"
                :entity="row.entity"
                :highlight-paint-quads="row.highlightPaintQuads"
                :original-appearance="row.originalAppearance"
                :highlight-fill-target="`#${highlightFillPlaneId}`"
                :selected="isSelected(row.entity.identity.id)"
                :page-size="pageDimensions"
            />
            <PdfShapeAnnotation
                v-for="row in shapeRows"
                :key="row.entity.identity.id"
                :class="{ 'is-erasing': erasingIds.has(row.entity.identity.id) }"
                :entity="row.entity"
                :original-appearance="row.originalAppearance"
                :selected="isSelected(row.entity.identity.id)"
                :page-size="pageDimensions"
            />
            <PdfShapeAnnotation
                v-if="shapeDraftEntity"
                :entity="shapeDraftEntity"
                :page-size="pageDimensions"
                :selected="false"
            />
        </svg>
        <div
            ref="htmlPlaneRef"
            class="pdf-annotation-editor-surface__html"
            :style="planeStyle"
        >
            <PdfTextBoxAnnotation
                v-for="entity in htmlEntities.textBoxes"
                :key="entity.identity.id"
                :ref="(element) => setTextBoxRef(entity.identity.id, element)"
                :entity="entity"
                :selected="isSelected(entity.identity.id)"
                :editing="editingId === entity.identity.id"
                :original-appearance="surface.isOriginalAppearance(entity)"
                :native-appearance="surface.isNativeTextBoxAppearance(entity)"
                :recovered-draft-text="surface.getTextBoxDraftText(entity.identity.id)"
                :recovered-draft-rect="surface.getTextBoxDraftRect(entity.identity.id)"
                :caret-point="surface.textEditPoint.value"
                :auto-size-draft="autoSizeTextBoxIds.has(entity.identity.id)"
                :display-rect="displayRectFor(entity)"
                :display-font-size="displayFontSizeFor(entity)"
                :commit-draft="(draft) => commitTextBox(entity.identity.id, draft)"
                @pointer-down="handleEntityPointerDown(entity, $event)"
                @edit="beginTextBoxEdit(entity.identity.id, $event)"
                @draft-change="surface.setTextBoxDraftPending(entity.identity.id, $event)"
            />
            <PdfNoteAnnotation
                v-for="entity in htmlEntities.notes"
                :key="entity.identity.id"
                :entity="entity"
                :selected="isSelected(entity.identity.id)"
                :transient-rects="transientRects"
                @pointer-down="handleEntityPointerDown(entity, $event)"
                @activate="handleNoteActivate(entity)"
            />
            <PdfStampAnnotation
                v-for="entity in htmlEntities.stamps"
                :key="entity.identity.id"
                :entity="entity"
                :original-appearance="surface.isOriginalAppearance(entity)"
                :selected="isSelected(entity.identity.id)"
                :display-rect="displayRectFor(entity)"
            />
            <div
                v-if="textPlacementPreviewStyle"
                class="pdf-annotation-editor-text-box-preview"
                :style="textPlacementPreviewStyle"
                aria-hidden="true"
            />
            <PdfAnnotationSelectionHandles
                :entity="selectedEntity"
                :display-rect="selectedDisplayRect"
                :view-rotation="viewRotation"
                @resize-start="handleResizeStart"
                @move-start="handleSelectionMoveStart"
            />
        </div>
        <div
            v-show="penCursor !== null"
            ref="penCursorRef"
            class="pdf-annotation-editor-pen-cursor"
            :class="{ 'is-eraser': penCursor === 'eraser' }"
            :style="penCursorStyle"
            data-pen-cursor
            aria-hidden="true"
        />
        <TooltipRoot
            v-if="htmlEntities.notes.length > 0"
            :delay-duration="200"
        >
            <PdfNoteTooltip
                :container="htmlPlaneRef"
                :notes="pageEntities.notesById"
                :selected-ids="surface.selectedIds.value"
            />
        </TooltipRoot>
    </div>
</template>

<script setup lang="ts">
import type { ComponentPublicInstance } from 'vue';
import { useEventListener } from '@vueuse/core';
import { TooltipRoot } from 'reka-ui';
import { assertNever } from '@contracts/assertNever';
import { requirePageIndex } from '@contracts/pageNumbers';
import { asAnnotationId } from '@app/modules/pdf-viewer/engine/annotations/domain/annotationEntity';
import type {
    AnnotationId,
    IPlacedImageEntity,
    AnnotationEntity,
    INoteEntity,
    IShapeEntity,
    ITextBoxEntity,
    ITextMarkupEntity,
} from '@app/modules/pdf-viewer/engine/annotations/domain/annotationEntity';
import { parseEpochMs } from '@contracts/timestamps';
import {
    annotationEditorSurfaceKey,
    type IAnnotationEditorSurface,
} from '@app/modules/pdf-viewer/runtime/annotations/usePdfAnnotationEditorSurface';
import PdfAnnotationSelectionHandles from '@app/modules/pdf-viewer/components/PdfAnnotationSelectionHandles.vue';
import PdfNoteAnnotation from '@app/modules/pdf-viewer/components/PdfNoteAnnotation.vue';
import PdfNoteTooltip from '@app/modules/pdf-viewer/components/PdfNoteTooltip.vue';
import PdfShapeAnnotation from '@app/modules/pdf-viewer/components/PdfShapeAnnotation.vue';
import PdfStampAnnotation from '@app/modules/pdf-viewer/components/PdfStampAnnotation.vue';
import { resizeTextAnnotation } from '@app/modules/pdf-viewer/engine/annotation-editor-geometry/resizeTextAnnotation';
import PdfTextBoxAnnotation from '@app/modules/pdf-viewer/components/PdfTextBoxAnnotation.vue';
import PdfTextMarkupAnnotation from '@app/modules/pdf-viewer/components/PdfTextMarkupAnnotation.vue';
import {
    annotationRectsEqual,
    transformShapeToRect,
    annotationPageDimensions,
    rotateAnnotationPoint,
    unrotateAnnotationPlacementRect,
    rotateAnnotationPointAround,
    annotationRectContainsPoint,
    createDefaultTextBoxRect,
    type IAnnotationEditorPoint,
    type TAnnotationResizeHandle,
} from '@app/modules/pdf-viewer/engine/annotation-editor-geometry/annotationEditorGeometry';
import { markerRectFromPoint } from '@app/modules/pdf-viewer/engine/annotations/pdf-page-point-resolver/markerRectFromPoint';
import { useAnnotationCreationTools } from '@app/modules/pdf-viewer/annotations/editor/useAnnotationCreationTools';
import { isReleasedPointerCapture } from '@app/modules/pdf-viewer/annotations/editor/isReleasedPointerCapture';
import {
    annotationInkSamples,
    rectForMovableEntity,
    useAnnotationPointerGesture,
} from '@app/modules/pdf-viewer/annotations/editor/useAnnotationPointerGesture';
import { useAnnotationKeyboardCommands } from '@app/modules/pdf-viewer/annotations/editor/useAnnotationKeyboardCommands';
import type { IAnnotationMarkerRect, IShapeAnnotation, TAnnotationTool } from '@app/types/annotations';
import { isPlacementTool as isPlacementAnnotationTool, isShapeTool } from '@app/modules/pdf-viewer/engine/annotations/annotationRules';
import { BrowserLogger } from '@app/utils/browserLogger';
import { ensureTouchContextMenuTracking, isTouchContextMenuEvent } from '@app/utils/touchContextMenu';
import { createRafCoalescedCallback } from '@app/utils/createRafCoalescedCallback';
import type { IShapeDrawing } from '@app/modules/pdf-viewer/tools/annotationShapeDrawing';
import { shapesTouchedByEraser } from '@app/modules/pdf-viewer/tools/annotationEraser';
import { toPdfScaledCssLength } from '@app/modules/pdf-viewer/engine/pdf-page-scale/pdfPageScale';
import { DEFAULT_ANNOTATION_SETTINGS } from '@app/constants/annotationDefaults';

const { pageIndex, equalizePageWidths = false } = defineProps<{
    pageIndex: number;
    equalizePageWidths?: boolean;
}>();

const injectedSurface = inject<IAnnotationEditorSurface>(annotationEditorSurfaceKey);
if (!injectedSurface) {
    throw new Error('PdfAnnotationEditorLayer requires an annotation editor surface');
}
const surface: IAnnotationEditorSurface = injectedSurface;
const layerRef = useTemplateRef<HTMLElement>('layerRef');
const htmlPlaneRef = useTemplateRef<HTMLElement>('htmlPlaneRef');
const highlightFillPlaneId = useId();
const editorReady = ref(false);
const editingId = surface.editingId;
const pageGeometry = computed(() => surface.getPageGeometry(pageIndex));
const pageRotation = computed(() => pageGeometry.value?.rotation ?? 0);
const pageDimensions = computed(() => annotationPageDimensions(pageGeometry.value?.pageView, pageRotation.value));
const viewRotation = computed(() => pageGeometry.value?.viewRotation ?? 0);
const planeStyle = computed(() => {
    const swapped = viewRotation.value === 90 || viewRotation.value === 270;
    const page = pageDimensions.value;
    return {
        zIndex: 'var(--app-z-pdf-annotation-editor-layer)',
        left: '50%',
        top: '50%',
        width: swapped ? `${(page.width / page.height) * 100}%` : '100%',
        height: swapped ? `${(page.height / page.width) * 100}%` : '100%',
        transform: `translate(-50%, -50%) rotate(${viewRotation.value}deg)`,
        '--annotation-view-rotation': `${viewRotation.value}deg`,
    };
});
const creatingTool = ref<Extract<TAnnotationTool, 'text' | 'note' | 'draw' | 'rectangle' | 'circle' | 'line' | 'arrow'> | null>(null);
// The pointer gesture owns the drawing; `shapeDraft` is only what the preview
// shows. Pointer samples extend the drawing at input rate, and the preview
// reads it at most once per animation frame.
let shapeDrawing: IShapeDrawing | null = null;
const shapeDraft = shallowRef<IShapeAnnotation | null>(null);
const shapeDraftFrame = createRafCoalescedCallback(() => {
    shapeDraft.value = shapeDrawing?.shape() ?? null;
});
function endShapeDrawing() {
    const drawing = shapeDrawing;
    shapeDrawing = null;
    shapeDraftFrame.cancel();
    shapeDraft.value = null;
    return drawing;
}
const newTextBoxIds = new Set<AnnotationId>();
const autoSizeTextBoxIds = reactive(new Set<AnnotationId>());
interface IPdfTextBoxAnnotationExpose {
    commitDraft: () => void | Promise<void>;
    getDraftRect: () => IAnnotationMarkerRect;
    readonly pendingCompletion: Promise<void> | null;
    fitRectToContent?: (rect: IAnnotationMarkerRect, handle?: TAnnotationResizeHandle, fontSize?: number) => IAnnotationMarkerRect | null;
}
const textBoxRefs = shallowReactive(new Map<AnnotationId, IPdfTextBoxAnnotationExpose>());
let suppressNextClick = false;
let capturedPointerId: number | null = null;
// The text the current selection drag selected, which canceling it takes back.
let hasGestureSelectedText = false;
let capturedClickAnnotationId: AnnotationId | null = null;

// Pen tablet mode. The eraser end of a pen presses button 5; a side button
// held on the pen presses button 2, which erases while a drawing tool is on.
const PEN_ERASER_BUTTON = 5;
const PEN_ERASER_BUTTONS_MASK = 32;
const PEN_BARREL_BUTTON = 2;
const ERASER_RADIUS_PX = 8;
type TPenCursor = 'brush' | 'eraser';
interface IEraserStroke {
    pointerId: number;
    last: IAnnotationEditorPoint;
}
let eraserStroke: IEraserStroke | null = null;
// The shapes the current eraser stroke has touched, faded until it lifts.
const erasingIds = shallowRef<ReadonlySet<AnnotationId>>(new Set());
// A side button the tablet driver reports as a right click also opens a
// context menu; the press that erased owns it.
let suppressPenContextMenu = false;
const penCursor = ref<TPenCursor | null>(null);
const penCursorRef = useTemplateRef<HTMLElement>('penCursorRef');
const penCursorStyle = computed(() => {
    const settings = surface.settings.value ?? DEFAULT_ANNOTATION_SETTINGS;
    return {
        '--pen-cursor-size':
            penCursor.value === 'eraser' ? `${ERASER_RADIUS_PX * 2}px` : `max(4px, ${toPdfScaledCssLength(settings.inkThickness)})`,
        '--pen-cursor-color': settings.inkColor,
        zIndex: 'var(--app-z-pdf-annotation-editor-layer)',
    };
});

const stopPageInteractionWatch = watch(
    [editorReady, () => pageIndex],
    ([ready, currentPageIndex], _previous, onCleanup) => {
        if (!ready) {
            return;
        }
        onCleanup(
            surface.registerPageInteraction(currentPageIndex, {
                commitTextDraft: commitActiveTextBoxDraftForSave,
                get pendingTextCompletion() {
                    return editingId.value === null ? null : (textBoxRefs.get(editingId.value)?.pendingCompletion ?? null);
                },
                cancelTextDraft: () => {
                    if (editingId.value !== null) {
                        void commitTextBox(editingId.value).catch((error) =>
                            BrowserLogger.debug('annotations', 'Text draft cancellation refused', error),
                        );
                    }
                },
                cancelPointerGesture: cancelPointerGesture,
                focus: focusLayer,
                getTextBoxDraftRect: (annotationId) => textBoxRefs.get(annotationId)?.getDraftRect() ?? null,
                getPaintInput: (entity) =>
                    entity.kind === 'shape'
                        ? shapeForRender(entity)
                        : entity.kind === 'text-markup'
                          ? (textMarkupEntities.value.find((entry) => entry.identity.id === entity.identity.id) ?? entity)
                          : {
                                ...entity,
                                ...(entity.kind === 'note'
                                    ? { position: displayRectFor(entity) ?? entity.position }
                                    : { rect: displayRectFor(entity) ?? entity.rect }),
                                ...(entity.kind === 'text-box' ? { fontSize: displayFontSizeFor(entity) ?? entity.fontSize } : {}),
                            },
                fitTextBox: (entity) => {
                    const fit = textBoxRefs.get(entity.identity.id)?.fitRectToContent;
                    return fit ? fit(entity.rect, undefined, entity.fontSize) : entity.rect;
                },
            }),
        );
    },
    { flush: 'sync' },
);

onMounted(() => {
    editorReady.value = true;
});

const pointerGesture = useAnnotationPointerGesture({
    surface,
    pageIndex: () => pageIndex,
});
const isCreating = computed(() => pointerGesture.isActive.value && pointerGesture.mode.value === 'create');
const draggedAnnotationId = computed(() => pointerGesture.entity?.identity.id ?? null);
watch([viewRotation, () => equalizePageWidths], cancelPointerGesture);

function isSecondTouch(event: PointerEvent) {
    return event.pointerType === 'touch' && !event.isPrimary;
}

// Pointer cancellation alone does not stop the viewport's separate
// TouchEvent pinch handler. Block palm contacts only for the active viewer,
// and only while the pen is down, so normal finger scrolling stays passive.
const penViewport = computed(() =>
    pointerGesture.activePointerType.value === 'pen'
        ? layerRef.value?.closest<HTMLElement>('[data-document-viewer-chassis-viewport]')
        : null,
);
useEventListener(
    penViewport,
    'touchstart',
    (event: TouchEvent) => {
        event.preventDefault();
        event.stopPropagation();
    },
    { capture: true, passive: false },
);

// A second finger makes the touch a pinch, which belongs to the document
// wherever that finger lands, so the edit the first finger began is dropped.
useEventListener(
    'pointerdown',
    (event: PointerEvent) => {
        // A resting palm must not start another mark on an adjacent page
        // or make a second contact cancel the pen as a two-finger pinch.
        if (pointerGesture.activePointerType.value === 'pen' && event.pointerType === 'touch') {
            if (event.target instanceof Node && penViewport.value?.contains(event.target)) {
                event.preventDefault();
                event.stopPropagation();
            }
            return;
        }
        if (event.pointerType === 'pen' && pointerGesture.activePointerType.value === 'touch') {
            cancelPointerGesture();
            return;
        }
        if (isSecondTouch(event) && (pointerGesture.isActive.value || pointerGesture.isTextSelecting.value)) {
            cancelPointerGesture();
        }
    },
    { capture: true },
);

const creationTools = useAnnotationCreationTools({ surface });
const keyboardCommands = useAnnotationKeyboardCommands({
    surface,
    pageView: () => surface.getPageGeometry(pageIndex)?.pageView ?? null,
    pageRotation: () => surface.getPageGeometry(pageIndex)?.rotation ?? 0,
    placeTextBox: (event) => {
        if (event.target !== layerRef.value || surface.activeTool.value !== 'text' || editingId.value !== null || !layerRef.value) {
            return false;
        }
        const layerRect = visibleLayerRect(layerRef.value);
        if (!layerRect || layerRect.width <= 0 || layerRect.height <= 0) {
            return false;
        }
        const point = pointFromVisibleCenter(layerRect);
        const rect = textPlacementRect(point, point, false);
        const created = creationTools.create(
            'text',
            pageIndex,
            rect,
            undefined,
            ((360 - viewRotation.value) % 360) as ITextBoxEntity['rotation'],
        );
        if (!created || created.kind !== 'text-box') {
            return false;
        }
        newTextBoxIds.add(created.identity.id);
        autoSizeTextBoxIds.add(created.identity.id);
        beginTextBoxEdit(created.identity.id);
        return true;
    },
});
const isPlacementTool = computed(() => isPlacementAnnotationTool(surface.activeTool.value));
const isInteractive = computed(
    () =>
        surface.activeTool.value === 'select' ||
        surface.activeTool.value === 'none' ||
        isPlacementTool.value ||
        pointerGesture.isActive.value,
);
const entities = computed(() => surface.getEntitiesForPage(pageIndex));
// The page's entities partitioned in one pass: by kind for the planes that
// draw them, and by id for gesture and selection lookups.
const pageEntities = computed(() => {
    const byId = new Map<AnnotationId, AnnotationEntity>();
    const notesById = new Map<AnnotationId, INoteEntity>();
    const textMarkups: ITextMarkupEntity[] = [];
    const shapes: IShapeEntity[] = [];
    const textBoxes: ITextBoxEntity[] = [];
    const notes: INoteEntity[] = [];
    const stamps: IPlacedImageEntity[] = [];
    for (const entity of entities.value) {
        byId.set(entity.identity.id, entity);
        switch (entity.kind) {
            case 'text-markup':
                textMarkups.push(entity);
                break;
            case 'shape':
                shapes.push(entity);
                break;
            case 'text-box':
                textBoxes.push(entity);
                break;
            case 'note':
                notes.push(entity);
                notesById.set(entity.identity.id, entity);
                break;
            case 'placed-image':
                stamps.push(entity);
                break;
            default:
                assertNever(entity);
        }
    }
    return { byId, notesById, textMarkups, shapes, textBoxes, notes, stamps };
});
const selectedEntity = computed(() => {
    const selectedId = [...surface.selectedIds.value][0];
    return selectedId === undefined ? null : (pageEntities.value.byId.get(selectedId) ?? null);
});
const gestureMoveDelta = computed(() => {
    const draggedId = draggedAnnotationId.value;
    const draggedEntity = draggedId === null ? undefined : pageEntities.value.byId.get(draggedId);
    const anchor = draggedEntity ? rectForMovableEntity(draggedEntity) : null;
    const preview = pointerGesture.previewRect.value;
    return anchor && preview && pointerGesture.mode.value === 'move'
        ? {
              x: preview.left - anchor.left,
              y: preview.top - anchor.top,
              ids: pointerGesture.movingIds.value,
          }
        : null;
});
watch(gestureMoveDelta, (delta) => surface.setSelectionMoveDelta(delta), { flush: 'sync' });
const moveDelta = surface.selectionMoveDelta;
// Only these kinds draw selection handles; a dragged note must not reach the
// layer's own render through them.
const selectedDisplayRect = computed(() => {
    const entity = selectedEntity.value;
    return entity && (entity.kind === 'shape' || entity.kind === 'text-box' || entity.kind === 'placed-image')
        ? displayRectFor(entity)
        : undefined;
});
const isSelected = (id: AnnotationId) => surface.selectedIds.value.has(id);
const baseTextMarkupEntities = computed(() => pageEntities.value.textMarkups);
function movesKind(delta: NonNullable<typeof moveDelta.value>, kind: AnnotationEntity['kind']) {
    const byId = pageEntities.value.byId;
    return [...delta.ids].some((id) => byId.get(id)?.kind === kind);
}
const activeTextMarkupMoveDelta = computed(() => {
    const delta = moveDelta.value;
    return delta && movesKind(delta, 'text-markup') ? delta : null;
});
const textMarkupEntities = computed(() => {
    const delta = activeTextMarkupMoveDelta.value;
    if (!delta) {
        return baseTextMarkupEntities.value;
    }
    return baseTextMarkupEntities.value.map((entity) =>
        delta.ids.has(entity.identity.id)
            ? {
                  ...entity,
                  quadPoints: entity.quadPoints.map((rect) => translateRect(rect, delta.x, delta.y)),
              }
            : entity,
    );
});

const textMarkupRows = computed(() => {
    const groups = new Map<string, IAnnotationMarkerRect[]>();
    const rows = textMarkupEntities.value.map((entity) => ({
        entity,
        originalAppearance: surface.isOriginalAppearance(entity),
        highlightPaintQuads: undefined as readonly IAnnotationMarkerRect[] | undefined,
    }));
    for (const row of rows) {
        if (row.originalAppearance) {
            row.highlightPaintQuads = [];
            continue;
        }
        if (row.entity.subtype !== 'Highlight') {
            continue;
        }
        const key = `${row.entity.color?.toLowerCase() ?? 'default'}:${row.entity.opacity ?? 0.45}`;
        const group = groups.get(key);
        if (group) {
            group.push(...row.entity.quadPoints);
            row.highlightPaintQuads = [];
        } else {
            const quads = [...row.entity.quadPoints];
            groups.set(key, quads);
            row.highlightPaintQuads = quads;
        }
    }
    return rows;
});

const hasHighlightFills = computed(() =>
    textMarkupRows.value.some((row) => row.entity.subtype === 'Highlight' && (row.highlightPaintQuads ?? row.entity.quadPoints).length > 0),
);

const baseShapeEntities = computed(() => pageEntities.value.shapes);
const activeShapeMoveDelta = computed(() => {
    const delta = moveDelta.value;
    return delta && movesKind(delta, 'shape') ? delta : null;
});
const activeShapeResizePreview = computed(() => {
    const draggedId = draggedAnnotationId.value;
    const preview = pointerGesture.previewRect.value;
    return draggedId && preview && pageEntities.value.byId.get(draggedId)?.kind === 'shape'
        ? {
              id: draggedId,
              rect: preview,
          }
        : null;
});
const shapeEntities = computed(() => {
    const delta = activeShapeMoveDelta.value;
    const resizePreview = activeShapeResizePreview.value;
    if (!delta && !resizePreview) {
        return baseShapeEntities.value;
    }
    return baseShapeEntities.value.map((entity) => {
        if (delta && delta.ids.has(entity.identity.id)) {
            return transformShapeToRect(entity, translateRect(entity.rect, delta.x, delta.y), 'move');
        }
        return resizePreview && resizePreview.id === entity.identity.id
            ? transformShapeToRect(entity, resizePreview.rect, 'resize')
            : entity;
    });
});

const shapeRows = computed(() =>
    shapeEntities.value.map((entity) => ({
        entity,
        originalAppearance: surface.isOriginalAppearance(entity),
    })),
);

function shapeForRender(entity: IShapeEntity) {
    const delta = moveDelta.value;
    if (delta && delta.ids.has(entity.identity.id)) {
        return transformShapeToRect(entity, translateRect(entity.rect, delta.x, delta.y), 'move');
    }
    const preview = pointerGesture.previewRect.value;
    return draggedAnnotationId.value === entity.identity.id && preview ? transformShapeToRect(entity, preview, 'resize') : entity;
}

function translateRect(rect: IAnnotationMarkerRect, x: number, y: number): IAnnotationMarkerRect {
    return {
        ...rect,
        left: rect.left + x,
        top: rect.top + y,
    };
}

const shapeDraftEntity = computed(() => {
    const draft = shapeDraft.value;
    if (!draft) {
        return null;
    }
    const linePoints =
        draft.type === 'line' || draft.type === 'arrow'
            ? [
                  {
                      x: draft.x,
                      y: draft.y,
                  },
                  {
                      x: draft.x2 ?? draft.x + draft.width,
                      y: draft.y2 ?? draft.y + draft.height,
                  },
              ]
            : undefined;
    const points = draft.points ?? linePoints;
    const left = draft.type === 'line' || draft.type === 'arrow' ? Math.min(draft.x, draft.x2 ?? draft.x + draft.width) : draft.x;
    const top = draft.type === 'line' || draft.type === 'arrow' ? Math.min(draft.y, draft.y2 ?? draft.y + draft.height) : draft.y;
    const right =
        draft.type === 'line' || draft.type === 'arrow' ? Math.max(draft.x, draft.x2 ?? draft.x + draft.width) : draft.x + draft.width;
    const bottom =
        draft.type === 'line' || draft.type === 'arrow' ? Math.max(draft.y, draft.y2 ?? draft.y + draft.height) : draft.y + draft.height;
    return {
        kind: 'shape',
        identity: { id: asAnnotationId(draft.id) },
        pageIndex: requirePageIndex(draft.pageIndex),
        revision: 0,
        persistedRevision: -1,
        deleted: false,
        createdAt: parseEpochMs(draft.createdAt),
        modifiedAt: parseEpochMs(draft.modifiedAt),
        author: null,
        tool: draft.type === 'polyline' || draft.type === 'polygon' ? 'draw' : draft.type,
        rect: {
            left,
            top,
            width: right - left,
            height: bottom - top,
        },
        ...(points === undefined ? {} : { points }),
        ...(draft.strokes === undefined ? {} : { strokes: draft.strokes }),
        strokeColor: draft.color,
        strokeWidth: draft.strokeWidth,
        fill: draft.fillColor ?? null,
        opacity: draft.opacity,
    } satisfies IShapeEntity;
});
const htmlEntities = computed(() => ({
    textBoxes: pageEntities.value.textBoxes,
    notes: pageEntities.value.notes,
    stamps: pageEntities.value.stamps,
}));

function setTextBoxRef(annotationId: AnnotationId, element: Element | ComponentPublicInstance | null) {
    if (element) {
        textBoxRefs.set(annotationId, element as ComponentPublicInstance & IPdfTextBoxAnnotationExpose);
        return;
    }
    textBoxRefs.delete(annotationId);
}

function pointFromEvent(
    event: Pick<PointerEvent, 'clientX' | 'clientY'>,
    layerRect = layerRef.value?.getBoundingClientRect(),
): IAnnotationEditorPoint | null {
    if (!layerRect || layerRect.width <= 0 || layerRect.height <= 0) {
        return null;
    }
    return rotateAnnotationPoint(
        {
            x: (event.clientX - layerRect.left) / layerRect.width,
            y: (event.clientY - layerRect.top) / layerRect.height,
        },
        -viewRotation.value,
    );
}

function visibleLayerRect(layer: HTMLElement) {
    const layerRect = layer.getBoundingClientRect();
    const viewport = {
        left: 0,
        top: 0,
        right: window.innerWidth > 0 ? window.innerWidth : layerRect.right,
        bottom: window.innerHeight > 0 ? window.innerHeight : layerRect.bottom,
    };
    const visible = {
        left: Math.max(layerRect.left, viewport.left),
        top: Math.max(layerRect.top, viewport.top),
        right: Math.min(layerRect.right, viewport.right),
        bottom: Math.min(layerRect.bottom, viewport.bottom),
    };
    for (let parent = layer.parentElement; parent; parent = parent.parentElement) {
        const style = getComputedStyle(parent);
        if (!/(auto|clip|hidden|scroll)/.test(`${style.overflow}${style.overflowX}${style.overflowY}`)) {
            continue;
        }
        const parentRect = parent.getBoundingClientRect();
        visible.left = Math.max(visible.left, parentRect.left);
        visible.top = Math.max(visible.top, parentRect.top);
        visible.right = Math.min(visible.right, parentRect.right);
        visible.bottom = Math.min(visible.bottom, parentRect.bottom);
    }
    return {
        left: visible.left,
        top: visible.top,
        width: visible.right - visible.left,
        height: visible.bottom - visible.top,
    };
}

function pointFromVisibleCenter(rect: { left: number; top: number; width: number; height: number }) {
    const layerRect = layerRef.value!.getBoundingClientRect();
    return rotateAnnotationPoint(
        {
            x: (rect.left + rect.width / 2 - layerRect.left) / layerRect.width,
            y: (rect.top + rect.height / 2 - layerRect.top) / layerRect.height,
        },
        -viewRotation.value,
    );
}

function capturePointer(event: PointerEvent) {
    if (event.pointerId >= 0) {
        layerRef.value?.setPointerCapture?.(event.pointerId);
        capturedPointerId = event.pointerId;
    }
}

function caretPositionAtPoint(doc: Document, x: number, y: number) {
    const caret = doc.caretPositionFromPoint(x, y);
    return caret
        ? {
              node: caret.offsetNode,
              offset: caret.offset,
          }
        : null;
}

function selectTextFromPointer(
    start: {
        clientX: number;
        clientY: number;
    },
    event: PointerEvent,
): boolean {
    const doc = layerRef.value?.ownerDocument;
    const selection = doc?.getSelection();
    if (!doc || !selection) {
        return false;
    }
    const anchor = caretPositionAtPoint(doc, start.clientX, start.clientY);
    const focus = caretPositionAtPoint(doc, event.clientX, event.clientY);
    if (!anchor || !focus) {
        return false;
    }
    selection.setBaseAndExtent(anchor.node, anchor.offset, focus.node, focus.offset);
    return true;
}

function focusLayer() {
    layerRef.value?.focus({ preventScroll: true });
}

function releasePointer(event: PointerEvent) {
    if (event.pointerId >= 0 && layerRef.value?.hasPointerCapture?.(event.pointerId)) {
        layerRef.value.releasePointerCapture(event.pointerId);
    }
    capturedPointerId = null;
}

function rectStyle(rect: { left: number; top: number; width: number; height: number }) {
    return {
        left: String(rect.left * 100) + '%',
        top: String(rect.top * 100) + '%',
        width: String(rect.width * 100) + '%',
        height: String(rect.height * 100) + '%',
    };
}

function textResizeProposal(entity: ITextBoxEntity, handle = pointerGesture.resizeHandle.value, point = pointerGesture.current.value) {
    const captured = pointerGesture.entity;
    if (captured?.kind === 'text-box' && captured.identity.id === entity.identity.id) {
        entity = captured;
    }
    if (!handle || !point) {
        return {
            rect: entity.rect,
            fontSize: entity.fontSize,
        };
    }
    const proposal = resizeTextAnnotation(entity.rect, entity.fontSize, handle, point, entity.rotation, pageDimensions.value);
    if (handle.length === 1) {
        const fitted = textBoxRefs.get(entity.identity.id)?.fitRectToContent?.(proposal.rect, handle, proposal.fontSize);
        if (fitted === null) {
            return {
                rect: entity.rect,
                fontSize: entity.fontSize,
            };
        }
        proposal.rect = fitted ?? proposal.rect;
    }
    return proposal;
}

function displayFontSizeFor(entity: ITextBoxEntity) {
    return draggedAnnotationId.value === entity.identity.id && pointerGesture.mode.value === 'resize'
        ? textResizeProposal(entity).fontSize
        : undefined;
}

function textPlacementRect(start: IAnnotationEditorPoint, current: IAnnotationEditorPoint, hasMoved: boolean) {
    const pageGeometry = surface.getPageGeometry(pageIndex);
    const displayedStart = rotateAnnotationPoint(start, viewRotation.value);
    const defaultRect = createDefaultTextBoxRect(displayedStart, {
        pageView: pageGeometry?.pageView,
        pageRotation: (((pageGeometry?.rotation ?? 0) + viewRotation.value) % 360) as 0 | 90 | 180 | 270,
        fontSize: surface.settings.value?.textSize,
    });
    const displayedEnd = rotateAnnotationPoint(current, viewRotation.value);
    const width = hasMoved ? Math.max(defaultRect.width, Math.abs(displayedEnd.x - displayedStart.x)) : defaultRect.width;
    const left = hasMoved && displayedEnd.x < displayedStart.x ? displayedStart.x - width : displayedStart.x;
    return unrotateAnnotationPlacementRect(
        {
            ...defaultRect,
            width,
            left: Math.max(0, Math.min(left, 1 - width)),
        },
        viewRotation.value,
        pageDimensions.value,
    );
}

const textPlacementPreviewStyle = computed(() => {
    const start = pointerGesture.start.value;
    const current = pointerGesture.current.value;
    if (!isCreating.value || creatingTool.value !== 'text' || !start || !current) {
        return null;
    }
    const preview = textPlacementRect(start, current, pointerGesture.hasMoved.value);
    return {
        ...rectStyle(preview),
        transform: `rotate(${(360 - viewRotation.value) % 360}deg)`,
    };
});

function gestureRectFor(entity: AnnotationEntity) {
    if (entity.kind === 'text-markup') {
        return undefined;
    }
    const rect = draggedAnnotationId.value === entity.identity.id ? pointerGesture.previewRect.value : null;
    if (rect) {
        return entity.kind === 'text-box' && pointerGesture.mode.value === 'resize' ? textResizeProposal(entity).rect : rect;
    }
    const delta = moveDelta.value;
    if (delta && delta.ids.has(entity.identity.id)) {
        return translateRect(
            entity.kind === 'text-box' && editingId.value === entity.identity.id
                ? (textBoxRefs.get(entity.identity.id)?.getDraftRect() ?? entity.rect)
                : entity.kind === 'note'
                  ? entity.position
                  : entity.rect,
            delta.x,
            delta.y,
        );
    }
    return undefined;
}

// The geometry a gesture gives the entities it moves or resizes, one entry per
// entity. Each reader reads only its own entity's entry, so a drag frame
// re-renders the moving entities and not the stationary ones around them.
const transientRects = shallowReactive(new Map<AnnotationId, IAnnotationMarkerRect>());
watch(
    () => {
        const ids = new Set(moveDelta.value?.ids);
        if (draggedAnnotationId.value !== null) {
            ids.add(draggedAnnotationId.value);
        }
        const byId = pageEntities.value.byId;
        return [...ids].flatMap((id) => {
            const entity = byId.get(id);
            const rect = entity ? gestureRectFor(entity) : undefined;
            return rect ? [[id, rect] as const] : [];
        });
    },
    (entries) => {
        const next = new Map(entries);
        for (const id of transientRects.keys()) {
            if (!next.has(id)) {
                transientRects.delete(id);
            }
        }
        for (const [id, rect] of next) {
            const current = transientRects.get(id);
            if (!current || !annotationRectsEqual(current, rect)) {
                transientRects.set(id, rect);
            }
        }
    },
    { flush: 'sync' },
);

function displayRectFor(entity: ITextBoxEntity | INoteEntity | IPlacedImageEntity | IShapeEntity) {
    return (
        transientRects.get(entity.identity.id) ??
        (entity.kind === 'text-box' && editingId.value === entity.identity.id
            ? textBoxRefs.get(entity.identity.id)?.getDraftRect()
            : undefined)
    );
}

function textBoxIdAtPoint(event: Pick<MouseEvent, 'clientX' | 'clientY'>) {
    const point = pointFromEvent(event);
    if (!point) {
        return null;
    }
    return (
        [...htmlEntities.value.textBoxes].reverse().find((entity) =>
            annotationRectContainsPoint(
                entity.rect,
                rotateAnnotationPointAround(
                    point,
                    {
                        x: entity.rect.left + entity.rect.width / 2,
                        y: entity.rect.top + entity.rect.height / 2,
                    },
                    -entity.rotation,
                    pageDimensions.value,
                ),
            ),
        )?.identity.id ?? null
    );
}

function beginTextBoxEdit(
    annotationId: AnnotationId,
    point?: {
        clientX: number;
        clientY: number;
    },
) {
    void surface
        .beginTextEditing(annotationId, point)
        ?.catch((error) => BrowserLogger.debug('annotations', 'Text editor handoff refused', error));
}

// A recovered draft on an unsaved text box must be treated as a new box, or
// the editor commits it against a canonical revision that was never written.
// Synchronous flush so the flag is set before the editor reads it.
watch(
    editingId,
    (annotationId) => {
        if (annotationId === null) {
            return;
        }
        const entity = currentTextBox(annotationId);
        if (entity && entity.persistedRevision < 0 && surface.hasTextBoxDraftPending(annotationId)) {
            newTextBoxIds.add(annotationId);
        }
    },
    {
        immediate: true,
        flush: 'sync',
    },
);

function commitActiveTextBoxDraftForSave() {
    const annotationId = editingId.value;
    const textBox = annotationId === null ? undefined : textBoxRefs.get(annotationId);
    if (!textBox) {
        // commitTextBox owns canonical entity admission; a live editor must exist.
        if (annotationId !== null && currentTextBox(annotationId)) {
            throw new Error('Missing required text draft editor');
        }
        return;
    }
    return textBox.commitDraft();
}

function handleEntityPointerDown(entity: ITextBoxEntity | INoteEntity, event: PointerEvent, allowEditing = false) {
    clearClickSuppression();
    if (event.button !== 0 || isSecondTouch(event) || (editingId.value === entity.identity.id && !allowEditing)) {
        return;
    }
    if (!allowEditing && createsOverEntity(toolForPointer(event), entity, false)) {
        handleSurfacePointerDown(event);
        return;
    }
    // The child stops pointerdown so text editing controls do not trigger the
    // surface handler. A click delivered after layer pointer capture still
    // needs the child identity for the surface's selection fallback.
    capturedClickAnnotationId = entity.identity.id;
    if (editingId.value !== entity.identity.id) {
        focusLayer();
    }
    const point = pointFromEvent(event);
    if (!point) {
        return;
    }
    const wasSelected = surface.selectedIds.value.has(entity.identity.id);
    if (!wasSelected || event.shiftKey) {
        surface.select([entity.identity.id], { additive: event.shiftKey });
    }
    if (event.shiftKey) {
        return;
    }
    if (pointerGesture.beginMove(entity.identity.id, point, event)) {
        surface.beginPointerInteraction(pageIndex);
        event.preventDefault();
        capturePointer(event);
    }
}

function handleNoteActivate(entity: INoteEntity) {
    if (suppressNextClick) {
        suppressNextClick = false;
        capturedClickAnnotationId = null;
        return;
    }
    surface.select([entity.identity.id]);
    surface.openNote(entity.identity.id);
}

function prepareTextBoxGeometryChange() {
    const id = editingId.value;
    if (id && newTextBoxIds.has(id) && !surface.getTextBoxDraftText(id)?.trim()) {
        return;
    }
    return commitActiveTextBoxDraftForSave();
}

function handleSelectionMoveStart(event: PointerEvent) {
    if (selectedEntity.value?.kind === 'text-box') {
        handleEntityPointerDown(selectedEntity.value, event, true);
    }
}

function handleResizeStart(handle: TAnnotationResizeHandle, event: PointerEvent) {
    clearClickSuppression();
    if (event.button !== 0 || isSecondTouch(event)) {
        return;
    }
    const entity = selectedEntity.value;
    if (!entity || (entity.kind !== 'text-box' && entity.kind !== 'shape' && entity.kind !== 'placed-image')) {
        return;
    }
    if (editingId.value !== entity.identity.id) {
        focusLayer();
    }
    const point = pointFromEvent(event);
    if (!point) {
        return;
    }
    if (pointerGesture.beginResize(entity.identity.id, handle, point, event)) {
        surface.beginPointerInteraction(pageIndex);
        surface.select([entity.identity.id]);
        event.preventDefault();
        capturePointer(event);
    }
}

// Matching entities keep their selection/move path, including all shape tools
// over existing geometry. A different creation kind owns the press instead.
function createsOverEntity(tool: TAnnotationTool, entity: AnnotationEntity | undefined, drawsOverShapes: boolean) {
    return (
        (tool === 'note' && entity?.kind !== 'note') ||
        (tool === 'text' && entity?.kind !== 'text-box') ||
        (isShapeTool(tool) && (drawsOverShapes || entity?.kind !== 'shape'))
    );
}

// Pen tablet mode splits the devices: the pen uses the armed tool, even over
// existing strokes, and the mouse selects and moves annotations as the select
// tool does, so neither needs a tool change.
function toolForPointer(event: PointerEvent): TAnnotationTool {
    const tool = surface.activeTool.value;
    return surface.penTabletMode.value && event.pointerType === 'mouse' && isPlacementAnnotationTool(tool) ? 'select' : tool;
}

function isEraserPress(event: PointerEvent) {
    if (!surface.penTabletMode.value || event.pointerType !== 'pen') {
        return false;
    }
    return (
        event.button === PEN_ERASER_BUTTON ||
        (event.buttons & PEN_ERASER_BUTTONS_MASK) !== 0 ||
        (event.button === PEN_BARREL_BUTTON && isShapeTool(surface.activeTool.value))
    );
}

function updatePenCursor(event: PointerEvent, knownLayerRect?: DOMRect) {
    const kind: TPenCursor | null =
        !surface.penTabletMode.value || event.pointerType !== 'pen'
            ? null
            : eraserStroke || (event.buttons & PEN_ERASER_BUTTONS_MASK) !== 0
              ? 'eraser'
              : surface.activeTool.value === 'draw'
                ? 'brush'
                : null;
    penCursor.value = kind;
    const cursor = penCursorRef.value;
    const layerRect = kind && cursor ? (knownLayerRect ?? layerRef.value?.getBoundingClientRect()) : undefined;
    if (cursor && layerRect) {
        cursor.style.left = `${event.clientX - layerRect.left}px`;
        cursor.style.top = `${event.clientY - layerRect.top}px`;
    }
}

function handlePointerLeave(event: PointerEvent) {
    // Only the pen's own departure hides its ring: the mouse leaving as the
    // pen takes over the cursor must not.
    if (event.pointerType === 'pen' && eraserStroke?.pointerId !== event.pointerId) {
        penCursor.value = null;
    }
}

function eraseAlong(from: IAnnotationEditorPoint, to: IAnnotationEditorPoint, layerRect: DOMRect | undefined) {
    if (!layerRect || layerRect.width <= 0) {
        return;
    }
    const page = pageDimensions.value;
    const swapped = viewRotation.value === 90 || viewRotation.value === 270;
    const pointsPerPixel = (swapped ? page.height : page.width) / layerRect.width;
    const erasing = erasingIds.value;
    const touched = shapesTouchedByEraser(
        pageEntities.value.shapes.filter((shape) => !erasing.has(shape.identity.id)),
        from,
        to,
        ERASER_RADIUS_PX * pointsPerPixel,
        page,
    );
    if (touched.length > 0) {
        erasingIds.value = new Set([...erasing, ...touched]);
    }
}

function beginEraserStroke(event: PointerEvent) {
    suppressPenContextMenu = true;
    event.preventDefault();
    const layerRect = layerRef.value?.getBoundingClientRect();
    const point = pointFromEvent(event, layerRect);
    if (!point) {
        return;
    }
    cancelPointerGesture();
    eraserStroke = {
        pointerId: event.pointerId,
        last: point,
    };
    surface.beginPointerInteraction(pageIndex);
    capturePointer(event);
    updatePenCursor(event, layerRect);
    eraseAlong(point, point, layerRect);
}

function extendEraserStroke(stroke: IEraserStroke, event: PointerEvent) {
    const layerRect = layerRef.value?.getBoundingClientRect();
    for (const sample of annotationInkSamples(event)) {
        const point = pointFromEvent(sample, layerRect);
        if (point) {
            eraseAlong(stroke.last, point, layerRect);
            stroke.last = point;
        }
    }
    updatePenCursor(event, layerRect);
    event.preventDefault();
}

/** Ends the eraser stroke; lifting the pen deletes what it touched as one undo step. */
function endEraserStroke(commit: boolean) {
    const touched = [...erasingIds.value];
    eraserStroke = null;
    erasingIds.value = new Set();
    surface.endPointerInteraction(pageIndex);
    if (commit) {
        surface.deleteAnnotations(touched);
    }
}

function handleSurfacePointerDown(event: PointerEvent) {
    clearClickSuppression();
    if (isEraserPress(event)) {
        beginEraserStroke(event);
        return;
    }
    suppressPenContextMenu = false;
    if (event.button !== 0 || isSecondTouch(event)) {
        return;
    }
    const wasEditingText = editingId.value !== null;
    const acceptedCompletion = editingId.value === null ? null : textBoxRefs.get(editingId.value)?.pendingCompletion;
    focusLayer();
    const tool = toolForPointer(event);
    const id = annotationIdFromEditorEvent(event);
    capturedClickAnnotationId = id;
    const drawsOverShapes = surface.penTabletMode.value && event.pointerType === 'pen';
    if (id && !createsOverEntity(tool, pageEntities.value.byId.get(id), drawsOverShapes)) {
        const wasSelected = surface.selectedIds.value.has(id);
        if (!wasSelected || event.shiftKey) {
            surface.select([id], { additive: event.shiftKey });
        }
        const entity = pageEntities.value.byId.get(id);
        if (entity?.kind === 'text-markup' && surface.activeTool.value === 'none' && pointerGesture.beginTextSelection(event)) {
            // This gesture owns selection; a native text drag would cancel it.
            event.preventDefault();
            capturePointer(event);
            return;
        }
        if (!event.shiftKey) {
            const point = pointFromEvent(event);
            if (point && pointerGesture.beginMove(id, point, event)) {
                surface.beginPointerInteraction(pageIndex);
                event.preventDefault();
                capturePointer(event);
            }
        }
        return;
    }
    // A click outside the editor finishes the current text. Creation settings
    // can reset through a parent prop on the next render, so this same press
    // must not start another box with the previous tool value.
    if (wasEditingText && !acceptedCompletion) {
        surface.clearSelection();
        return;
    }
    if (!isPlacementAnnotationTool(tool)) {
        surface.clearSelection();
        return;
    }
    const point = pointFromEvent(event);
    if (!point || !pointerGesture.beginCreate(point, event)) {
        return;
    }
    surface.beginPointerInteraction(pageIndex);
    creatingTool.value = tool;
    shapeDrawing = isShapeTool(tool) ? creationTools.beginShape(pageIndex, tool, point, surface.penPressure.value) : null;
    if (tool === 'draw' && event.pointerType === 'pen') {
        shapeDrawing?.extend(point.x, point.y, event.pressure);
    }
    shapeDraft.value = shapeDrawing?.shape() ?? null;
    event.preventDefault();
    capturePointer(event);
}

function handlePointerMove(event: PointerEvent) {
    if (eraserStroke?.pointerId === event.pointerId) {
        extendEraserStroke(eraserStroke, event);
        return;
    }
    if (event.pointerType === 'pen') {
        updatePenCursor(event);
    }
    const textSelection = pointerGesture.updateTextSelection(event);
    if (textSelection) {
        if (textSelection.hasMoved) {
            if (selectTextFromPointer(textSelection.start, event)) {
                hasGestureSelectedText = true;
            }
            event.preventDefault();
        }
        return;
    }
    if (!pointerGesture.isActive.value || capturedPointerId !== event.pointerId) {
        return;
    }
    const rect = layerRef.value?.getBoundingClientRect();
    const point = pointFromEvent(event, rect);
    if (!point) {
        return;
    }
    if (!pointerGesture.update(point, event)) {
        return;
    }
    if (shapeDrawing) {
        if (creatingTool.value === 'draw' && event.pointerType === 'pen') {
            for (const sample of annotationInkSamples(event)) {
                const samplePoint = sample === event ? point : pointFromEvent(sample, rect);
                if (samplePoint) {
                    shapeDrawing.extend(samplePoint.x, samplePoint.y, sample.pressure);
                }
            }
        } else {
            shapeDrawing.extend(point.x, point.y);
        }
        shapeDraftFrame.schedule();
    }
    event.preventDefault();
}

function clearClickSuppression() {
    suppressNextClick = false;
}

function markClickSuppressed() {
    // The captured pointer sequence already completed the operation. Consume
    // its generated click once, even when Vue focuses the new editor first.
    // A new pointer or keyboard action clears this state before its handler.
    suppressNextClick = true;
}

async function handlePointerUp(event: PointerEvent) {
    if (eraserStroke?.pointerId === event.pointerId) {
        releasePointer(event);
        endEraserStroke(true);
        return;
    }
    const textSelection = pointerGesture.finishTextSelection(event);
    if (textSelection) {
        if (textSelection.hasMoved) {
            selectTextFromPointer(textSelection.start, event);
        }
        hasGestureSelectedText = false;
        releasePointer(event);
        return;
    }
    if (!pointerGesture.isActiveForPointer(event.pointerId) || capturedPointerId !== event.pointerId) {
        return;
    }
    const point = pointFromEvent(event);
    const resizeHandle = pointerGesture.resizeHandle.value;
    if (point) {
        pointerGesture.update(point, event);
    }
    const selection = pointerGesture.mode.value === 'move' ? pointerGesture.movingIds.value : surface.selectedIds.value;
    if (point && (pointerGesture.hasMoved.value || pointerGesture.mode.value === 'create')) {
        markClickSuppressed();
    }
    const pending =
        point && draggedAnnotationId.value === editingId.value
            ? prepareTextBoxGeometryChange()
            : point && isCreating.value && editingId.value !== null
              ? textBoxRefs.get(editingId.value)?.pendingCompletion
              : undefined;
    if (pending) {
        focusLayer();
    }
    const completion = point ? pointerGesture.finish(point, event) : null;
    releasePointer(event);
    surface.endPointerInteraction(pageIndex);
    const drawing = endShapeDrawing();
    const tool = creatingTool.value;
    creatingTool.value = null;
    if (!completion) {
        return cancelPointerGesture();
    }
    const creationRect =
        tool === 'note'
            ? completion.hasMoved
                ? completion.rect
                : markerRectFromPoint(completion.start.x, completion.start.y)
            : completion.mode === 'create'
              ? textPlacementRect(completion.start, completion.current, completion.hasMoved)
              : null;
    const creationRotation = ((360 - viewRotation.value) % 360) as ITextBoxEntity['rotation'];
    const gesture = completion.gesture;
    const entity = gesture?.entity;
    const originalRect = entity && rectForMovableEntity(entity);
    const canonicalShape =
        entity?.kind === 'shape' ? transformShapeToRect(entity, completion.rect, completion.mode === 'resize' ? 'resize' : 'move') : null;
    const patch =
        entity?.kind === 'text-box' && completion.mode === 'resize'
            ? textResizeProposal(entity, resizeHandle, completion.current)
            : entity?.kind === 'note'
              ? { position: completion.rect }
              : entity?.kind === 'text-markup' && originalRect
                ? {
                      quadPoints: entity.quadPoints.map((rect) => ({
                          ...rect,
                          left: rect.left + (completion.rect.left - originalRect.left),
                          top: rect.top + (completion.rect.top - originalRect.top),
                      })),
                  }
                : canonicalShape
                  ? {
                        rect: canonicalShape.rect,
                        ...(canonicalShape.points === undefined ? {} : { points: canonicalShape.points }),
                        ...(canonicalShape.strokes === undefined ? {} : { strokes: canonicalShape.strokes }),
                    }
                  : { rect: completion.rect };
    try {
        await surface.runAcceptedCommand(() => {
            if (completion.mode === 'create') {
                if (!tool) {
                    return;
                }
                if (isShapeTool(tool)) {
                    if (!drawing) {
                        return;
                    }
                    if (point) {
                        drawing.extend(point.x, point.y);
                    }
                    const created = creationTools.finishShape(drawing);
                    if (created) {
                        surface.createShape(created);
                        surface.completeCreation(tool);
                    }
                    return;
                }
                if (!creationRect) {
                    return;
                }
                const created = creationTools.create(tool, completion.pageIndex, creationRect, undefined, creationRotation);
                if (created?.kind === 'text-box') {
                    newTextBoxIds.add(created.identity.id);
                    if (!completion.hasMoved) {
                        autoSizeTextBoxIds.add(created.identity.id);
                    }
                    beginTextBoxEdit(created.identity.id);
                } else if (created) {
                    surface.openNote(created.identity.id);
                    surface.completeCreation(tool);
                }
                return;
            }
            if (!completion.hasMoved || !gesture || !originalRect) {
                return;
            }
            if (
                entity?.kind === 'text-box' &&
                'rect' in patch &&
                patch.rect &&
                annotationRectsEqual(entity.rect, patch.rect) &&
                (!('fontSize' in patch) || entity.fontSize === patch.fontSize)
            ) {
                return;
            }
            if (completion.mode === 'move' && selection.size > 1) {
                surface.moveSelection(completion.rect.left - originalRect.left, completion.rect.top - originalRect.top, selection);
            } else {
                if (entity?.kind === 'text-box' && completion.mode === 'resize') {
                    autoSizeTextBoxIds.delete(entity.identity.id);
                }
                surface.commitGesture(gesture, patch);
            }
        });
    } catch (error) {
        BrowserLogger.debug('annotations', 'Pointer command refused', error);
    } finally {
        if (gesture) {
            pointerGesture.cancel(gesture);
        }
    }
}

function handleLostPointerCapture(event: PointerEvent) {
    if (isReleasedPointerCapture(event)) {
        return handlePointerUp(event);
    }
    return handlePointerCancel(event);
}

function handlePointerCancel(event: PointerEvent) {
    if (eraserStroke?.pointerId === event.pointerId) {
        releasePointer(event);
        endEraserStroke(false);
        return;
    }
    if (pointerGesture.finishTextSelection(event)) {
        hasGestureSelectedText = false;
        releasePointer(event);
        return;
    }
    if (!pointerGesture.isActiveForPointer(event.pointerId)) {
        return;
    }
    cancelPointerGesture();
}

function cancelPointerGesture() {
    if (eraserStroke) {
        eraserStroke = null;
        erasingIds.value = new Set();
    }
    if (capturedPointerId !== null && layerRef.value?.hasPointerCapture?.(capturedPointerId)) {
        layerRef.value.releasePointerCapture(capturedPointerId);
    }
    capturedPointerId = null;
    if (hasGestureSelectedText) {
        layerRef.value?.ownerDocument.getSelection()?.removeAllRanges();
        hasGestureSelectedText = false;
    }
    pointerGesture.cancel();
    surface.endPointerInteraction(pageIndex);
    creatingTool.value = null;
    endShapeDrawing();
}

function handleSurfaceClick(event: MouseEvent) {
    if (suppressNextClick) {
        suppressNextClick = false;
        capturedClickAnnotationId = null;
        return;
    }
    const id = annotationIdFromEditorEvent(event) ?? capturedClickAnnotationId ?? textBoxIdAtPoint(event);
    if (!id) {
        capturedClickAnnotationId = null;
        surface.clearSelection();
        return;
    }
    // A double-click may follow a pointer-captured click whose event target is
    // this layer rather than the child entity. Keep the identity until the
    // double-click handler consumes it or the next pointerdown replaces it.
    capturedClickAnnotationId = id;
    surface.select([id], { additive: event.shiftKey });
    const entity = pageEntities.value.byId.get(id);
    if (entity?.kind === 'note') {
        surface.openNote(id);
    }
}

function handleSurfaceContextMenu(event: MouseEvent) {
    if (suppressPenContextMenu) {
        event.preventDefault();
        event.stopPropagation();
        return;
    }
    ensureTouchContextMenuTracking();
    if (isTouchContextMenuEvent(event)) {
        return;
    }
    const id = annotationIdFromEditorEvent(event);
    if (!id) {
        return;
    }
    const entity = pageEntities.value.byId.get(id);
    if (entity?.kind !== 'shape') {
        // Let the viewer's canonical comment handler build the context menu
        // for notes, text boxes, and markups. Shapes keep their dedicated
        // properties menu at this layer.
        return;
    }
    event.preventDefault();
    event.stopPropagation();
    surface.select([id], { additive: event.shiftKey });
    surface.openShapeContextMenu({
        shapeId: id,
        clientX: event.clientX,
        clientY: event.clientY,
    });
}

function annotationIdFromEditorEvent(event: Event) {
    const target = event.target;
    if (!(target instanceof Element)) {
        return null;
    }
    const id = target.closest<HTMLElement>('[data-annotation-id]')?.dataset.annotationId;
    return id ? (id as AnnotationId) : null;
}

function handleSurfaceDblClick(event: MouseEvent) {
    const id = annotationIdFromEditorEvent(event) ?? textBoxIdAtPoint(event);
    const resolvedId = id ?? capturedClickAnnotationId;
    capturedClickAnnotationId = null;
    if (resolvedId) {
        const entity = pageEntities.value.byId.get(resolvedId);
        if (entity?.kind === 'text-box') {
            beginTextBoxEdit(resolvedId, event);
        } else {
            surface.openNote(resolvedId);
        }
    }
}

function currentTextBox(annotationId: AnnotationId) {
    const entity = pageEntities.value.byId.get(annotationId);
    return entity?.kind === 'text-box' ? entity : null;
}

async function commitTextBox(
    annotationId: AnnotationId,
    draft?: {
        text: string;
        rect?: IAnnotationMarkerRect;
        restoreFocus?: boolean;
    },
) {
    if (editingId.value !== annotationId) {
        return;
    }
    const entity = currentTextBox(annotationId);
    const created = newTextBoxIds.has(annotationId) && Boolean(draft?.text.trim());
    const finish = () => {
        newTextBoxIds.delete(annotationId);
        autoSizeTextBoxIds.delete(annotationId);
        surface.endTextEditing(annotationId, {
            created,
            restoreFocus: draft ? (draft.restoreFocus ?? false) : true,
            cancelled: !draft,
        });
    };
    if (
        !entity ||
        !draft ||
        (newTextBoxIds.has(annotationId) && !created) ||
        (entity.text === draft.text && (!draft.rect || annotationRectsEqual(entity.rect, draft.rect)))
    ) {
        if (entity && newTextBoxIds.has(annotationId) && !created) {
            surface.discardUnsavedAnnotation(annotationId);
            finish();
        } else if (entity && surface.hasTextBoxDraftPending(annotationId)) {
            await surface.publishTextBoxAppearance(entity, finish);
        } else {
            finish();
        }
        return;
    }
    surface.setTextBoxDraftPending(annotationId, draft.text);
    const proposal = {
        ...entity,
        text: draft.text,
        rect: draft.rect ?? entity.rect,
    };
    const fitting = surface.fitTextBox(entity, proposal);
    const { appearance, ...fitted } = fitting instanceof Promise ? await fitting : fitting;
    await surface.publishTextBoxAppearance(
        {
            ...proposal,
            ...fitted,
        },
        () => {
            surface.commitGesture(annotationId, {
                text: draft.text,
                ...fitted,
            });
            finish();
        },
        appearance,
    );
}

onBeforeUnmount(() => {
    stopPageInteractionWatch();
    pointerGesture.cancel();
    endShapeDrawing();
});
</script>
