// @vitest-environment happy-dom

import { describe, expect, it, onTestFinished, vi } from 'vitest';
import { computed, effectScope, h, nextTick, provide, ref, shallowRef } from 'vue';
import { DEFAULT_ANNOTATION_SETTINGS } from '@app/constants/annotationDefaults';
import { AnnotationApplication } from '@app/modules/pdf-viewer/annotations/annotationApplication';
import PdfAnnotationEditorLayer from '@app/modules/pdf-viewer/components/PdfAnnotationEditorLayer.vue';
import type { TAnnotationTool } from '@app/types/annotations';
import {
    annotationEditorSurfaceKey,
    usePdfAnnotationEditorSurface,
} from '@app/modules/pdf-viewer/runtime/annotations/usePdfAnnotationEditorSurface';
import { useAnnotationStoreSnapshot } from '@app/modules/pdf-viewer/runtime/sessions/createPdfDocumentAnnotations';
import { requirePageIndex } from '@contracts/pageNumbers';
import {
    createApp,
    createCreationSurface,
    createdTextBox,
} from '@tests/unit/app/modules/pdf-viewer/components/pdfAnnotationEditorLayerEventFixtures';

// Each test unmounts its app before removing its host, so portal anchors in
// the body leave with the app.
describe('PdfAnnotationEditorLayer placement interactions', () => {
    it('keeps a newly created text box selected after a root-retargeted click', async () => {
        const harness = createCreationSurface();
        const host = document.createElement('div');
        document.body.append(host);
        const app = createApp({
            setup() {
                provide(annotationEditorSurfaceKey, harness.surface);
                return () => h(PdfAnnotationEditorLayer, { pageIndex: requirePageIndex(25) });
            },
        });
        app.mount(host);
        onTestFinished(() => {
            app.unmount();
            host.remove();
        });
        await nextTick();

        const layer = host.querySelector<HTMLElement>('.pdf-annotation-editor-layer');
        const background = host.querySelector<HTMLElement>('.pdf-annotation-editor-surface__background');
        expect(layer).not.toBeNull();
        expect(background).not.toBeNull();
        vi.spyOn(layer!, 'getBoundingClientRect').mockReturnValue({
            bottom: 100,
            height: 100,
            left: 0,
            right: 100,
            top: 0,
            width: 100,
            x: 0,
            y: 0,
            toJSON: () => ({}),
        });

        background!.dispatchEvent(
            new PointerEvent('pointerdown', {
                bubbles: true,
                button: 0,
                clientX: 20,
                clientY: 20,
                pointerId: 21,
            }),
        );
        await nextTick();
        const preview = host.querySelector<HTMLElement>('.pdf-annotation-editor-text-box-preview');
        expect(preview).not.toBeNull();
        const previewRect = {
            left: Number.parseFloat(preview!.style.left) / 100,
            top: Number.parseFloat(preview!.style.top) / 100,
            width: Number.parseFloat(preview!.style.width) / 100,
            height: Number.parseFloat(preview!.style.height) / 100,
        };
        expect(previewRect.width).toBeGreaterThan(0.1);
        expect(previewRect.height).toBeGreaterThan(0.1);
        layer!.dispatchEvent(
            new PointerEvent('pointerup', {
                bubbles: true,
                button: 0,
                clientX: 20,
                clientY: 20,
                pointerId: 21,
            }),
        );
        background!.dispatchEvent(
            new MouseEvent('click', {
                bubbles: true,
                clientX: 20,
                clientY: 20,
            }),
        );
        await nextTick();

        expect(harness.createTextBoxAt).toHaveBeenCalledOnce();
        const committed = harness.createTextBoxAt.mock.calls[0]?.[1];
        for (const key of ['left', 'top', 'width', 'height'] as const) {
            expect(committed?.[key], key).toBeCloseTo(previewRect[key], 12);
        }
        expect(harness.select).toHaveBeenCalledWith([createdTextBox.identity.id]);
        expect(harness.clearSelection).not.toHaveBeenCalled();
        expect(harness.selectedIds.value).toEqual(new Set([createdTextBox.identity.id]));
    });

    it.each<['text' | 'note' | 'rectangle' | 'draw', 'text-box' | 'note' | 'shape']>([
        ['text', 'text-box'],
        ['rectangle', 'note'],
    ])('creates across kinds and preserves same-kind moves with armed %s over an existing %s', async (armedTool, targetKind) => {
        const application = shallowRef(new AnnotationApplication('overlapping-placement'));
        const scope = effectScope();
        const surface = scope.run(() =>
            usePdfAnnotationEditorSurface({
                annotationApplication: application,
                entitiesByPage: useAnnotationStoreSnapshot(application).entitiesByPage,
                activeTool: computed(() => armedTool),
                settings: computed(() => DEFAULT_ANNOTATION_SETTINGS),
                getPageGeometry: () => ({
                    pageView: [0, 0, 100, 100],
                    rotation: 0,
                }),
            }),
        )!;
        const initialRect = {
            left: 0.2,
            top: 0.2,
            width: 0.3,
            height: 0.2,
        };
        const existing =
            targetKind === 'text-box'
                ? surface.createTextBoxAt(0, initialRect)
                : targetKind === 'note'
                  ? surface.createNoteAt(0, initialRect)
                  : surface.createShape({
                        kind: 'shape',
                        identity: { id: createdTextBox.identity.id },
                        pageIndex: requirePageIndex(0),
                        revision: 0,
                        persistedRevision: -1,
                        deleted: false,
                        createdAt: null,
                        modifiedAt: null,
                        author: null,
                        tool: armedTool === 'draw' ? 'draw' : 'rectangle',
                        rect: initialRect,
                        points: [
                            {
                                x: 0.2,
                                y: 0.2,
                            },
                            {
                                x: 0.5,
                                y: 0.4,
                            },
                        ],
                        strokeColor: '#111827',
                        strokeWidth: 2,
                        fill: null,
                        opacity: 1,
                    });
        const host = document.createElement('div');
        document.body.append(host);
        const app = createApp({
            setup() {
                provide(annotationEditorSurfaceKey, surface);
                return () => h(PdfAnnotationEditorLayer, { pageIndex: requirePageIndex(0) });
            },
        });
        app.mount(host);
        onTestFinished(() => {
            app.unmount();
            scope.stop();
            host.remove();
        });
        await nextTick();
        const layer = host.querySelector<HTMLElement>('.pdf-annotation-editor-layer')!;
        vi.spyOn(layer, 'getBoundingClientRect').mockReturnValue(new DOMRect(0, 0, 100, 100));
        const target = host.querySelector<HTMLElement>(`[data-annotation-kind="${targetKind}"]`)!;
        target.dispatchEvent(
            new PointerEvent('pointerdown', {
                bubbles: true,
                button: 0,
                clientX: 25,
                clientY: 25,
                pointerId: 41,
            }),
        );
        layer.dispatchEvent(
            new PointerEvent('pointerup', {
                bubbles: true,
                button: 0,
                clientX: 35,
                clientY: 35,
                pointerId: 41,
            }),
        );
        await nextTick();
        const sameKind =
            (armedTool === 'note' && targetKind === 'note') ||
            (armedTool === 'text' && targetKind === 'text-box') ||
            targetKind === 'shape';
        expect(host.querySelectorAll('[data-annotation-kind]')).toHaveLength(sameKind ? 1 : 2);
        if (sameKind) {
            expect(target.classList.contains('is-selected')).toBe(true);
        }
        const original = surface.getEntitiesForPage(0).find((entity) => entity.identity.id === existing.identity.id)!;
        const rectOf = (entity: typeof original) => (entity.kind === 'note' ? entity.position : 'rect' in entity ? entity.rect : null);
        // A note holds the icon its writer saves, so compare with where it was created.
        const created = rectOf(existing)!;
        const rect = rectOf(original);
        expect(rect?.left).toBeCloseTo(created.left + (sameKind ? 0.1 : 0));
        expect(rect?.top).toBeCloseTo(created.top + (sameKind ? 0.1 : 0));
    });

    it('consumes a stationary placement click after focus without hit-testing the new empty draft', async () => {
        const application = shallowRef(new AnnotationApplication('placement-click'));
        const tool = ref<TAnnotationTool>('text');
        const scope = effectScope();
        const surface = scope.run(() =>
            usePdfAnnotationEditorSurface({
                annotationApplication: application,
                entitiesByPage: useAnnotationStoreSnapshot(application).entitiesByPage,
                activeTool: computed(() => tool.value),
                settings: computed(() => DEFAULT_ANNOTATION_SETTINGS),
                getPageGeometry: () => ({
                    pageView: [0, 0, 100, 100],
                    rotation: 0,
                }),
            }),
        )!;
        const host = document.createElement('div');
        document.body.append(host);
        const app = createApp({
            setup() {
                provide(annotationEditorSurfaceKey, surface);
                return () => h(PdfAnnotationEditorLayer, { pageIndex: requirePageIndex(0) });
            },
        });
        app.mount(host);
        onTestFinished(() => {
            app.unmount();
            scope.stop();
            host.remove();
        });
        await nextTick();
        const layer = host.querySelector<HTMLElement>('.pdf-annotation-editor-layer')!;
        vi.spyOn(layer, 'getBoundingClientRect').mockReturnValue(new DOMRect(0, 0, 100, 100));
        layer.dispatchEvent(
            new PointerEvent('pointerdown', {
                bubbles: true,
                button: 0,
                clientX: 20,
                clientY: 20,
                pointerId: 30,
            }),
        );
        layer.dispatchEvent(
            new PointerEvent('pointerup', {
                bubbles: true,
                button: 0,
                clientX: 20,
                clientY: 20,
                pointerId: 30,
            }),
        );
        await nextTick();
        await nextTick();
        const editor = host.querySelector<HTMLElement>('[contenteditable="true"]')!;
        expect(document.activeElement).toBe(editor);
        expect(surface.getEntitiesForPage(0)).toHaveLength(1);
        // Chromium retargets the click to the capture owner after the editor
        // has focused. Its rounded coordinate can precede the new rect edge.
        await new Promise((resolve) => setTimeout(resolve, 1));
        layer.dispatchEvent(
            new MouseEvent('click', {
                bubbles: true,
                detail: 1,
                clientX: 20,
                clientY: 20,
            }),
        );
        await nextTick();
        expect(surface.getEntitiesForPage(0)).toHaveLength(1);
        expect(surface.editingId.value).not.toBeNull();
        expect(document.activeElement).toBe(editor);
        const editingId = surface.editingId.value;
        editor.dispatchEvent(
            new PointerEvent('pointerdown', {
                bubbles: true,
                button: 0,
                clientX: 30,
                clientY: 25,
                pointerId: 32,
            }),
        );
        layer.dispatchEvent(
            new PointerEvent('pointerup', {
                bubbles: true,
                button: 0,
                clientX: 30,
                clientY: 25,
                pointerId: 32,
            }),
        );
        await nextTick();
        await nextTick();
        expect(surface.editingId.value).toBe(editingId);
        expect(document.activeElement).toBe(editor);
        tool.value = 'select';
        layer.dispatchEvent(
            new PointerEvent('pointerdown', {
                bubbles: true,
                button: 0,
                clientX: 90,
                clientY: 90,
                pointerId: 31,
            }),
        );
        layer.dispatchEvent(
            new MouseEvent('click', {
                bubbles: true,
                detail: 1,
                clientX: 90,
                clientY: 90,
            }),
        );
        await nextTick();
        expect(surface.getEntitiesForPage(0)).toHaveLength(0);
    });
});
