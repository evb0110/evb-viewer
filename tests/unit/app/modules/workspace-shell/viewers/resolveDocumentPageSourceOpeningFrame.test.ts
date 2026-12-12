// @vitest-environment happy-dom
import { describe, expect, it } from 'vitest';
import { readArrivedViewportClientSize, resolveDocumentPageSourceOpeningFrame } from '@app/modules/document-viewer/public';

const geometry = {
    documentId: '/documents/scan.djvu',
    pageNumber: 1,
    pageCount: 100,
    width: 1200,
    height: 1600,
    rotation: 0,
} as const;

describe('resolveDocumentPageSourceOpeningFrame', () => {
    it('derives the exact fit-width shell from the live chassis viewport', () => {
        const frame = resolveDocumentPageSourceOpeningFrame({
            geometry,
            viewport: {
                width: 900,
                height: 537,
            },
            zoom: 1,
            zoomMode: 'fit-width',
        });
        expect(frame?.width).toBeCloseTo(860);
        expect(frame?.height).toBeCloseTo(1146.6666666666667);
        expect(Number.parseFloat(frame?.style.width ?? '')).toBeCloseTo(860);
        expect(Number.parseFloat(frame?.style.height ?? '')).toBeCloseTo(1146.6666666666667);
    });

    it('uses the live viewport height for fit-height and the zoom policy for custom scale', () => {
        expect(
            resolveDocumentPageSourceOpeningFrame({
                geometry,
                viewport: {
                    width: 900,
                    height: 832,
                },
                zoom: 1,
                zoomMode: 'fit-height',
            })?.height,
        ).toBe(792);
        expect(
            resolveDocumentPageSourceOpeningFrame({
                geometry,
                viewport: {
                    width: 900,
                    height: 832,
                },
                zoom: 1.25,
                zoomMode: 'custom',
            })?.width,
        ).toBe(1500);
    });

    it('refuses to claim a frame without a usable live viewport', () => {
        expect(
            resolveDocumentPageSourceOpeningFrame({
                geometry,
                viewport: {
                    width: 0,
                    height: 537,
                },
                zoom: 1,
                zoomMode: 'fit-width',
            }),
        ).toBeNull();
    });
});

describe('readArrivedViewportClientSize', () => {
    // A 900x548 viewport whose stable gutter holds a 15px scrollbar.
    function createViewport(box: { clientHeight: number; scrollWidth: number; offsetHeight?: number; offsetWidth?: number }) {
        const viewport = document.createElement('div');
        Object.defineProperties(viewport, {
            clientHeight: { value: box.clientHeight },
            clientWidth: { value: 885 },
            offsetHeight: { value: box.offsetHeight ?? 548 },
            offsetWidth: { value: box.offsetWidth ?? 900 },
            scrollWidth: { value: box.scrollWidth },
        });
        // The chassis suppresses scrolling with an inline overflow.
        viewport.style.overflow = 'hidden';
        return viewport;
    }

    it("takes a wide page's horizontal scrollbar from an opening viewport that still hides overflow", () => {
        expect(
            readArrivedViewportClientSize(
                createViewport({
                    clientHeight: 548,
                    scrollWidth: 1400,
                }),
            ),
        ).toEqual({
            width: 885,
            height: 533,
        });
    });

    it('never returns a negative height for a viewport smaller than the bar', () => {
        expect(
            readArrivedViewportClientSize(
                createViewport({
                    clientHeight: 10,
                    offsetHeight: 10,
                    scrollWidth: 1400,
                }),
            ).height,
        ).toBe(0);
    });
});
