import { afterEach, describe, expect, it, vi } from 'vitest';
import { computed, effectScope, shallowRef } from 'vue';
import { DEFAULT_ANNOTATION_SETTINGS } from '@app/constants/annotationDefaults';
import { AnnotationApplication } from '@app/modules/pdf-viewer/annotations/annotationApplication';
import { asAnnotationId, type AnnotationEntity } from '@app/modules/pdf-viewer/engine/annotations/domain/annotationEntity';
import { usePdfAnnotationEditorSurface } from '@app/modules/pdf-viewer/runtime/annotations/usePdfAnnotationEditorSurface';
import type { IAnnotationMarkerRect, TAnnotationTool } from '@app/types/annotations';
import { useAnnotationStoreSnapshot } from '@app/modules/pdf-viewer/runtime/sessions/createPdfDocumentAnnotations';
import { requirePageIndex } from '@contracts/pageNumbers';

vi.mock('@app/composables/useFailureToast', () => ({ useFailureToast: () => ({ presentNoticeToast: vi.fn() }) }));

const rect: IAnnotationMarkerRect = {
    left: 0.1,
    top: 0.2,
    width: 0.2,
    height: 0.05,
};

function baseEntity(id: string, pageIndex = 0) {
    return {
        identity: { id: asAnnotationId(id) },
        pageIndex: requirePageIndex(pageIndex),
        revision: 0,
        persistedRevision: -1,
        deleted: false as const,
        createdAt: null,
        modifiedAt: null,
        author: null,
    };
}

function createSurfaceHarness(options: Partial<Parameters<typeof usePdfAnnotationEditorSurface>[0]> = {}) {
    const annotationApplication = options.annotationApplication ?? shallowRef(new AnnotationApplication('surface-test'));
    const isActive = shallowRef(true);
    const emitAnnotationModified = vi.fn();
    const emitShapeContextMenu = vi.fn();
    const onCreationCompleted = vi.fn();
    const onTextBoxDraftChanged = vi.fn();
    const scope = effectScope();
    activeScopes.add(scope);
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
            ...options,
        }),
    )!;
    const stop = () => {
        if (!activeScopes.delete(scope)) {
            return;
        }
        scope.stop();
    };
    return {
        annotationApplication,
        isActive,
        emitAnnotationModified,
        emitShapeContextMenu,
        onCreationCompleted,
        onTextBoxDraftChanged,
        surface,
        stop,
    };
}

const activeScopes = new Set<ReturnType<typeof effectScope>>();

