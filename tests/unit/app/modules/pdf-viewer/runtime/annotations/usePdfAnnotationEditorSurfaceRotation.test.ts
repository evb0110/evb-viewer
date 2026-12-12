import { afterEach, describe, expect, it, vi } from 'vitest';
import { computed, effectScope, shallowRef } from 'vue';
import { DEFAULT_ANNOTATION_SETTINGS } from '@app/constants/annotationDefaults';
import { AnnotationApplication } from '@app/modules/pdf-viewer/annotations/annotationApplication';
import { AnnotationStore } from '@app/modules/pdf-viewer/annotations/domain/annotationStore';
import { usePdfAppAnnotationHistory } from '@app/modules/pdf-viewer/runtime/annotations/usePdfAppAnnotationHistory';
import {
    usePdfAnnotationEditorSurface,
    type IAnnotationEditorSurface,
} from '@app/modules/pdf-viewer/runtime/annotations/usePdfAnnotationEditorSurface';
import { useAnnotationStoreSnapshot } from '@app/modules/pdf-viewer/runtime/sessions/createPdfDocumentAnnotations';
import type { IAnnotationMarkerRect, TAnnotationTool } from '@app/types/annotations';

const rect: IAnnotationMarkerRect = {
    left: 0.1,
    top: 0.2,
    width: 0.2,
    height: 0.05,
};

const activeScopes = new Set<ReturnType<typeof effectScope>>();

function createSurfaceHarness(
    options: {
        getPageGeometry?: IAnnotationEditorSurface['getPageGeometry'];
        withHistory?: boolean;
    } = {},
) {
    const isActive = shallowRef(true);
    const emitAnnotationModified = vi.fn();
    const emitShapeContextMenu = vi.fn();
    const onCreationCompleted = vi.fn();
    const draftTexts = new Map<string, string>();
    const onTextBoxDraftChanged = (id: string, text: string | null) => {
        if (text === null) {
            draftTexts.delete(id);
        } else {
            draftTexts.set(id, text);
        }
    };
    const scope = effectScope();
    activeScopes.add(scope);
    const history = options.withHistory
        ? scope.run(() =>
              usePdfAppAnnotationHistory({
                  emitAnnotationState: vi.fn(),
                  markModified: vi.fn(),
              }),
          )
        : undefined;
    const store = history
        ? new AnnotationStore({
              get canUndo() {
                  return history.canUndo.value;
              },
              get canRedo() {
                  return history.canRedo.value;
              },
              registerCommand: history.registerCommand,
              forgetCommands: history.forgetCommands,
              undo: history.undo,
              redo: history.redo,
          })
        : undefined;
    const annotationApplication = shallowRef(new AnnotationApplication('surface-rotation-test', store));
    const surface = scope.run(() =>
        usePdfAnnotationEditorSurface({
            annotationApplication,
            entitiesByPage: useAnnotationStoreSnapshot(annotationApplication).entitiesByPage,
            isActive: computed(() => isActive.value),
            activeTool: computed<TAnnotationTool>(() => 'select'),
            settings: computed(() => DEFAULT_ANNOTATION_SETTINGS),
            emitAnnotationModified,
            emitShapeContextMenu,
            onCreationCompleted,
            onTextBoxDraftChanged,
            getTextBoxDraftText: (id) => draftTexts.get(id) ?? null,
            ...(options.getPageGeometry ? { getPageGeometry: options.getPageGeometry } : {}),
            ...(history ? { runHistoryTransaction: history.runTransaction } : {}),
        }),
    )!;
    return {
        annotationApplication,
        emitAnnotationModified,
        history,
        surface,
    };
}

