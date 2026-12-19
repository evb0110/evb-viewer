// @vitest-environment happy-dom

import { describe, expect, it } from 'vitest';
import { ZOOM } from '@app/constants/pdfLayout';
import {
    DOCUMENT_AREA_ZOOM_MIN_SIZE_PX,
    isDocumentAreaZoomModifier,
    readDocumentViewportClientBox,
    resolveDocumentAreaZoomTarget,
} from '@app/modules/document-viewer/input/documentAreaZoom';

const viewportBox = { left: 100, top: 50, right: 900, bottom: 650 };

function modifiers(overrides: Partial<Record<'altKey' | 'ctrlKey' | 'metaKey' | 'shiftKey', boolean>>) {
    return { altKey: false, ctrlKey: false, metaKey: false, shiftKey: false, ...overrides };
}

describe('document area zoom', () => {
    it('fits the dragged area to the viewport and centres it', () => {
        // 200 x 100 inside an 800 x 600 viewport: width limits the growth to 4x.
        const target = resolveDocumentAreaZoomTarget(viewportBox, { left: 300, top: 250, right: 500, bottom: 350 }, 1.25);

        expect(target).toEqual({
            scale: 5,
            center: { x: 300, y: 250 },
        });
    });

    it('lets the taller side limit the growth', () => {
        const target = resolveDocumentAreaZoomTarget(viewportBox, { left: 100, top: 50, right: 200, bottom: 350 }, 1);

        expect(target?.scale).toBe(2);
        expect(target?.center).toEqual({ x: 50, y: 150 });
    });

    it('measures only the part of the area inside the viewport', () => {
        const target = resolveDocumentAreaZoomTarget(viewportBox, { left: 0, top: 0, right: 300, bottom: 200 }, 1);

        // Clipped to 200 x 150 at the viewport's top-left corner.
        expect(target).toEqual({
            scale: 4,
            center: { x: 100, y: 75 },
        });
    });

    it('clamps to the largest manual zoom and refuses areas it cannot grow', () => {
        const small = DOCUMENT_AREA_ZOOM_MIN_SIZE_PX;
        expect(resolveDocumentAreaZoomTarget(viewportBox, { left: 100, top: 50, right: 100 + small, bottom: 50 + small }, 1)?.scale).toBe(
            ZOOM.MAX,
        );
        expect(resolveDocumentAreaZoomTarget(viewportBox, { left: 100, top: 50, right: 400, bottom: 300 }, ZOOM.MAX)).toBeNull();
        expect(resolveDocumentAreaZoomTarget(viewportBox, { left: 100, top: 50, right: 100 + small - 1, bottom: 300 }, 1)).toBeNull();
        expect(resolveDocumentAreaZoomTarget({ left: 0, top: 0, right: 0, bottom: 0 }, viewportBox, 1)).toBeNull();
    });

    it('reads the viewport client box without its borders and scrollbars', () => {
        const box = readDocumentViewportClientBox({
            clientHeight: 580,
            clientLeft: 2,
            clientTop: 3,
            clientWidth: 785,
            getBoundingClientRect: () => DOMRect.fromRect({ x: 100, y: 50, width: 800, height: 600 }),
        });

        expect(box).toEqual({ left: 102, top: 53, right: 887, bottom: 633 });
    });

    it.each([
        { isMac: true, event: modifiers({ metaKey: true }), expected: true },
        { isMac: true, event: modifiers({ ctrlKey: true }), expected: false },
        { isMac: true, event: modifiers({ metaKey: true, shiftKey: true }), expected: false },
        { isMac: false, event: modifiers({ ctrlKey: true }), expected: true },
        { isMac: false, event: modifiers({ metaKey: true }), expected: false },
        { isMac: false, event: modifiers({ ctrlKey: true, altKey: true }), expected: false },
    ])('uses the wheel-zoom modifier for the drag (mac=$isMac)', ({ event, expected, isMac }) => {
        expect(isDocumentAreaZoomModifier(event, isMac)).toBe(expected);
    });
});
