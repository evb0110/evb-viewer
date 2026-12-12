import { describe, expect, it } from 'vitest';
import { computeInitialImagePlacementDimensions } from '@app/modules/pdf-viewer/engine/pdf-image-placement-sizing/computeInitialImagePlacementDimensions';
import { rotateImagePlacementRect } from '@app/modules/pdf-viewer/engine/pdf-image-placement-sizing/rotateImagePlacementRect';
import { moveImagePlacementRect } from '@app/modules/pdf-viewer/engine/pdf-image-placement-sizing/moveImagePlacementRect';
import { resizeImagePlacementRect } from '@app/modules/pdf-viewer/engine/pdf-image-placement-sizing/resizeImagePlacementRect';

function toRadians(degrees: number) {
    return (degrees * Math.PI) / 180;
}

function rotatePoint(
    point: {
        x: number;
        y: number;
    },
    rotationDegrees: number,
) {
    const radians = toRadians(rotationDegrees);
    const cos = Math.cos(radians);
    const sin = Math.sin(radians);

    return {
        x: point.x * cos - point.y * sin,
        y: point.x * sin + point.y * cos,
    };
}

function getHandlePoint(
    rect: {
        left: number;
        top: number;
        width: number;
        height: number;
    },
    handle: 'nw' | 'n' | 'ne' | 'e' | 'se' | 's' | 'sw' | 'w',
    rotationDegrees: number,
) {
    const center = {
        x: rect.left + rect.width / 2,
        y: rect.top + rect.height / 2,
    };
    const vectors = {
        nw: {
            x: -1,
            y: -1,
        },
        n: {
            x: 0,
            y: -1,
        },
        ne: {
            x: 1,
            y: -1,
        },
        e: {
            x: 1,
            y: 0,
        },
        se: {
            x: 1,
            y: 1,
        },
        s: {
            x: 0,
            y: 1,
        },
        sw: {
            x: -1,
            y: 1,
        },
        w: {
            x: -1,
            y: 0,
        },
    } as const;
    const vector = vectors[handle];
    const rotated = rotatePoint(
        {
            x: (vector.x * rect.width) / 2,
            y: (vector.y * rect.height) / 2,
        },
        rotationDegrees,
    );

    return {
        x: center.x + rotated.x,
        y: center.y + rotated.y,
    };
}

describe('computeInitialImagePlacementDimensions', () => {
    it('preserves aspect ratio for wide clipboard images when height minimum cannot be met', () => {
        const dimensions = computeInitialImagePlacementDimensions({
            pageWidthPx: 792,
            pageHeightPx: 1120,
            imageCssWidth: 689,
            imageCssHeight: 164,
        });

        expect(dimensions).not.toBeNull();
        expect(dimensions?.width).toBeCloseTo(0.4, 3);
        expect(dimensions?.height).toBeCloseTo((792 * 0.4 * (164 / 689)) / 1120, 3);
    });

    it('keeps corner resizing locked to the current aspect ratio while Shift is held', () => {
        const rect = resizeImagePlacementRect({
            originRectPx: {
                left: 120,
                top: 80,
                width: 160,
                height: 80,
            },
            containerRect: {
                left: 0,
                top: 0,
                width: 800,
                height: 600,
            },
            handle: 'se',
            startClientX: 0,
            startClientY: 0,
            clientX: 48,
            clientY: 12,
            shiftKey: true,
        });

        expect(rect.width / rect.height).toBeCloseTo(2, 4);
        expect(rect.width).toBeGreaterThan(160);
        expect(rect.height).toBeGreaterThan(80);
    });

    it('keeps the opposite corner fixed while resizing a rotated rect', () => {
        const resizeOptions = {
            originRectPx: {
                left: 220,
                top: 170,
                width: 160,
                height: 100,
            },
            containerRect: {
                left: 0,
                top: 0,
                width: 900,
                height: 700,
            },
            handle: 'se',
            startClientX: 360,
            startClientY: 290,
            clientX: 420,
            clientY: 340,
            rotationDegrees: 30,
            shiftKey: true,
        } satisfies Parameters<typeof resizeImagePlacementRect>[0];
        const rect = resizeImagePlacementRect(resizeOptions);
        const fixedCorner = getHandlePoint(resizeOptions.originRectPx, 'nw', 30);
        const nextFixedCorner = getHandlePoint(rect, 'nw', 30);

        expect(nextFixedCorner.x).toBeCloseTo(fixedCorner.x, 4);
        expect(nextFixedCorner.y).toBeCloseTo(fixedCorner.y, 4);
        expect(rect.width / rect.height).toBeCloseTo(1.6, 4);
    });

    it('snaps rotation to 15-degree increments when Shift is held', () => {
        const rotated = rotateImagePlacementRect({
            originRectPx: {
                left: 200,
                top: 140,
                width: 120,
                height: 80,
            },
            containerOrigin: {
                x: 0,
                y: 0,
            },
            originRotationDegrees: 0,
            startClientX: 260,
            startClientY: 80,
            clientX: 320,
            clientY: 180,
            shiftKey: true,
        });

        expect(rotated.rotationDegrees).toBe(90);
        expect(rotated.rectPx.width).toBeCloseTo(120, 4);
        expect(rotated.rectPx.height).toBeCloseTo(80, 4);
    });

    it('keeps rotate drag continuous when crossing the angle wrap boundary', () => {
        const rotated = rotateImagePlacementRect({
            originRectPx: {
                left: 150,
                top: 120,
                width: 100,
                height: 60,
            },
            containerOrigin: {
                x: 0,
                y: 0,
            },
            originRotationDegrees: 15,
            startClientX: 100.152,
            startClientY: 154.792,
            clientX: 101.223,
            clientY: 151.32,
        });

        expect(rotated.rotationDegrees).toBeCloseTo(17, 1);
    });

    it('keeps moved rotated images inside the page bounds', () => {
        const rect = moveImagePlacementRect({
            originRectPx: {
                left: 220,
                top: 200,
                width: 160,
                height: 100,
            },
            containerRect: {
                left: 0,
                top: 0,
                width: 500,
                height: 400,
            },
            deltaX: 500,
            deltaY: 0,
            rotationDegrees: 45,
        });

        expect(rect.left + rect.width).toBeLessThanOrEqual(500);
        expect(rect.top).toBeGreaterThanOrEqual(0);
    });
});
