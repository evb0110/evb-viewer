import {describe, expect, it} from 'vitest';
import {djvuSearchPageGeometry, djvuSearchWord} from '@djvu-core/djvuSearchGeometry';
import {resolveDocumentPageSourceSearchHighlights} from '@app/modules/document-viewer/page-source-renderer/resolveDocumentPageSourceSearchHighlights';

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
        ({djvuRotation, expectedOverlayRotation, renderWidth, renderHeight, inkEdges}) => {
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

    it('distinguishes all four orientations on a square page where dimensions are identical', () => {
        // Raw bottom-left (20, 140, 80, 170) on 200x200 => raw top-left (20, 30, 80, 60).
        const cases = [
            {
                djvuRotation: 0 as const,
                expected: {
                    left: 20,
                    top: 30,
                    right: 80,
                    bottom: 60,
                },
            },
            {
                djvuRotation: 90 as const,
                expected: {
                    left: 30,
                    top: 120,
                    right: 60,
                    bottom: 180,
                },
            },
            {
                djvuRotation: 180 as const,
                expected: {
                    left: 120,
                    top: 140,
                    right: 180,
                    bottom: 170,
                },
            },
            {
                djvuRotation: 270 as const,
                expected: {
                    left: 140,
                    top: 20,
                    right: 170,
                    bottom: 80,
                },
            },
        ];

        for (const {djvuRotation, expected} of cases) {
            const geometry = djvuSearchPageGeometry({
                rawWidth: 200,
                rawHeight: 200,
                rotation: djvuRotation,
            })!;
            const word = djvuSearchWord(
                {
                    text: 'SQUARE',
                    xmin: 20,
                    ymin: 140,
                    xmax: 80,
                    ymax: 170,
                },
                geometry,
            )!;
            const [highlight] = resolveDocumentPageSourceSearchHighlights({
                currentResultIndex: 0,
                pageNumber: 1,
                results: [
                    {
                        pageIndex: 0,
                        matchIndex: 0,
                        startOffset: 0,
                        endOffset: 6,
                        pageWidth: geometry.pageWidth,
                        pageHeight: geometry.pageHeight,
                        rotation: geometry.rotation,
                        words: [word],
                    },
                ],
            });
            expect(highlight!.rect.left * 200).toBeCloseTo(expected.left, 6);
            expect(highlight!.rect.top * 200).toBeCloseTo(expected.top, 6);
            expect((highlight!.rect.left + highlight!.rect.width) * 200).toBeCloseTo(expected.right, 6);
            expect((highlight!.rect.top + highlight!.rect.height) * 200).toBeCloseTo(expected.bottom, 6);
        }
    });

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

    it('intersects partially out-of-bounds zones with raw image edges and skips empty, reversed, or nonfinite boxes', () => {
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
                    text: 'EMPTY_W',
                    xmin: 10,
                    ymin: 10,
                    xmax: 10,
                    ymax: 20,
                },
                geometry,
            ),
        ).toBeNull();
        expect(
            djvuSearchWord(
                {
                    text: 'REVERSED',
                    xmin: 50,
                    ymin: 10,
                    xmax: 20,
                    ymax: 30,
                },
                geometry,
            ),
        ).toBeNull();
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
