// @vitest-environment happy-dom

import { describe, expect, it, onTestFinished, vi } from 'vitest';
import { computed, effectScope, h, nextTick, provide, shallowRef } from 'vue';
import { DEFAULT_ANNOTATION_SETTINGS } from '@app/constants/annotationDefaults';
import { AnnotationApplication } from '@app/modules/pdf-viewer/annotations/annotationApplication';
import PdfAnnotationEditorLayer from '@app/modules/pdf-viewer/components/PdfAnnotationEditorLayer.vue';
import { asAnnotationId } from '@app/modules/pdf-viewer/engine/annotations/domain/annotationEntity';
import {
    annotationEditorSurfaceKey,
    usePdfAnnotationEditorSurface,
} from '@app/modules/pdf-viewer/runtime/annotations/usePdfAnnotationEditorSurface';
import { useAnnotationStoreSnapshot } from '@app/modules/pdf-viewer/runtime/sessions/createPdfDocumentAnnotations';
import { requirePageIndex } from '@contracts/pageNumbers';
import { createApp } from '@tests/unit/app/modules/pdf-viewer/components/pdfAnnotationEditorLayerEventFixtures';

const EXISTING_STROKE_ID = asAnnotationId('existing-stroke');

async function mountPenTabletLayer() {
    const application = shallowRef(new AnnotationApplication('pen-tablet'));
    const scope = effectScope();
    const surface = scope.run(() =>
        usePdfAnnotationEditorSurface({
            annotationApplication: application,
            entitiesByPage: useAnnotationStoreSnapshot(application).entitiesByPage,
            activeTool: computed(() => 'draw'),
            settings: computed(() => DEFAULT_ANNOTATION_SETTINGS),
            penTabletMode: computed(() => true),
            getPageGeometry: () => ({
                pageView: [0, 0, 100, 100],
                rotation: 0,
            }),
        }),
    )!;
    // A horizontal ink stroke across the middle of the page.
    surface.createShape({
        kind: 'shape',
        identity: { id: EXISTING_STROKE_ID },
        pageIndex: requirePageIndex(0),
        revision: 0,
        persistedRevision: -1,
        deleted: false,
        createdAt: null,
        modifiedAt: null,
        author: null,
        tool: 'draw',
        rect: { left: 0.1, top: 0.5, width: 0.8, height: 0.01 },
        strokes: [
            [
                { x: 0.1, y: 0.5 },
                { x: 0.9, y: 0.5 },
            ],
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
    const shapeIds = () => surface.getEntitiesForPage(0).map((entity) => entity.identity.id);
    const stroke = () => host.querySelector<HTMLElement>(`[data-annotation-id="${EXISTING_STROKE_ID}"]`)!;
    return { host, layer, surface, shapeIds, stroke };
}

function pointer(type: string, init: PointerEventInit) {
    return new PointerEvent(type, {
        bubbles: true,
        cancelable: true,
        button: 0,
        buttons: type === 'pointerup' ? 0 : 1,
        ...init,
    });
}

async function settle() {
    await nextTick();
    await Promise.resolve();
    await nextTick();
}

describe('PdfAnnotationEditorLayer in pen tablet mode', () => {
    it('lets the pen draw across an existing stroke instead of moving it', async () => {
        const { layer, shapeIds, stroke } = await mountPenTabletLayer();

        stroke().dispatchEvent(pointer('pointerdown', { pointerType: 'pen', pointerId: 2, clientX: 50, clientY: 50, pressure: 0.5 }));
        layer.dispatchEvent(pointer('pointermove', { pointerType: 'pen', pointerId: 2, clientX: 60, clientY: 70, pressure: 0.5 }));
        layer.dispatchEvent(pointer('pointerup', { pointerType: 'pen', pointerId: 2, clientX: 70, clientY: 80, pressure: 0 }));
        await settle();

        expect(shapeIds()).toHaveLength(2);
        expect(shapeIds()).toContain(EXISTING_STROKE_ID);
    });

    it('keeps a pen stroke whose capture ends on the lift before pointerup arrives', async () => {
        const { layer, shapeIds } = await mountPenTabletLayer();

        layer.dispatchEvent(pointer('pointerdown', { pointerType: 'pen', pointerId: 2, clientX: 20, clientY: 20, pressure: 0.5 }));
        layer.dispatchEvent(pointer('pointermove', { pointerType: 'pen', pointerId: 2, clientX: 40, clientY: 30, pressure: 0.5 }));
        layer.dispatchEvent(pointer('lostpointercapture', { pointerType: 'pen', pointerId: 2, buttons: 0, clientX: 40, clientY: 30 }));
        layer.dispatchEvent(pointer('pointerup', { pointerType: 'pen', pointerId: 2, clientX: 40, clientY: 30, pressure: 0 }));
        await settle();

        expect(shapeIds()).toHaveLength(2);
    });

    it('lets the mouse select and move a stroke while the draw tool stays armed', async () => {
        const { layer, shapeIds, stroke, surface } = await mountPenTabletLayer();

        stroke().dispatchEvent(pointer('pointerdown', { pointerType: 'mouse', pointerId: 1, clientX: 50, clientY: 50 }));
        layer.dispatchEvent(pointer('pointermove', { pointerType: 'mouse', pointerId: 1, clientX: 50, clientY: 60 }));
        layer.dispatchEvent(pointer('pointerup', { pointerType: 'mouse', pointerId: 1, clientX: 50, clientY: 60 }));
        await settle();

        expect(shapeIds()).toEqual([EXISTING_STROKE_ID]);
        expect(surface.selectedIds.value).toEqual(new Set([EXISTING_STROKE_ID]));
        const moved = surface.getEntitiesForPage(0)[0];
        expect(moved?.kind === 'shape' ? moved.rect.top : null).toBeCloseTo(0.6);
    });

    it('draws nothing when the mouse presses empty page space', async () => {
        const { layer, shapeIds } = await mountPenTabletLayer();

        layer.dispatchEvent(pointer('pointerdown', { pointerType: 'mouse', pointerId: 1, clientX: 20, clientY: 20 }));
        layer.dispatchEvent(pointer('pointermove', { pointerType: 'mouse', pointerId: 1, clientX: 40, clientY: 30 }));
        layer.dispatchEvent(pointer('pointerup', { pointerType: 'mouse', pointerId: 1, clientX: 40, clientY: 30 }));
        await settle();

        expect(shapeIds()).toEqual([EXISTING_STROKE_ID]);
    });

    it('erases the strokes a side-button drag crosses, as one step, and keeps the context menu closed', async () => {
        const { layer, shapeIds, stroke, surface } = await mountPenTabletLayer();

        layer.dispatchEvent(pointer('pointerdown', { pointerType: 'pen', pointerId: 3, button: 2, buttons: 2, clientX: 50, clientY: 30 }));
        const contextMenu = new MouseEvent('contextmenu', { bubbles: true, cancelable: true, button: 2, clientX: 50, clientY: 30 });
        layer.dispatchEvent(contextMenu);
        layer.dispatchEvent(pointer('pointermove', { pointerType: 'pen', pointerId: 3, buttons: 2, clientX: 50, clientY: 70 }));
        await nextTick();
        expect(stroke().classList.contains('is-erasing')).toBe(true);
        expect(shapeIds()).toEqual([EXISTING_STROKE_ID]);

        layer.dispatchEvent(pointer('pointerup', { pointerType: 'pen', pointerId: 3, button: 2, clientX: 50, clientY: 70 }));
        await settle();

        expect(contextMenu.defaultPrevented).toBe(true);
        expect(shapeIds()).toEqual([]);
        await surface.undo();
        await settle();
        expect(shapeIds()).toEqual([EXISTING_STROKE_ID]);
    });

    it('shows the brush ring under a hovering pen and hides it when the pen leaves', async () => {
        const { host, layer } = await mountPenTabletLayer();
        const ring = host.querySelector<HTMLElement>('[data-pen-cursor]')!;
        expect(ring.style.display).toBe('none');

        layer.dispatchEvent(pointer('pointermove', { pointerType: 'pen', pointerId: 4, buttons: 0, clientX: 30, clientY: 40 }));
        await nextTick();
        expect(ring.style.display).toBe('');
        expect(ring.style.left).toBe('30px');
        expect(ring.style.top).toBe('40px');

        layer.dispatchEvent(pointer('pointerleave', { pointerType: 'pen', pointerId: 4, buttons: 0, clientX: 120, clientY: 40 }));
        await nextTick();
        expect(ring.style.display).toBe('none');
    });
});
