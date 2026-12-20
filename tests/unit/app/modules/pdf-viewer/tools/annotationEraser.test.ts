import { describe, expect, it } from 'vitest';
import type { IShapeEntity } from '@app/modules/pdf-viewer/engine/annotations/domain/annotationEntity';
import { asAnnotationId } from '@app/modules/pdf-viewer/engine/annotations/domain/annotationEntity';
import { shapesTouchedByEraser } from '@app/modules/pdf-viewer/tools/annotationEraser';
import { requirePageIndex } from '@contracts/pageNumbers';

// A letter page in points; normalized x spans 612 pt and y 792 pt.
const PAGE = { width: 612, height: 792 };

function shape(id: string, fields: Partial<IShapeEntity> & Pick<IShapeEntity, 'tool' | 'rect'>): IShapeEntity {
    return {
        kind: 'shape',
        identity: { id: asAnnotationId(id) },
        pageIndex: requirePageIndex(0),
        revision: 0,
        persistedRevision: -1,
        deleted: false,
        createdAt: null,
        modifiedAt: null,
        author: null,
        strokeColor: '#111827',
        strokeWidth: 2,
        fill: null,
        opacity: 1,
        ...fields,
    };
}

const ink = shape('ink', {
    tool: 'draw',
    rect: { left: 0.1, top: 0.5, width: 0.8, height: 0.001 },
    strokes: [
        [
            { x: 0.1, y: 0.5 },
            { x: 0.9, y: 0.5 },
        ],
    ],
});
const outline = shape('outline', {
    tool: 'rectangle',
    rect: { left: 0.2, top: 0.2, width: 0.2, height: 0.1 },
});
const filled = shape('filled', {
    tool: 'circle',
    rect: { left: 0.6, top: 0.1, width: 0.2, height: 0.2 },
    fill: '#ff0000',
});

describe('shapesTouchedByEraser', () => {
    it('erases an ink stroke the eraser path crosses, even between two distant samples', () => {
        expect(shapesTouchedByEraser([ink], { x: 0.5, y: 0.4 }, { x: 0.5, y: 0.6 }, 4, PAGE)).toEqual([ink.identity.id]);
    });

    it('reaches a stroke within the radius plus half its width, and no further', () => {
        // 5 pt above the stroke: 4 pt radius + 1 pt half width reaches it.
        const near = 0.5 - 5 / PAGE.height;
        const far = 0.5 - 6 / PAGE.height;
        expect(shapesTouchedByEraser([ink], { x: 0.5, y: near }, { x: 0.5, y: near }, 4, PAGE)).toEqual([ink.identity.id]);
        expect(shapesTouchedByEraser([ink], { x: 0.5, y: far }, { x: 0.5, y: far }, 4, PAGE)).toEqual([]);
    });

    it('erases an unfilled outline at its edge but not from its empty inside', () => {
        expect(shapesTouchedByEraser([outline], { x: 0.3, y: 0.25 }, { x: 0.31, y: 0.26 }, 4, PAGE)).toEqual([]);
        expect(shapesTouchedByEraser([outline], { x: 0.2, y: 0.25 }, { x: 0.2, y: 0.25 }, 4, PAGE)).toEqual([outline.identity.id]);
    });

    it('erases a filled shape from anywhere inside it', () => {
        expect(shapesTouchedByEraser([filled, ink], { x: 0.7, y: 0.2 }, { x: 0.7, y: 0.2 }, 4, PAGE)).toEqual([filled.identity.id]);
    });

    it('measures a line from its end points', () => {
        const line = shape('line', {
            tool: 'line',
            rect: { left: 0.1, top: 0.1, width: 0.2, height: 0.2 },
            points: [
                { x: 0.1, y: 0.1 },
                { x: 0.3, y: 0.3 },
            ],
        });
        expect(shapesTouchedByEraser([line], { x: 0.3, y: 0.1 }, { x: 0.1, y: 0.3 }, 1, PAGE)).toEqual([line.identity.id]);
        expect(shapesTouchedByEraser([line], { x: 0.5, y: 0.1 }, { x: 0.5, y: 0.3 }, 1, PAGE)).toEqual([]);
    });
});
