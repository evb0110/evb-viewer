// @vitest-environment happy-dom

import { afterEach, describe, expect, it, vi } from 'vitest';
import { computed, effectScope, h, nextTick, provide, shallowRef } from 'vue';
import { DEFAULT_ANNOTATION_SETTINGS } from '@app/constants/annotationDefaults';
import { AnnotationApplication } from '@app/modules/pdf-viewer/annotations/annotationApplication';
import PdfAnnotationEditorLayer from '@app/modules/pdf-viewer/components/PdfAnnotationEditorLayer.vue';
import {
    annotationEditorSurfaceKey,
    usePdfAnnotationEditorSurface,
} from '@app/modules/pdf-viewer/runtime/annotations/usePdfAnnotationEditorSurface';
import { useAnnotationStoreSnapshot } from '@app/modules/pdf-viewer/runtime/sessions/createPdfDocumentAnnotations';
import { requirePageIndex } from '@contracts/pageNumbers';
import { createApp } from '@tests/unit/app/modules/pdf-viewer/components/pdfAnnotationEditorLayerEventFixtures';

const unmounts: Array<() => void> = [];

afterEach(() => {
    for (const unmount of unmounts.splice(0)) {
        unmount();
    }
    vi.useRealTimers();
});

async function mountDensePage(noteCount = 3) {
    const scope = effectScope();
    const application = shallowRef(new AnnotationApplication('note-tooltips'));
    const surface = scope.run(() =>
        usePdfAnnotationEditorSurface({
            annotationApplication: application,
            entitiesByPage: useAnnotationStoreSnapshot(application).entitiesByPage,
            activeTool: computed(() => 'select'),
            settings: computed(() => DEFAULT_ANNOTATION_SETTINGS),
            getPageGeometry: () => ({ pageView: [0, 0, 600, 800], rotation: 0 }),
        }),
    )!;
    for (let index = 0; index < noteCount; index += 1) {
        surface.createNoteAt(0, { left: 0.1 + index * 0.2, top: 0.1, width: 0.02, height: 0.02 }, { contents: `Note ${index} text` });
    }
    const host = document.createElement('div');
    document.body.append(host);
    const app = createApp({
        setup() {
            provide(annotationEditorSurfaceKey, surface);
            return () => h(PdfAnnotationEditorLayer, { pageIndex: requirePageIndex(0) });
        },
    });
    app.mount(host);
    unmounts.push(() => {
        app.unmount();
        host.remove();
        scope.stop();
    });
    await nextTick();
    const markers = [...host.querySelectorAll<HTMLElement>('[data-annotation-kind="note"]')];
    return { host, markers, surface };
}

function pointer(target: HTMLElement, type: string, init: PointerEventInit = {}) {
    target.dispatchEvent(new PointerEvent(type, { bubbles: true, cancelable: true, pointerType: 'mouse', pointerId: 1, ...init }));
}

function tooltip() {
    return document.body.querySelector<HTMLElement>('[role="tooltip"]');
}

async function advance(ms: number) {
    await vi.advanceTimersByTimeAsync(ms);
    await nextTick();
}

describe('PdfNoteTooltip', () => {
    it('presents one tooltip for every marker and opens it after the hover delay', async () => {
        vi.useFakeTimers();
        const { markers } = await mountDensePage();
        expect(document.body.querySelectorAll('.app-tooltip-content')).toHaveLength(0);

        pointer(markers[1]!, 'pointerover');
        pointer(markers[1]!, 'pointermove');
        await advance(150);
        expect(tooltip()).toBeNull();
        await advance(100);

        expect(tooltip()?.textContent).toBe('Note 1 text');
        expect(markers[1]!.getAttribute('aria-describedby')).toBe(tooltip()!.id);
        expect(markers[1]!.dataset.state).toBe('delayed-open');
        expect(markers[0]!.hasAttribute('aria-describedby')).toBe(false);
    });

    it('follows the pointer to another marker and describes only that one', async () => {
        vi.useFakeTimers();
        const { markers } = await mountDensePage();
        pointer(markers[0]!, 'pointermove');
        await advance(250);
        expect(tooltip()?.textContent).toBe('Note 0 text');

        pointer(markers[0]!, 'pointerout', { relatedTarget: markers[2]! });
        pointer(markers[2]!, 'pointermove');
        await advance(0);

        expect(tooltip()?.textContent).toBe('Note 2 text');
        expect(markers[2]!.getAttribute('aria-describedby')).toBe(tooltip()!.id);
        expect(markers[0]!.hasAttribute('aria-describedby')).toBe(false);
        expect(document.body.querySelectorAll('[role="tooltip"]')).toHaveLength(1);
    });

    it('opens at once for keyboard focus and closes on blur', async () => {
        const { markers } = await mountDensePage();
        const marker = markers[2]!;
        vi.spyOn(marker, 'matches').mockImplementation((selector: string) => selector === ':focus-visible');

        marker.focus();
        await nextTick();
        await nextTick();
        expect(tooltip()?.textContent).toBe('Note 2 text');
        expect(marker.getAttribute('aria-describedby')).toBe(tooltip()!.id);

        marker.blur();
        await vi.waitFor(() => expect(marker.hasAttribute('aria-describedby')).toBe(false));
        expect(marker.dataset.state).toBe('closed');
    });

    it('keeps a pressed marker quiet until the pointer leaves it', async () => {
        vi.useFakeTimers();
        const { markers } = await mountDensePage();
        const marker = markers[0]!;
        pointer(marker, 'pointermove');
        await advance(250);
        expect(marker.dataset.state).toBe('delayed-open');

        pointer(marker, 'pointerdown', { button: 0 });
        pointer(marker, 'pointerup', { button: 0 });
        await advance(10);
        expect(marker.dataset.state).toBe('closed');
        pointer(marker, 'pointermove');
        await advance(1_000);
        expect(marker.dataset.state).toBe('closed');

        pointer(marker, 'pointerout', { relatedTarget: document.body });
        pointer(marker, 'pointermove');
        await advance(1_000);
        expect(marker.dataset.state).not.toBe('closed');
    });

    it('mounts one marker component per note and no tooltip graph per note', async () => {
        const { host } = await mountDensePage(200);
        expect(host.querySelectorAll('[data-annotation-kind="note"]')).toHaveLength(200);
        expect(host.querySelectorAll('[data-annotation-kind="note"][data-state]')).toHaveLength(0);
    });
});