describe('usePdfAnnotationEditorSurface rotation', () => {
    const portraitGeometry = {
        pageView: [0, 0, 600, 1000],
        rotation: 0 as const,
    };

    it('rotates each selected text and image by its own angle in one undoable operation', () => {
        const { surface, annotationApplication } = createSurfaceHarness({
            getPageGeometry: () => portraitGeometry,
            withHistory: true,
        });
        const box = surface.createTextBoxAt(
            0,
            {
                ...rect,
                left: 0.4,
                top: 0.4,
            },
            { rotation: 270 },
        );
        const image = surface.createStampAt(
            0,
            {
                ...rect,
                left: 0.4,
                top: 0.6,
            },
            {
                objectNumber: 10,
                generationNumber: 0,
                byteLength: 4,
                sha256: 'a'.repeat(64),
            },
            { rotation: 37 },
        );
        surface.select([box.identity.id, image.identity.id]);
        const original = annotationApplication.value.store.list();
        expect(surface.canRotateSelectedAnnotations(90)).toBe(true);
        expect(annotationApplication.value.store.list()).toEqual(original);
        expect(surface.updateSelectedAnnotationProperties({ rotationDelta: 90 })).toBe(true);
        expect(annotationApplication.value.store.get(box.identity.id)).toMatchObject({
            rotation: 0,
            rect: box.rect,
            fontSize: box.fontSize,
        });
        expect(annotationApplication.value.store.get(image.identity.id)).toMatchObject({
            rotation: 127,
            rect: image.rect,
        });
        expect(surface.undo()).toBe(true);
        expect(annotationApplication.value.store.get(box.identity.id)).toMatchObject({
            rotation: 270,
            rect: box.rect,
        });
        expect(annotationApplication.value.store.get(image.identity.id)).toMatchObject({
            rotation: 37,
            rect: image.rect,
        });
    });

    it('checks pending text read-only and commits before rotation', async () => {
        const { surface, annotationApplication, history } = createSurfaceHarness({
            getPageGeometry: () => portraitGeometry,
            withHistory: true,
        });
        const box = surface.createTextBoxAt(0, rect, { text: 'Existing text' });
        const draftRect = shallowRef({
            left: 0.01,
            top: 0.01,
            width: 0.3,
            height: 0.9,
        });
        const completion = Promise.withResolvers<undefined>();
        let refuseCompletion = true;
        const commitDraft = async () => {
            await completion.promise;
            if (refuseCompletion) {
                throw new DOMException('Draft protection was refused', 'AbortError');
            }
            surface.commitGesture(box.identity.id, {
                text: 'Pending text',
                rect: draftRect.value,
            });
            surface.endTextEditing(box.identity.id, { restoreFocus: false });
        };
        surface.registerPageInteraction(0, {
            commitTextDraft: commitDraft,
            cancelTextDraft: vi.fn(),
            cancelPointerGesture: vi.fn(),
            focus: vi.fn(),
            getTextBoxDraftRect: (id) => (id === box.identity.id ? draftRect.value : null),
        });
        await surface.beginTextEditing(box.identity.id);
        surface.setTextBoxDraftPending(box.identity.id, 'Pending text');
        const original = annotationApplication.value.store.list();
        const selection = [...surface.selectedIds.value];
        const historyBefore = [history!.canUndo.value, history!.canRedo.value];
        expect(surface.canRotateSelectedAnnotations(90)).toBe(false);
        draftRect.value = {
            ...draftRect.value,
            height: 0.15,
        };
        expect(surface.canRotateSelectedAnnotations(90)).toBe(false);
        expect(surface.updateSelectedAnnotationProperties({ rotationDelta: 90 })).toBe(false);
        completion.resolve(undefined);
        await Promise.resolve();
        expect(annotationApplication.value.store.list()).toEqual(original);
        expect([...surface.selectedIds.value]).toEqual(selection);
        expect([history!.canUndo.value, history!.canRedo.value]).toEqual(historyBefore);
        expect(surface.editingId.value).toBe(box.identity.id);
        expect(surface.getTextBoxDraftText(box.identity.id)).toBe('Pending text');
        expect(surface.getTextBoxDraftRect(box.identity.id)).toEqual(draftRect.value);
        await expect(surface.commitPendingTextBoxDraftsForSave()).rejects.toThrow('Draft protection was refused');
        expect(annotationApplication.value.store.list()).toEqual(original);
        expect(surface.canRotateSelectedAnnotations(90)).toBe(false);
        expect(surface.editingId.value).toBe(box.identity.id);

        // Unchanged text with a measured nonempty rectangle is still unaccepted geometry.
        surface.setTextBoxDraftPending(box.identity.id, box.text);
        expect(surface.canRotateSelectedAnnotations(90)).toBe(false);
        expect(surface.updateSelectedAnnotationProperties({ rotationDelta: 90 })).toBe(false);
        expect(annotationApplication.value.store.list()).toEqual(original);
        surface.setTextBoxDraftPending(box.identity.id, 'Pending text');
        refuseCompletion = false;
        await surface.commitPendingTextBoxDraftsForSave();
        const accepted = annotationApplication.value.store.get(box.identity.id);
        expect(accepted).toMatchObject({
            text: 'Pending text',
            rect: draftRect.value,
            rotation: 0,
        });
        expect(surface.canRotateSelectedAnnotations(90)).toBe(true);
        expect(surface.updateSelectedAnnotationProperties({ rotationDelta: 90 })).toBe(true);
        const updated = annotationApplication.value.store.get(box.identity.id);
        expect(updated).toMatchObject({
            text: 'Pending text',
            rotation: 90,
            rect: {
                width: 0.3,
                height: 0.15,
            },
        });
        if (updated?.kind !== 'text-box') {
            throw new Error('Text box missing');
        }
        expect(updated.rect.top).toBeCloseTo(0.015, 12);
        expect(surface.editingId.value).toBeNull();
        expect(await surface.undo()).toBe(true);
        expect(annotationApplication.value.store.get(box.identity.id)).toMatchObject({
            text: 'Pending text',
            rect: draftRect.value,
            rotation: 0,
        });
        expect(await surface.undo()).toBe(true);
        expect(annotationApplication.value.store.get(box.identity.id)).toMatchObject({
            text: box.text,
            rect: box.rect,
            rotation: 0,
        });
    });

    afterEach(() => {
        for (const scope of activeScopes) {
            scope.stop();
        }
        activeScopes.clear();
    });
});
