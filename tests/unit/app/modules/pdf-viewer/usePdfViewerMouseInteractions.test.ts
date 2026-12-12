import { afterEach, describe, expect, it, vi } from 'vitest';
import { computed } from 'vue';
import { usePdfViewerMouseInteractions } from '@app/modules/pdf-viewer/runtime/composables/usePdfViewerMouseInteractions';
import { resetTouchContextMenuTrackingForTests } from '@app/utils/touchContextMenu';

function createMouseEvent(target: EventTarget | null = null, extras: Record<string, unknown> = {}) {
    const event = new Event('contextmenu') as MouseEvent;
    Object.defineProperty(event, 'target', {
        value: target,
        configurable: true,
    });
    Object.defineProperty(event, 'preventDefault', {
        value: vi.fn(),
        configurable: true,
    });
    for (const [key, value] of Object.entries(extras)) {
        Object.defineProperty(event, key, {
            value,
            configurable: true,
        });
    }
    return event;
}

describe('usePdfViewerMouseInteractions', () => {
    afterEach(() => {
        resetTouchContextMenuTrackingForTests();
        vi.unstubAllGlobals();
    });

    it('always suppresses the browser context menu inside the viewer', () => {
        vi.stubGlobal(
            'HTMLElement',
            class HTMLElementStub {
                closest() {
                    return null;
                }
            },
        );
        const handleViewerContextMenuAnnotation = vi.fn();
        const interactions = usePdfViewerMouseInteractions({
            isSnipActive: () => false,
            isViewerPanDragModeActive: computed(() => false),
            cancelPendingSearchScroll: vi.fn(),
            handleDragStart: vi.fn(),
            handleDragMove: vi.fn(),
            stopDrag: vi.fn(),
            handleViewerClickAnnotation: vi.fn(),
            handleViewerDblClickAnnotation: vi.fn(),
            handleViewerContextMenuAnnotation,
        });

        const event = createMouseEvent();
        interactions.handleViewerContextMenu(event);

        expect(event.preventDefault).toHaveBeenCalledOnce();
        expect(handleViewerContextMenuAnnotation).toHaveBeenCalledWith(event);
    });

    it('leaves touch-initiated contextmenu events untouched so mobile selection handles and OS helpers appear', () => {
        vi.stubGlobal(
            'HTMLElement',
            class HTMLElementStub {
                closest() {
                    return null;
                }
            },
        );
        const handleViewerContextMenuAnnotation = vi.fn();
        const interactions = usePdfViewerMouseInteractions({
            isSnipActive: () => false,
            isViewerPanDragModeActive: computed(() => false),
            cancelPendingSearchScroll: vi.fn(),
            handleDragStart: vi.fn(),
            handleDragMove: vi.fn(),
            stopDrag: vi.fn(),
            handleViewerClickAnnotation: vi.fn(),
            handleViewerDblClickAnnotation: vi.fn(),
            handleViewerContextMenuAnnotation,
        });

        const pointerTouchEvent = createMouseEvent(null, { pointerType: 'touch' });
        interactions.handleViewerContextMenu(pointerTouchEvent);

        const capabilityTouchEvent = createMouseEvent(null, { sourceCapabilities: { firesTouchEvents: true } });
        interactions.handleViewerContextMenu(capabilityTouchEvent);

        expect(pointerTouchEvent.preventDefault).not.toHaveBeenCalled();
        expect(capabilityTouchEvent.preventDefault).not.toHaveBeenCalled();
        expect(handleViewerContextMenuAnnotation).not.toHaveBeenCalled();

        const mouseEvent = createMouseEvent(null, { pointerType: 'mouse' });
        interactions.handleViewerContextMenu(mouseEvent);

        expect(mouseEvent.preventDefault).toHaveBeenCalledOnce();
        expect(handleViewerContextMenuAnnotation).toHaveBeenCalledOnce();
        expect(handleViewerContextMenuAnnotation).toHaveBeenCalledWith(mouseEvent);
    });

    it('does not start viewer drag from a canonical annotation layer target', () => {
        class ElementStub {
            addEventListener() {}
            dispatchEvent() {
                return true;
            }
            removeEventListener() {}
            closest(selector: string) {
                return selector.includes('.pdf-annotation-editor-layer') ? {} : null;
            }
        }
        class HTMLElementStub extends ElementStub {}
        vi.stubGlobal('Element', ElementStub);
        vi.stubGlobal('HTMLElement', HTMLElementStub);
        const handleDragStart = vi.fn();
        const interactions = usePdfViewerMouseInteractions({
            isSnipActive: () => false,
            isViewerPanDragModeActive: computed(() => true),
            cancelPendingSearchScroll: vi.fn(),
            handleDragStart,
            handleDragMove: vi.fn(),
            stopDrag: vi.fn(),
            handleViewerClickAnnotation: vi.fn(),
            handleViewerDblClickAnnotation: vi.fn(),
            handleViewerContextMenuAnnotation: vi.fn(),
        });

        const event = createMouseEvent(new ElementStub());
        interactions.handleViewerMouseDown(event);

        expect(event.preventDefault).toHaveBeenCalledOnce();
        expect(handleDragStart).not.toHaveBeenCalled();
    });
});