describe('usePdfAnnotationEditorSurface', () => {
    it('completes a new text creation only after its accepted draft, never on cancellation', () => {
        const { surface, onCreationCompleted } = createSurfaceHarness();
        const box = surface.createTextBoxAt(0, rect);
        surface.beginTextEditing(box.identity.id);
        expect(onCreationCompleted).not.toHaveBeenCalled();
        surface.endTextEditing(box.identity.id, {
            created: true,
            cancelled: true,
        });
        expect(onCreationCompleted).not.toHaveBeenCalled();
        surface.beginTextEditing(box.identity.id);
        surface.endTextEditing(box.identity.id, { created: true });
        expect(onCreationCompleted).toHaveBeenCalledExactlyOnceWith('text');
    });

    it('suspends a hidden document by committing text and cancelling its gesture without tool completion', async () => {
        const { surface, onCreationCompleted } = createSurfaceHarness();
        const box = surface.createTextBoxAt(0, rect);
        const focus = vi.fn();
        const cancelPointerGesture = vi.fn();
        const commitTextDraft = vi.fn(() => surface.endTextEditing(box.identity.id, { created: true }));
        surface.registerPageInteraction(0, {
            commitTextDraft,
            cancelTextDraft: vi.fn(),
            cancelPointerGesture,
            focus,
        });
        surface.beginTextEditing(box.identity.id);
        surface.beginPointerInteraction(0);
        surface.suspendInteraction();
        await Promise.resolve();
        expect(commitTextDraft).toHaveBeenCalledOnce();
        expect(cancelPointerGesture).toHaveBeenCalledOnce();
        expect(surface.selectedIds.value.has(box.identity.id)).toBe(true);
        expect(onCreationCompleted).not.toHaveBeenCalled();
        expect(focus).not.toHaveBeenCalled();
    });

    it('saves the latest text and queued styles after completion closes the editor and a native style fit settles', async () => {
        const nativeFit = Promise.withResolvers<{
            rect: IAnnotationMarkerRect;
            fontSize: number;
        }>();
        const fittingStarted = Promise.withResolvers<IAnnotationMarkerRect>();
        const { surface, annotationApplication } = createSurfaceHarness({
            fitTextBox: async (_entity, proposal) => {
                fittingStarted.resolve(proposal.rect);
                return nativeFit.promise;
            },
        });
        const box = surface.createTextBoxAt(0, rect, { text: 'Original' });
        await surface.beginTextEditing(box.identity.id);
        const completion = Promise.withResolvers<undefined>();
        const completedRect = {
            ...rect,
            width: 0.3,
        };
        const accepted = completion.promise.then(() => {
            surface.commitGesture(box.identity.id, {
                text: 'Completed text',
                rect: completedRect,
            });
            surface.endTextEditing(box.identity.id, { restoreFocus: false });
        });
        const interaction = {
            commitTextDraft: () => accepted,
            get pendingTextCompletion() {
                return accepted;
            },
            cancelTextDraft: vi.fn(),
            cancelPointerGesture: vi.fn(),
            focus: vi.fn(),
        };
        surface.registerPageInteraction(0, interaction);
        const color = surface.updateSelectedAnnotationProperties({ color: '#f59e0b' });
        const size = surface.updateSelectedAnnotationProperties({ fontSize: 18 });
        expect(annotationApplication.value.store.get(box.identity.id)).toMatchObject({
            text: 'Original',
            color: box.color,
            fontSize: box.fontSize,
            rect,
        });
        completion.resolve(undefined);
        expect(await fittingStarted.promise).toEqual(completedRect);
        expect(surface.editingId.value).toBeNull();
        let saved: AnnotationEntity | null | undefined;
        const saving = Promise.resolve(surface.commitPendingTextBoxDraftsForSave()).then(() => {
            saved = annotationApplication.value.store.get(box.identity.id);
        });
        await Promise.resolve();
        expect(saved).toBeUndefined();
        nativeFit.resolve({
            rect: completedRect,
            fontSize: 12.12,
        });
        await Promise.all([color, size, saving]);
        expect(saved).toMatchObject({
            text: 'Completed text',
            color: '#f59e0b',
            fontSize: 12.12,
            rect: completedRect,
        });
    });

    it('completes a live draft for Save after a queued style behind another viewer succeeds', async () => {
        const peerCompletion = Promise.withResolvers<undefined>();
        const { surface, annotationApplication } = createSurfaceHarness({ getPendingTextCompletion: () => peerCompletion.promise });
        const box = surface.createTextBoxAt(0, rect, { text: 'Original' });
        await surface.beginTextEditing(box.identity.id);
        surface.setTextBoxDraftPending(box.identity.id, 'Live latest text');
        surface.registerPageInteraction(0, {
            commitTextDraft: () => {
                surface.commitGesture(box.identity.id, { text: 'Live latest text' });
                surface.endTextEditing(box.identity.id, { restoreFocus: false });
            },
            cancelTextDraft: vi.fn(),
            cancelPointerGesture: vi.fn(),
            focus: vi.fn(),
        });
        const command = surface.updateSelectedAnnotationProperties({ color: '#f59e0b' });
        let saved: AnnotationEntity | null | undefined;
        const saving = Promise.resolve(surface.commitPendingTextBoxDraftsForSave()).then(() => {
            saved = annotationApplication.value.store.get(box.identity.id);
        });
        expect(saved).toBeUndefined();
        peerCompletion.resolve(undefined);
        await Promise.all([command, saving]);
        expect(saved).toMatchObject({
            text: 'Live latest text',
            color: '#f59e0b',
        });
        expect(surface.editingId.value).toBeNull();
        expect(surface.hasTextBoxDraftPending(box.identity.id)).toBe(false);
    });

    afterEach(() => {
        for (const scope of activeScopes) {
            scope.stop();
        }
        activeScopes.clear();
    });

    it('projects every authored kind from the store and preserves markup subtypes and geometry', () => {
        const harness = createSurfaceHarness();
        const { store } = harness.annotationApplication.value;
        const entities: AnnotationEntity[] = [
            {
                kind: 'text-box',
                ...baseEntity('text-box'),
                text: 'text box',
                rect,
                rotation: 0,
                fontSize: 18,
                color: '#111827',
            },
            {
                kind: 'note',
                ...baseEntity('note'),
                contents: 'note',
                position: {
                    ...rect,
                    width: 0.018,
                    height: 0.018,
                },
                color: '#f59e0b',
                open: false,
            },
            {
                kind: 'placed-image',
                ...baseEntity('placed-image'),
                rect,
                rotation: 0,
                image: {
                    objectNumber: 10,
                    generationNumber: 0,
                    byteLength: 4,
                    sha256: 'a'.repeat(64),
                },
            },
            {
                kind: 'text-markup',
                ...baseEntity('text-markup'),
                subtype: 'Underline',
                contents: 'markup note',
                quadPoints: [
                    rect,
                    {
                        ...rect,
                        top: 0.3,
                    },
                ],
                color: '#2563eb',
                opacity: 0.8,
                selectedText: 'underlined text',
            },
            {
                kind: 'shape',
                ...baseEntity('shape'),
                tool: 'rectangle',
                rect,
                strokeColor: '#dc2626',
                strokeWidth: 2,
                fill: null,
                opacity: 1,
            },
        ];

        entities.forEach((entity) => {
            switch (entity.kind) {
                case 'text-box':
                    store.createTextBox(entity);
                    break;
                case 'note':
                    store.createNote(entity);
                    break;
                case 'placed-image':
                    store.createPlacedImage(entity);
                    break;
                case 'text-markup':
                    store.createTextMarkup(entity);
                    break;
                case 'shape':
                    store.createShape(entity);
                    break;
            }
        });

        const projected = harness.surface.getEntitiesForPage(0);
        expect(projected.map((entity) => entity.kind)).toEqual(['text-box', 'note', 'placed-image', 'text-markup', 'shape']);
        const markup = projected.find((entity) => entity.kind === 'text-markup');
        expect(markup).toMatchObject({
            kind: 'text-markup',
            subtype: 'Underline',
            quadPoints: [
                rect,
                {
                    ...rect,
                    top: 0.3,
                },
            ],
            selectedText: 'underlined text',
        });

        harness.surface.select([asAnnotationId('text-markup')]);
        harness.surface.select([asAnnotationId('shape')], { additive: true });
        expect(harness.surface.selectedIds.value).toEqual(new Set([asAnnotationId('text-markup'), asAnnotationId('shape')]));

        harness.stop();
    });

    it('removes tombstoned entities from the page projection', () => {
        const harness = createSurfaceHarness();
        const entity = {
            kind: 'note' as const,
            ...baseEntity('deleted-note'),
            contents: '',
            position: rect,
            color: null,
            open: false,
        };
        harness.annotationApplication.value.store.createNote(entity);
        expect(harness.surface.getEntitiesForPage(0)).toHaveLength(1);

        harness.annotationApplication.value.store.delete(entity.identity.id);

        expect(harness.surface.getEntitiesForPage(0)).toEqual([]);
        harness.stop();
    });

    it('creates and selects one canonical stamp with its JPEG image reference', () => {
        const harness = createSurfaceHarness();
        const image = {
            objectNumber: 17,
            generationNumber: 0,
            byteLength: 4,
            sha256: 'b'.repeat(64),
        };

        const created = harness.surface.createStampAt(1, rect, image);

        expect(created).toMatchObject({
            kind: 'placed-image',
            pageIndex: requirePageIndex(1),
            rect,
            rotation: 0,
            image,
        });
        expect(harness.annotationApplication.value.store.list()).toEqual([created]);
        harness.surface.select([created.identity.id]);
        expect(harness.surface.selectedIds.value).toEqual(new Set([created.identity.id]));

        harness.stop();
    });

    it('keeps the editor and its draft pending until the owning page completes protection', async () => {
        const harness = createSurfaceHarness();
        const box = harness.surface.createTextBoxAt(0, rect, { text: 'Before' });
        harness.surface.beginTextEditing(box.identity.id);
        harness.surface.setTextBoxDraftPending(box.identity.id, 'Accepted after protection');
        const protection = Promise.withResolvers<undefined>();
        const unregister = harness.surface.registerPageInteraction(0, {
            commitTextDraft: async () => {
                await protection.promise;
                harness.surface.commitGesture(box.identity.id, { text: 'Accepted after protection' });
                harness.surface.endTextEditing(box.identity.id);
            },
            cancelTextDraft: vi.fn(),
            cancelPointerGesture: vi.fn(),
            focus: vi.fn(),
        });
        const saving = harness.surface.commitPendingTextBoxDraftsForSave();
        expect(harness.surface.getEntitiesForPage(0)[0]).toMatchObject({ text: 'Before' });
        expect(harness.surface.editingId.value).toBe(box.identity.id);
        expect(harness.surface.hasTextBoxDraftPending(box.identity.id)).toBe(true);
        protection.resolve(undefined);
        await saving;
        expect(harness.surface.getEntitiesForPage(0)[0]).toMatchObject({ text: 'Accepted after protection' });
        expect(harness.surface.editingId.value).toBeNull();
        expect(harness.surface.hasTextBoxDraftPending(box.identity.id)).toBe(false);
        unregister();
        harness.stop();
    });

    it('retains a rejected text draft when its page editor unmounts without an unhandled completion', async () => {
        const { surface, annotationApplication } = createSurfaceHarness();
        const box = surface.createTextBoxAt(0, rect, { text: 'Before' });
        await surface.beginTextEditing(box.identity.id);
        surface.setTextBoxDraftPending(box.identity.id, 'Retained draft');
        const completion = Promise.withResolvers<undefined>();
        void completion.promise.catch(() => {});
        const unregister = surface.registerPageInteraction(0, {
            commitTextDraft: () => completion.promise,
            cancelTextDraft: vi.fn(),
            cancelPointerGesture: vi.fn(),
            focus: vi.fn(),
        });
        unregister();
        completion.reject(new DOMException('Text appearance source changed', 'AbortError'));
        await new Promise((resolve) => setImmediate(resolve));
        expect(annotationApplication.value.store.get(box.identity.id)).toMatchObject({ text: 'Before' });
        expect(surface.hasTextBoxDraftPending(box.identity.id)).toBe(true);
    });
});
