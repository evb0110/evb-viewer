// @vitest-environment happy-dom
import { describe, expect, it, onTestFinished, vi } from 'vitest';
import { computed, createApp as createVueApp, effectScope, defineComponent, h, nextTick, provide, ref, shallowRef } from 'vue';
import { AnnotationApplication } from '@app/modules/pdf-viewer/annotations/annotationApplication';
import {
    annotationEditorSurfaceKey,
    usePdfAnnotationEditorSurface,
} from '@app/modules/pdf-viewer/runtime/annotations/usePdfAnnotationEditorSurface';
import { useAnnotationStoreSnapshot } from '@app/modules/pdf-viewer/runtime/sessions/createPdfDocumentAnnotations';
import PdfAnnotationEditorLayer from '@app/modules/pdf-viewer/components/PdfAnnotationEditorLayer.vue';
import { DEFAULT_ANNOTATION_SETTINGS } from '@app/constants/annotationDefaults';
import type { TAnnotationTool } from '@app/types/annotations';

function createApp(...args: Parameters<typeof createVueApp>) {
    const app = createVueApp(...args);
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

async function mountLayer(tool: TAnnotationTool = 'select', viewRotation: 0 | 90 | 180 | 270 = 0) {
    const application = shallowRef(new AnnotationApplication('geometry-rendering'));
    const activeTool = ref(tool);
    const scope = effectScope();
    const surface = scope.run(() =>
        usePdfAnnotationEditorSurface({
            annotationApplication: application,
            entitiesByPage: useAnnotationStoreSnapshot(application).entitiesByPage,
            activeTool: computed(() => activeTool.value),
            settings: computed(() => DEFAULT_ANNOTATION_SETTINGS),
            getPageGeometry: () => ({
                pageView: [10, 20, 610, 920],
                rotation: 0,
                viewRotation,
            }),
        }),
    )!;
    const host = document.createElement('div');
    document.body.append(host);
    const app = createApp({
        setup() {
            provide(annotationEditorSurfaceKey, surface);
            return () => h(PdfAnnotationEditorLayer, { pageIndex: 0 });
        },
    });
    app.mount(host);
    onTestFinished(() => {
        app.unmount();
        scope.stop();
        host.remove();
    });
    await nextTick();
    const layer = host.querySelector<HTMLElement>('[data-pdf-annotation-editor-surface]')!;
    vi.spyOn(layer, 'getBoundingClientRect').mockReturnValue(
        new DOMRect(0, 0, viewRotation % 180 ? 900 : 600, viewRotation % 180 ? 600 : 900),
    );
    function pointer(target: Element, event: string, x: number, y: number) {
        target.dispatchEvent(
            new PointerEvent(event, {
                bubbles: true,
                button: 0,
                pointerId: 1,
                clientX: x,
                clientY: y,
            }),
        );
    }
    return {
        surface,
        host,
        layer,
        pointer,
        application,
    };
}

describe('annotation geometry rendering', () => {
    it('maps pointer creation back through view rotation on a nonsquare CropBox', async () => {
        const harness = await mountLayer('rectangle', 90);
        harness.pointer(harness.layer, 'pointerdown', 720, 120);
        harness.pointer(harness.layer, 'pointermove', 450, 300);
        harness.pointer(harness.layer, 'pointerup', 450, 300);
        const entity = harness.surface.getEntitiesForPage(0)[0];
        expect(entity).toMatchObject({ kind: 'shape' });
        if (entity?.kind !== 'shape') {
            throw new Error('shape missing');
        }
        expect(entity.rect.left).toBeCloseTo(0.2);
        expect(entity.rect.top).toBeCloseTo(0.2);
        expect(entity.rect.width).toBeCloseTo(0.3);
        expect(entity.rect.height).toBeCloseTo(0.3);
        expect(harness.host.querySelector<HTMLElement>('.pdf-annotation-editor-surface__html')!.style.transform).toContain('rotate(90deg)');
    });

    it('keeps group preview and committed positions identical beside a page edge', async () => {
        const harness = await mountLayer();
        const first = harness.surface.createTextBoxAt(
            0,
            {
                left: 0.2,
                top: 0.2,
                width: 0.1,
                height: 0.1,
            },
            { text: 'one' },
        );
        const last = harness.surface.createTextBoxAt(
            0,
            {
                left: 0.85,
                top: 0.2,
                width: 0.1,
                height: 0.1,
            },
            { text: 'two' },
        );
        harness.surface.select([first.identity.id, last.identity.id]);
        await nextTick();
        const element = harness.host.querySelector(`[data-annotation-id="${first.identity.id}"]`)!;
        harness.pointer(element, 'pointerdown', 130, 190);
        harness.pointer(harness.layer, 'pointermove', 310, 190);
        await nextTick();
        const positions = [first, last].map(
            (entity) =>
                parseFloat(harness.host.querySelector<HTMLElement>(`[data-annotation-id="${entity.identity.id}"]`)!.style.left) / 100,
        );
        expect(positions[0]).toBeCloseTo(0.25);
        expect(positions[1]).toBeCloseTo(0.9);
        harness.pointer(harness.layer, 'pointerup', 310, 190);
        harness.surface.getEntitiesForPage(0).forEach((entity, index) => {
            if (entity.kind !== 'text-box') {
                throw new Error('text missing');
            }
            expect(entity.rect.left).toBeCloseTo(positions[index]!);
        });
    });
});
