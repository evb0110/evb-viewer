import { describe, expect, it } from 'vitest';
import { djvuSearchPageGeometry, djvuSearchWord, hasUsableDjvuRawBox } from '@djvu-core/djvuSearchGeometry';
import { resolveDocumentPageSourceSearchHighlights } from '@app/modules/document-viewer/page-source-renderer/resolveDocumentPageSourceSearchHighlights';

const MEASURED_MARKER_EDGES = [
    {
        djvuRotation: 0 as const,
        expectedOverlayRotation: 0 as const,
        renderWidth: 300,
        renderHeight: 140,
        inkEdges: {
            left: 45,
            top: 24,
            right: 105,
            bottom: 46,
        },
    },
    {
        djvuRotation: 90 as const,
        expectedOverlayRotation: 270 as const,
        renderWidth: 140,
        renderHeight: 300,
        inkEdges: {
            left: 24,
            top: 195,
            right: 46,
            bottom: 255,
        },
    },
    {
        djvuRotation: 180 as const,
        expectedOverlayRotation: 180 as const,
        renderWidth: 300,
        renderHeight: 140,
        inkEdges: {
            left: 195,
            top: 94,
            right: 255,
            bottom: 116,
        },
    },
    {
        djvuRotation: 270 as const,
        expectedOverlayRotation: 90 as const,
        renderWidth: 140,
        renderHeight: 300,
        inkEdges: {
            left: 94,
            top: 45,
            right: 116,
            bottom: 105,
        },
    },
];

describe('djvuSearchGeometry', () => {
    it.each(MEASURED_MARKER_EDGES)(
        'maps DjVu $djvuRotation° CCW to overlay $expectedOverlayRotation° CW and matches measured ink edges',
        ({ djvuRotation, expectedOverlayRotation, renderWidth, renderHeight, inkEdges }) => {
            const geometry = djvuSearchPageGeometry({
                rawWidth: 300,
                rawHeight: 140,
                rotation: djvuRotation,
            });
            expect(geometry).toEqual({
                pageWidth: 300,
                pageHeight: 140,
                rotation: expectedOverlayRotation,
            });

            const word = djvuSearchWord(
                {
                    text: 'MARKER',
                    xmin: 45,
                    ymin: 94,
                    xmax: 105,
                    ymax: 116,
                },
                geometry!,
            );
            expect(word).toEqual({
                text: 'MARKER',
                x: 45,
                y: 24,
                width: 60,
                height: 22,
            });

            const highlights = resolveDocumentPageSourceSearchHighlights({
                currentResultIndex: 0,
                pageNumber: 1,
                results: [
                    {
                        pageIndex: 0,
                        matchIndex: 0,
                        startOffset: 0,
                        endOffset: 6,
                        pageWidth: geometry!.pageWidth,
                        pageHeight: geometry!.pageHeight,
                        rotation: geometry!.rotation,
                        words: [word!],
                    },
                ],
            });
            expect(highlights).toHaveLength(1);
            const rect = highlights[0]!.rect;
            expect(rect.left * renderWidth).toBeCloseTo(inkEdges.left, 6);
            expect(rect.top * renderHeight).toBeCloseTo(inkEdges.top, 6);
            expect((rect.left + rect.width) * renderWidth).toBeCloseTo(inkEdges.right, 6);
            expect((rect.top + rect.height) * renderHeight).toBeCloseTo(inkEdges.bottom, 6);
        },
    );

    it('rejects invalid dimensions or unknown orientations instead of guessing 0°', () => {
        expect(
            djvuSearchPageGeometry({
                rawWidth: 0,
                rawHeight: 140,
                rotation: 0,
            }),
        ).toBeNull();
        expect(
            djvuSearchPageGeometry({
                rawWidth: 300,
                rawHeight: -10,
                rotation: 0,
            }),
        ).toBeNull();
        expect(
            djvuSearchPageGeometry({
                rawWidth: Number.NaN,
                rawHeight: 140,
                rotation: 90,
            }),
        ).toBeNull();
        expect(
            djvuSearchPageGeometry({
                rawWidth: 300,
                rawHeight: 140,
                rotation: 45 as unknown as 0,
            }),
        ).toBeNull();
        expect(
            djvuSearchPageGeometry({
                rawWidth: 300,
                rawHeight: 140,
                rotation: undefined as unknown as 0,
            }),
        ).toBeNull();
    });

    it.each([
        ['nonfinite xmin', -Infinity, 10, 20, 30],
        ['zero width', 10, 10, 10, 20],
        ['zero height', 10, 10, 20, 10],
        ['reversed horizontal span', 50, 10, 20, 30],
        ['reversed vertical span', 10, 50, 30, 20],
        ['xmax at the left edge', -10, 10, 0, 30],
        ['ymax at the bottom edge', 10, -10, 30, 0],
    ])('rejects a raw box with %s', (_description, xmin, ymin, xmax, ymax) => {
        const zone = { text: 'WORD', xmin, ymin, xmax, ymax };
        expect(djvuSearchWord(zone, { pageWidth: 300, pageHeight: 140 })).toBeNull();
        expect(hasUsableDjvuRawBox(zone)).toBe(false);
    });

    it('rejects a raw box entirely above the page after clipping its height to zero', () => {
        const zone = { text: 'WORD', xmin: 10, ymin: 140, xmax: 30, ymax: 160 };
        expect(hasUsableDjvuRawBox(zone)).toBe(true);
        expect(djvuSearchWord(zone, { pageWidth: 300, pageHeight: 140 })).toBeNull();
    });

    it('intersects partly visible zones and skips nonfinite, invisible, or textless zones', () => {
        const geometry = {
            pageWidth: 300,
            pageHeight: 140,
        };
        expect(
            djvuSearchWord(
                {
                    text: 'CLIPPED',
                    xmin: -15,
                    ymin: 120,
                    xmax: 50,
                    ymax: 165,
                },
                geometry,
            ),
        ).toEqual({
            text: 'CLIPPED',
            x: 0,
            y: 0,
            width: 50,
            height: 20,
        });

        expect(
            djvuSearchWord(
                {
                    text: 'NONFINITE',
                    xmin: Number.NaN,
                    ymin: 10,
                    xmax: 50,
                    ymax: 30,
                },
                geometry,
            ),
        ).toBeNull();
        expect(
            djvuSearchWord(
                {
                    text: 'OUTSIDE',
                    xmin: 320,
                    ymin: 10,
                    xmax: 350,
                    ymax: 30,
                },
                geometry,
            ),
        ).toBeNull();
        expect(
            djvuSearchWord(
                {
                    text: '',
                    xmin: 10,
                    ymin: 10,
                    xmax: 50,
                    ymax: 30,
                },
                geometry,
            ),
        ).toBeNull();
    });
});
