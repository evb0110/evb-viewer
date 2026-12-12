import { describe, expect, it } from 'vitest';
import {
    buildSelectionBandRects,
    buildSelectionBandsSvgPath,
    classifySelectionTextAxis,
    type ISelectionOverlayBounds,
} from '@app/modules/pdf-viewer/engine/pdf-selection-overlay/buildSelectionBandRects';

const PAGE_BOUNDS: ISelectionOverlayBounds = {
    left: 100,
    top: 200,
    width: 1000,
    height: 1000,
};

describe('buildSelectionBandRects', () => {
    it('merges overlapping spans on the same horizontal line into a single band', () => {
        const bands = buildSelectionBandRects(
            [
                {
                    left: 150,
                    top: 300,
                    right: 210,
                    bottom: 316,
                },
                {
                    left: 208,
                    top: 300,
                    right: 216,
                    bottom: 316,
                },
                {
                    left: 214,
                    top: 300,
                    right: 290,
                    bottom: 316,
                },
            ],
            PAGE_BOUNDS,
        );

        expect(bands).toHaveLength(1);
        expect(bands[0]).toEqual({
            left: 0.05,
            top: 0.1,
            width: 0.14,
            height: 0.016,
        });
    });

    it('bridges small inter-run notches and unifies bold and regular heights on one line', () => {
        const bands = buildSelectionBandRects(
            [
                // Regular run
                {
                    left: 150,
                    top: 300,
                    right: 220,
                    bottom: 316,
                },
                // Slightly taller bold run with 3px leading notch
                {
                    left: 223,
                    top: 299,
                    right: 290,
                    bottom: 317,
                },
                // Regular run with 4px trailing notch
                {
                    left: 294,
                    top: 300,
                    right: 360,
                    bottom: 316,
                },
            ],
            PAGE_BOUNDS,
        );

        expect(bands).toHaveLength(1);
        expect(bands[0]!.left).toBeCloseTo(0.05, 6);
        expect(bands[0]!.top).toBeCloseTo(0.099, 6);
        expect(bands[0]!.width).toBeCloseTo(0.21, 6);
        expect(bands[0]!.height).toBeCloseTo(0.018, 6);
    });

    it('preserves multi-column gutters and wide table gaps as separate bands with independent heights', () => {
        const bands = buildSelectionBandRects(
            [
                // Column 1 runs (regular + bold)
                {
                    left: 150,
                    top: 300,
                    right: 280,
                    bottom: 316,
                },
                {
                    left: 282,
                    top: 299,
                    right: 380,
                    bottom: 317,
                },
                // Column 2 after 40px gutter (2.5x line height)
                {
                    left: 420,
                    top: 301,
                    right: 520,
                    bottom: 315,
                },
                {
                    left: 523,
                    top: 301,
                    right: 650,
                    bottom: 315,
                },
            ],
            PAGE_BOUNDS,
        );

        expect(bands).toHaveLength(2);
        expect(bands[0]!.left).toBeCloseTo(0.05, 6);
        expect(bands[0]!.width).toBeCloseTo(0.23, 6);
        expect(bands[0]!.top).toBeCloseTo(0.099, 6);
        expect(bands[0]!.height).toBeCloseTo(0.018, 6);

        expect(bands[1]!.left).toBeCloseTo(0.32, 6);
        expect(bands[1]!.width).toBeCloseTo(0.23, 6);
        expect(bands[1]!.top).toBeCloseTo(0.101, 6);
        expect(bands[1]!.height).toBeCloseTo(0.014, 6);
    });

    it('keeps tightly spaced consecutive lines separate even with slight ascender/descender overlap', () => {
        const bands = buildSelectionBandRects(
            [
                {
                    left: 150,
                    top: 300,
                    right: 400,
                    bottom: 316,
                },
                {
                    left: 150,
                    top: 314,
                    right: 380,
                    bottom: 330,
                },
            ],
            PAGE_BOUNDS,
        );

        expect(bands).toHaveLength(2);
        expect(bands[0]!.top).toBeCloseTo(0.1, 6);
        expect(bands[1]!.top).toBeCloseTo(0.114, 6);
    });

    it('keeps oversized drop-caps separate so they do not merge or expand adjacent body lines', () => {
        const bands = buildSelectionBandRects(
            [
                // 48px drop cap beside two 16px lines
                {
                    left: 150,
                    top: 300,
                    right: 190,
                    bottom: 348,
                },
                {
                    left: 194,
                    top: 300,
                    right: 380,
                    bottom: 316,
                },
                {
                    left: 194,
                    top: 320,
                    right: 380,
                    bottom: 336,
                },
            ],
            PAGE_BOUNDS,
        );

        expect(bands).toHaveLength(3);
        expect(bands[0]!.height).toBeCloseTo(0.048, 6);
        expect(bands[1]!.height).toBeCloseTo(0.016, 6);
        expect(bands[2]!.height).toBeCloseTo(0.016, 6);
    });

    it('preserves exact partial-glyph start and end endpoints', () => {
        const bands = buildSelectionBandRects(
            [
                {
                    left: 173.5,
                    top: 300,
                    right: 220,
                    bottom: 316,
                },
                {
                    left: 222,
                    top: 300,
                    right: 264.25,
                    bottom: 316,
                },
            ],
            PAGE_BOUNDS,
        );

        expect(bands).toHaveLength(1);
        expect(bands[0]!.left).toBeCloseTo(0.0735, 6);
        expect(bands[0]!.width).toBeCloseTo(0.09075, 6);
    });

    it('clips selected text and preserves glyphs that fill a cropped page', () => {
        const bands = buildSelectionBandRects(
            [
                // Zero-area
                {
                    left: 200,
                    top: 300,
                    right: 200,
                    bottom: 316,
                },
                // Completely outside overlay
                {
                    left: 0,
                    top: 0,
                    right: 50,
                    bottom: 20,
                },
                // A selected glyph in a tightly cropped page.
                {
                    left: 100,
                    top: 200,
                    right: 1100,
                    bottom: 1200,
                },
                // Real selected word partially extending past left edge
                {
                    left: 90,
                    top: 300,
                    right: 180,
                    bottom: 316,
                },
            ],
            PAGE_BOUNDS,
        );

        expect(bands).toHaveLength(2);
        expect(bands[0]).toEqual({ left: 0, top: 0, width: 1, height: 1 });
        expect(bands[1]).toEqual({
            left: 0,
            top: 0.1,
            width: 0.08,
            height: 0.016,
        });
    });

    it('merges vertical runs along the vertical inline axis while keeping adjacent columns separate', () => {
        const bands = buildSelectionBandRects(
            [
                // Column A (vertical text runs stacked along Y)
                {
                    left: 200,
                    top: 250,
                    right: 216,
                    bottom: 320,
                    axis: 'vertical',
                },
                {
                    left: 199,
                    top: 324,
                    right: 217,
                    bottom: 400,
                    axis: 'vertical',
                },
                // Column B (distinct vertical column shifted right by 30px)
                {
                    left: 246,
                    top: 250,
                    right: 262,
                    bottom: 380,
                    axis: 'vertical',
                },
            ],
            PAGE_BOUNDS,
        );

        expect(bands).toHaveLength(2);
        expect(bands[0]!.left).toBeCloseTo(0.099, 6);
        expect(bands[0]!.width).toBeCloseTo(0.018, 6);
        expect(bands[0]!.top).toBeCloseTo(0.05, 6);
        expect(bands[0]!.height).toBeCloseTo(0.15, 6);

        expect(bands[1]!.left).toBeCloseTo(0.146, 6);
        expect(bands[1]!.width).toBeCloseTo(0.016, 6);
    });

    it('keeps oblique runs unmerged and deduplicated inside the single path', () => {
        const bands = buildSelectionBandRects(
            [
                {
                    left: 200,
                    top: 300,
                    right: 240,
                    bottom: 340,
                    axis: 'oblique',
                },
                // Near-duplicate of first rect
                {
                    left: 200.1,
                    top: 300.1,
                    right: 240,
                    bottom: 340,
                    axis: 'oblique',
                },
                {
                    left: 230,
                    top: 330,
                    right: 270,
                    bottom: 370,
                    axis: 'oblique',
                },
            ],
            PAGE_BOUNDS,
        );

        expect(bands).toHaveLength(2);
        expect(bands[0]!.left).toBeCloseTo(0.1, 6);
        expect(bands[1]!.left).toBeCloseTo(0.13, 6);
    });

    it('classifies horizontal, vertical, and oblique angles accurately', () => {
        expect(classifySelectionTextAxis(0)).toBe('horizontal');
        expect(classifySelectionTextAxis(180)).toBe('horizontal');
        expect(classifySelectionTextAxis(-1.5)).toBe('horizontal');
        expect(classifySelectionTextAxis(90)).toBe('vertical');
        expect(classifySelectionTextAxis(-90)).toBe('vertical');
        expect(classifySelectionTextAxis(270)).toBe('vertical');
        expect(classifySelectionTextAxis(0, true)).toBe('vertical');
        expect(classifySelectionTextAxis(90, true)).toBe('horizontal');
        expect(classifySelectionTextAxis(45)).toBe('oblique');
        expect(classifySelectionTextAxis(-30)).toBe('oblique');
    });

    it('builds a clockwise nonzero SVG path for all normalized bands', () => {
        const path = buildSelectionBandsSvgPath([
            {
                left: 0.1,
                top: 0.2,
                width: 0.4,
                height: 0.02,
            },
            {
                left: 0.1,
                top: 0.24,
                width: 0.25,
                height: 0.02,
            },
        ]);

        expect(path).toBe('M0.1 0.2 h0.4 v0.02 h-0.4 Z M0.1 0.24 h0.25 v0.02 h-0.25 Z');
    });
});
