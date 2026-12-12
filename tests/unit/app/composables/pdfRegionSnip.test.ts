import { describe, expect, it } from 'vitest';
import { buildCanvasCapturePlan } from '@app/modules/pdf-viewer/engine/pdf-region-capture/buildCanvasCapturePlan';
import { normalizeClientRect } from '@app/modules/document-viewer/regionGeometry';

describe('pdfRegionSnip geometry', () => {
    it('computes intersections and auto-trims to page pixel bounds', () => {
        const selection = normalizeClientRect(50, 60, 360, 460);
        const firstCanvas = {
            width: 1200,
            height: 1600,
        } as HTMLCanvasElement;
        const secondCanvas = {
            width: 1000,
            height: 1400,
        } as HTMLCanvasElement;

        const plan = buildCanvasCapturePlan(selection, [
            {
                canvas: firstCanvas,
                rect: {
                    left: 100,
                    top: 100,
                    right: 300,
                    bottom: 300,
                },
            },
            {
                canvas: secondCanvas,
                rect: {
                    left: 260,
                    top: 280,
                    right: 420,
                    bottom: 480,
                },
            },
        ]);

        expect(plan.outputRect).toEqual({
            left: 100,
            top: 100,
            right: 360,
            bottom: 460,
        });
        expect(plan.fragments).toHaveLength(2);

        expect(plan.fragments[0]?.intersection).toEqual({
            left: 100,
            top: 100,
            right: 300,
            bottom: 300,
        });
        expect(plan.fragments[1]?.intersection).toEqual({
            left: 260,
            top: 280,
            right: 360,
            bottom: 460,
        });
    });
});
