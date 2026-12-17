import { createApp as createVueApp, computed, defineComponent, effectScope, ref, shallowRef, h, type Component } from 'vue';
import { onTestFinished, vi } from 'vitest';
import { TooltipProvider } from 'reka-ui';
import { DEFAULT_ANNOTATION_SETTINGS } from '@app/constants/annotationDefaults';
import { AnnotationApplication } from '@app/modules/pdf-viewer/annotations/annotationApplication';
import type { IAnnotationEditorSurface } from '@app/modules/pdf-viewer/runtime/annotations/usePdfAnnotationEditorSurface';
import { useAnnotationStoreSnapshot } from '@app/modules/pdf-viewer/runtime/sessions/createPdfDocumentAnnotations';
import { usePdfAnnotationEditorSurface } from '@app/modules/pdf-viewer/runtime/annotations/usePdfAnnotationEditorSurface';
import type { ITextBoxEntity, ITextMarkupEntity } from '@app/modules/pdf-viewer/engine/annotations/domain/annotationEntity';
import type { TAnnotationTool } from '@app/types/annotations';
import { requirePageIndex } from '@contracts/pageNumbers';

/** An app whose root sits inside a tooltip provider, as the viewer's does. */
export function createApp(root: Component) {
    const app = createVueApp(
        defineComponent({
            setup: () => () => h(TooltipProvider, null, { default: () => h(root) }),
        }),
    );
    app.component('AppIcon', { render: () => h('span') });
    app.component(
        'AppTooltip',
        defineComponent({
            inheritAttrs: false,
            setup:
                (_props, { slots }) =>
                () =>
                    slots.default?.(),
        }),
    );
    return app;
}

export const annotationId = 'reopened-markup' as ITextMarkupEntity['identity']['id'];

export const entity: ITextMarkupEntity = {
    kind: 'text-markup',
    identity: { id: annotationId },
    pageIndex: requirePageIndex(25),
    revision: 2,
    persistedRevision: 2,
    deleted: false,
    createdAt: null,
    modifiedAt: null,
    author: null,
    subtype: 'Highlight',
    contents: '',
    quadPoints: [
        {
            left: 0.2,
            top: 0.2,
            width: 0.3,
            height: 0.05,
        },
    ],
    color: '#facc15',
    opacity: 0.5,
};

export const createdTextBox: ITextBoxEntity = {
    kind: 'text-box',
    identity: { id: 'created-text-box' as ITextBoxEntity['identity']['id'] },
    pageIndex: requirePageIndex(25),
    revision: 0,
    persistedRevision: -1,
    deleted: false,
    createdAt: null,
    modifiedAt: null,
    author: null,
    text: '',
    rect: {
        left: 0.2,
        top: 0.2,
        width: 0.3,
        height: 0.1,
    },
    rotation: 0,
    fontSize: 14,
    color: '#111827',
};

function createInteractionMethods(
    select: IAnnotationEditorSurface['select'],
    register?: IAnnotationEditorSurface['registerPageInteraction'],
) {
    const scope = effectScope();
    const annotationApplication = shallowRef(new AnnotationApplication('component-event-fixture'));
    const defaults = scope.run(() =>
        usePdfAnnotationEditorSurface({
            annotationApplication,
            entitiesByPage: useAnnotationStoreSnapshot(annotationApplication).entitiesByPage,
            activeTool: computed(() => 'select'),
            settings: computed(() => DEFAULT_ANNOTATION_SETTINGS),
        }),
    )!;
    onTestFinished(() => scope.stop());
    const editingId = ref<ITextBoxEntity['identity']['id'] | null>(null);
    const textEditPoint = ref<{
        clientX: number;
        clientY: number;
    } | null>(null);
    const selectionMoveDelta = ref<IAnnotationEditorSurface['selectionMoveDelta']['value']>(null);
    return {
        ...defaults,
        selectionMoveDelta,
        setSelectionMoveDelta: (delta: IAnnotationEditorSurface['selectionMoveDelta']['value']) => {
            selectionMoveDelta.value = delta;
        },
        editingId,
        textEditPoint,
        registerPageInteraction: register ?? defaults.registerPageInteraction,
        beginTextEditing: vi.fn(
            (
                id: ITextBoxEntity['identity']['id'],
                point?: {
                    clientX: number;
                    clientY: number;
                },
            ) => {
                select([id]);
                editingId.value = id;
                textEditPoint.value = point ?? null;
            },
        ),
        endTextEditing: vi.fn(() => {
            editingId.value = null;
        }),
        beginPointerInteraction: vi.fn(),
        endPointerInteraction: vi.fn(),
        cancelActiveInteraction: vi.fn(() => false),
        prepareToolChange: vi.fn(),
        completeCreation: vi.fn(),
    };
}

