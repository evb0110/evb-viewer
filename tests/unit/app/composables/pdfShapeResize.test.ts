import { describe, expect, it } from 'vitest';
import { getPointMinMaxBounds } from '@app/modules/pdf-viewer/engine/pdf-shape-resize/getPointMinMaxBounds';
import { toShapeRect } from '@app/modules/pdf-viewer/engine/pdf-shape-resize/toShapeRect';

describe('pdfShapeResize', () => {
    it('enforces minSize 0.01 for degenerate single-point shapes via toShapeRect', () => {
        const bounds = getPointMinMaxBounds([
            {
                x: 0.4,
                y: 0.6,
            },
        ]);
        expect(bounds).not.toBeNull();
        const rect = toShapeRect(bounds!, 0.01);

        expect(rect.minX).toBeCloseTo(0.4);
        expect(rect.minY).toBeCloseTo(0.6);
        expect(rect.maxX - rect.minX).toBeCloseTo(0.01);
        expect(rect.maxY - rect.minY).toBeCloseTo(0.01);
    });
});
