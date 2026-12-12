import { describe, expect, it } from 'vitest';
import { boxToDisplayNormalizedRect, marginsToDisplayNormalizedRect, screenRectToMargins } from '@app/utils/pdfCropCoordinates';

describe('pdf crop coordinates', () => {
    it('clamps each selection edge independently when the drag starts outside the page', () => {
        expect(
            screenRectToMargins(
                {
                    x: -10,
                    y: 20,
                    width: 60,
                    height: 40,
                },
                {
                    left: 0,
                    top: 0,
                    width: 100,
                    height: 100,
                },
                {
                    x: 0,
                    y: 0,
                    width: 200,
                    height: 100,
                },
                {
                    x: 0,
                    y: 0,
                    width: 200,
                    height: 100,
                },
                0,
            ),
        ).toEqual({
            left: 0,
            right: 100,
            top: 20,
            bottom: 40,
        });
    });

    it('maps rotated selections into media-box margins', () => {
        expect(
            screenRectToMargins(
                {
                    x: 0,
                    y: 0,
                    width: 50,
                    height: 50,
                },
                {
                    left: 0,
                    top: 0,
                    width: 100,
                    height: 100,
                },
                {
                    x: 0,
                    y: 0,
                    width: 200,
                    height: 200,
                },
                {
                    x: 0,
                    y: 0,
                    width: 200,
                    height: 200,
                },
                90,
            ),
        ).toEqual({
            left: 0,
            right: 100,
            top: 100,
            bottom: 0,
        });
    });

    it('rotates preview rects into display orientation', () => {
        const rotatedBoxRect = boxToDisplayNormalizedRect(
            {
                x: 50,
                y: 10,
                width: 100,
                height: 70,
            },
            {
                x: 0,
                y: 0,
                width: 200,
                height: 100,
            },
            90,
        );

        expect(rotatedBoxRect.x).toBeCloseTo(0.1, 6);
        expect(rotatedBoxRect.y).toBeCloseTo(0.25, 6);
        expect(rotatedBoxRect.width).toBeCloseTo(0.7, 6);
        expect(rotatedBoxRect.height).toBeCloseTo(0.5, 6);

        const rotatedMarginRect = marginsToDisplayNormalizedRect(
            {
                top: 20,
                bottom: 10,
                left: 50,
                right: 50,
            },
            {
                x: 0,
                y: 0,
                width: 200,
                height: 100,
            },
            90,
        );

        expect(rotatedMarginRect.x).toBeCloseTo(0.1, 6);
        expect(rotatedMarginRect.y).toBeCloseTo(0.25, 6);
        expect(rotatedMarginRect.width).toBeCloseTo(0.7, 6);
        expect(rotatedMarginRect.height).toBeCloseTo(0.5, 6);
    });

    it('normalizes 270-degree preview rects for landscape pages', () => {
        const rotatedBoxRect = boxToDisplayNormalizedRect(
            {
                x: 40,
                y: 30,
                width: 120,
                height: 90,
            },
            {
                x: 0,
                y: 0,
                width: 200,
                height: 120,
            },
            270,
        );

        expect(rotatedBoxRect.x).toBeCloseTo(0, 6);
        expect(rotatedBoxRect.y).toBeCloseTo(0.2, 6);
        expect(rotatedBoxRect.width).toBeCloseTo(0.75, 6);
        expect(rotatedBoxRect.height).toBeCloseTo(0.6, 6);
    });
});