export function createCreationSurface() {
    const activeToolValue = ref<TAnnotationTool>('text');
    const activeTool = computed(() => activeToolValue.value);
    const entities = ref<readonly ITextBoxEntity[]>([]);
    const selectedIds = ref<ReadonlySet<ITextBoxEntity['identity']['id']>>(new Set());
    const select = vi.fn((ids: ReadonlyArray<ITextBoxEntity['identity']['id']>) => {
        selectedIds.value = new Set(ids);
    });
    const clearSelection = vi.fn(() => {
        selectedIds.value = new Set();
    });
    const commitGesture = vi.fn();
    const draftCommitters = new Set<() => void | Promise<void>>();
    const registerPageInteraction: IAnnotationEditorSurface['registerPageInteraction'] = vi.fn((_page, interaction) => {
        draftCommitters.add(interaction.commitTextDraft);
        return () => draftCommitters.delete(interaction.commitTextDraft);
    });
    const commitPendingTextBoxDraftsForSave = vi.fn(async () => {
        await Promise.all([...draftCommitters].map((committer) => committer()));
    });
    const pendingDraftIds = new Set<ITextBoxEntity['identity']['id']>();
    const setTextBoxDraftPending = vi.fn((id: ITextBoxEntity['identity']['id']) => {
        pendingDraftIds.add(id);
    });
    const clearTextBoxDraftPending = vi.fn((id: ITextBoxEntity['identity']['id']) => {
        pendingDraftIds.delete(id);
    });
    const hasTextBoxDraftPending = vi.fn((id: ITextBoxEntity['identity']['id']) => pendingDraftIds.has(id));
    const createTextBoxAt = vi.fn((..._args: Parameters<IAnnotationEditorSurface['createTextBoxAt']>) => {
        entities.value = [createdTextBox];
        return createdTextBox;
    });
    const interaction = createInteractionMethods(select, registerPageInteraction);
    const surface: IAnnotationEditorSurface = {
        ...interaction,
        activeTool,
        entitiesByPage: computed(() => new Map([[25, entities.value]])),
        selectedIds,
        movingIds: computed(() => selectedIds.value),
        settings: computed(() => null),
        getEntitiesForPage: (pageIndex: number) => (pageIndex === 25 ? entities.value : []),
        select,
        clearSelection,
        commitPendingTextBoxDraftsForSave,
        getPendingTextCompletion: () => undefined,
        setTextBoxDraftPending,
        endTextEditing: vi.fn((id) => {
            interaction.endTextEditing();
            clearTextBoxDraftPending(id);
        }),
        hasTextBoxDraftPending,
        discardUnsavedAnnotation: vi.fn(() => true),
        deleteAnnotation: vi.fn(() => true),
        deleteSelection: vi.fn(),
        moveSelection: vi.fn(),
        nudgeSelection: vi.fn(),
        nudgeSelectionByPdfPoints: vi.fn(),
        undo: vi.fn(() => true),
        redo: vi.fn(() => true),
        getPageGeometry: vi.fn(() => ({
            pageView: [0, 0, 100, 100],
            rotation: 0 as const,
        })),
        beginMove: vi.fn(() => null),
        beginResize: vi.fn(() => null),
        commitGesture,
        createTextBoxAt,
        createNoteAt: vi.fn(),
        createStampAt: vi.fn(),
        createHighlightFromSelection: vi.fn(),
        createShape: vi.fn(),
        openNote: vi.fn(),
        openShapeContextMenu: vi.fn(),
    };
    return {
        surface,
        activeToolValue,
        entities,
        selectedIds,
        select,
        clearSelection,
        createTextBoxAt,
        commitGesture,
        commitPendingTextBoxDraftsForSave,
        setTextBoxDraftPending,
        clearTextBoxDraftPending,
        hasTextBoxDraftPending,
    };
}

export function createSurface() {
    const selectedIds = ref<ReadonlySet<ITextMarkupEntity['identity']['id']>>(new Set());
    const activeTool = computed(() => 'select' as const);
    const select = vi.fn((ids: ReadonlyArray<ITextMarkupEntity['identity']['id']>) => {
        selectedIds.value = new Set(ids);
    });
    const gesture = {
        annotationId,
        entity,
        kind: 'move' as const,
    };
    const commitGesture = vi.fn(() => entity);
    const surface: IAnnotationEditorSurface = {
        ...createInteractionMethods(select),
        activeTool,
        entitiesByPage: ref(new Map([[25, [entity]]])),
        selectedIds,
        movingIds: computed(() => selectedIds.value),
        settings: computed(() => null),
        getEntitiesForPage: (pageIndex: number) => (pageIndex === 25 ? [entity] : []),
        select,
        clearSelection: vi.fn(() => {
            selectedIds.value = new Set();
        }),
        commitPendingTextBoxDraftsForSave: vi.fn(),
        getPendingTextCompletion: () => undefined,
        setTextBoxDraftPending: vi.fn(),
        discardUnsavedAnnotation: vi.fn(() => true),
        deleteAnnotation: vi.fn(() => true),
        deleteSelection: vi.fn(),
        moveSelection: vi.fn(),
        nudgeSelection: vi.fn(),
        nudgeSelectionByPdfPoints: vi.fn(),
        undo: vi.fn(() => true),
        redo: vi.fn(() => true),
        getPageGeometry: vi.fn(() => ({
            pageView: [0, 0, 100, 100],
            rotation: 0 as const,
        })),
        beginMove: vi.fn(() => gesture),
        beginResize: vi.fn(() => null),
        commitGesture,
        createTextBoxAt: vi.fn(),
        createNoteAt: vi.fn(),
        createStampAt: vi.fn(),
        createHighlightFromSelection: vi.fn(),
        createShape: vi.fn(),
        openNote: vi.fn(),
        openShapeContextMenu: vi.fn(),
    };
    return {
        surface,
        selectedIds,
        select,
        commitGesture,
    };
}
