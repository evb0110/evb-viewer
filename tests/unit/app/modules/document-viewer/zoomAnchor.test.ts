import { describe, expect, it } from 'vitest';
import {
    captureDocumentZoomAnchor,
    holdDocumentZoomAnchorEdges,
    resolveDocumentZoomAnchorScroll,
} from '@app/modules/document-viewer/zoomAnchor';

describe('document zoom anchor', () => {
    it('keeps a page that filled the viewport top at the top when zooming out', () => {
        const zoomedIn = Array.from({ length: 3 }, (_, index) => ({ top: 20 + index * 2_020, width: 1_500, height: 2_000 }));
        const zoomedOut = Array.from({ length: 3 }, (_, index) => ({ top: 20 + index * 520, width: 375, height: 500 }));
        // Page 2's top sits at the gutter, as page navigation leaves it.
        const atPageTop = { clientHeight: 800, clientWidth: 1_000, scrollLeft: 250, scrollTop: 2_020 };
        const anchor = holdDocumentZoomAnchorEdges(atPageTop, zoomedIn, captureDocumentZoomAnchor(atPageTop, zoomedIn));
        expect(anchor).toMatchObject({ pageIndex: 1, edgeHold: { top: true, bottom: true } });
        expect(resolveDocumentZoomAnchorScroll(atPageTop, zoomedOut, anchor)?.top).toBe(520);

        // Page 2 shows above page 3, which ends above the bottom gutter: page 3
        // fills no edge, and the centre point stays at the centre.
        const smallest = Array.from({ length: 3 }, (_, index) => ({ top: 20 + index * 270, width: 188, height: 250 }));
        const betweenPages = { ...atPageTop, scrollTop: 820 };
        const centred = holdDocumentZoomAnchorEdges(betweenPages, zoomedOut, captureDocumentZoomAnchor(betweenPages, zoomedOut));
        expect(centred).toMatchObject({ pageIndex: 2, yRatio: 0.32 });
        expect(centred).not.toHaveProperty('edgeHold');
        expect(resolveDocumentZoomAnchorScroll(betweenPages, smallest, centred)?.top).toBeCloseTo(560 + 80 - 400, 6);
    });

    it('preserves the page-relative viewport center across reflow', () => {
        const viewport = {
            clientHeight: 400,
            clientWidth: 500,
            scrollLeft: 0,
            scrollTop: 600,
        };
        const anchor = captureDocumentZoomAnchor(viewport, [
            {
                top: 16,
                width: 400,
                height: 1_000,
            },
            {
                top: 1_032,
                width: 400,
                height: 1_000,
            },
        ]);
        expect(anchor).toMatchObject({
            pageIndex: 0,
            yRatio: 0.784,
        });

        const restored = resolveDocumentZoomAnchorScroll(
            viewport,
            [
                {
                    top: 16,
                    width: 800,
                    height: 2_000,
                },
                {
                    top: 2_032,
                    width: 800,
                    height: 2_000,
                },
            ],
            anchor,
        );
        expect(restored).toEqual({
            left: 150,
            top: 1_384,
        });
        expect(viewport.scrollTop).toBe(600);
        expect(viewport.scrollLeft).toBe(0);
    });

    it('clamps a retained pointer position when the viewport shrinks around it', () => {
        const viewport = {
            clientHeight: 400,
            clientWidth: 500,
            scrollLeft: 500,
            scrollTop: 600,
        };
        const anchor = captureDocumentZoomAnchor(
            viewport,
            [
                {
                    left: 300,
                    top: 16,
                    width: 400,
                    height: 1_000,
                },
            ],
            {
                x: 480,
                y: 390,
            },
        );
        viewport.clientWidth = 300;
        viewport.clientHeight = 200;

        expect(
            resolveDocumentZoomAnchorScroll(
                viewport,
                [
                    {
                        left: 600,
                        top: 16,
                        width: 800,
                        height: 2_000,
                    },
                ],
                anchor,
            ),
        ).toEqual({
            left: 1_660,
            top: 1_764,
        });
    });

    it('anchors the visible page explicitly when single-page layouts overlap', () => {
        const viewport = {
            clientHeight: 400,
            clientWidth: 500,
            scrollLeft: 0,
            scrollTop: 0,
        };
        const anchor = captureDocumentZoomAnchor(
            viewport,
            [
                {
                    left: 50,
                    top: 16,
                    width: 400,
                    height: 1_000,
                },
                {
                    left: 20,
                    top: 16,
                    width: 800,
                    height: 2_000,
                },
            ],
            {
                x: 100,
                y: 100,
            },
            1,
        );

        expect(anchor).toMatchObject({
            pageIndex: 1,
            xRatio: 0.1,
            yRatio: 0.042,
        });
    });

    it('does not snap a page edge to a pointer positioned in the margin', () => {
        const viewport = {
            clientHeight: 400,
            clientWidth: 1_000,
            scrollLeft: 0,
            scrollTop: 0,
        };
        const anchor = captureDocumentZoomAnchor(
            viewport,
            [
                {
                    left: 300,
                    top: 16,
                    width: 400,
                    height: 1_000,
                },
            ],
            {
                x: 100,
                y: 100,
            },
        );

        expect(anchor?.xRatio).toBe(-0.5);
        expect(
            resolveDocumentZoomAnchorScroll(
                viewport,
                [
                    {
                        left: 600,
                        top: 16,
                        width: 800,
                        height: 2_000,
                    },
                ],
                anchor,
            ),
        ).toEqual({
            left: 100,
            top: 84,
        });
    });
});
